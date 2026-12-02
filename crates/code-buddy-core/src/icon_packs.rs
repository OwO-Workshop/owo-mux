use crate::agent_detect::DetectedAgentKind;
use crate::buddies::{BuddyError, parse_species_name, species_index};
use crate::domain::{BuddySpecies, Session};

/// Number of animation frames per pose for every built-in `CodeBuddyStandard` companion.
pub const STANDARD_BUDDY_FRAME_COUNT: usize = 8;

/// Built-in Fitness Frenzy icons exposed via `IconPackId::FitnessFrenzy::icons()`.
const FITNESS_FRENZY_ICONS: [BuddyIconId; BuddySpecies::ALL.len()] = [
    BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Crypto),
    BuddyIconId::FitnessFrenzy(BuddySpecies::LilCoach),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Jumper),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Shiney),
    BuddyIconId::FitnessFrenzy(BuddySpecies::MrMelts),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Cake),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Caky3),
    BuddyIconId::FitnessFrenzy(BuddySpecies::MiniCoach),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Bronze),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Silver),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Gold),
    BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond),
];

/// Built-in Code Buddy Standard icons exposed via `IconPackId::CodeBuddyStandard::icons()`.
const CODE_BUDDY_STANDARD_ICONS: [BuddyIconId; StandardBuddy::ALL.len()] = [
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Pill),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Spark),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Hex),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Cloud),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Cube),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Orbit),
    BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost),
];

/// Built-in Agent (Auto) icons exposed via `IconPackId::Agent::icons()`.
const AGENT_ICONS: [BuddyIconId; DetectedAgentKind::ALL.len()] = [
    BuddyIconId::Agent(DetectedAgentKind::ClaudeCode),
    BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity),
    BuddyIconId::Agent(DetectedAgentKind::Codex),
    BuddyIconId::Agent(DetectedAgentKind::Shell),
];

/// Borrowed Session metadata passed into `IconPackId::resolve_default_icon` so context-driven
/// packs (such as the live `"Agent"` auto-detect pack) plug in without changing call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionIconContext<'a> {
    /// Current display title of the Session.
    pub title: &'a str,
    /// Optional detected coding-agent identifier (populated by live agent detection).
    pub detected_agent: Option<&'a str>,
}

impl<'a> SessionIconContext<'a> {
    /// Builds a `SessionIconContext` from a live `Session` (`RULE-027`).
    pub fn from_session(session: &'a Session) -> Self {
        Self {
            title: session.title.as_str(),
            detected_agent: Some(session.detected_agent.slug()),
        }
    }
}

/// Registered animated Buddy icon packs selectable across the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IconPackId {
    /// Original 13-pet pixel-art Fitness Frenzy sprite pack.
    #[default]
    FitnessFrenzy,
    /// Friendly anti-aliased geometric companions rendered via analytical SDFs (Grokbot / Muse vibe).
    CodeBuddyStandard,
    /// Context-driven pack that morphs live to match the coding agent running in each Session.
    Agent,
}

impl IconPackId {
    /// Ordered list of every registered icon pack rendered in pickers and Settings strips.
    pub const ALL: [Self; 3] = [Self::FitnessFrenzy, Self::CodeBuddyStandard, Self::Agent];

    /// Zero-based index matching `IconPackId::ALL`.
    pub const fn index(self) -> usize {
        match self {
            Self::FitnessFrenzy => 0,
            Self::CodeBuddyStandard => 1,
            Self::Agent => 2,
        }
    }

    /// Canonical snake_case identifier used in `sessions.json`, `settings.json`, and MCP payloads.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::FitnessFrenzy => "fitness_frenzy",
            Self::CodeBuddyStandard => "code_buddy_standard",
            Self::Agent => "agent",
        }
    }

    /// Human-readable pack tab and Settings heading label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::FitnessFrenzy => "Fitness Frenzy",
            Self::CodeBuddyStandard => "Code Buddy",
            Self::Agent => "Agent (Auto)",
        }
    }

    /// Returns the ordered selectable icons belonging to this pack without allocating.
    pub const fn icons(self) -> &'static [BuddyIconId] {
        match self {
            Self::FitnessFrenzy => &FITNESS_FRENZY_ICONS,
            Self::CodeBuddyStandard => &CODE_BUDDY_STANDARD_ICONS,
            Self::Agent => &AGENT_ICONS,
        }
    }

    /// Resolves the deterministic default `BuddyIconId` for a non-overridden Session at `slot_index`.
    pub fn resolve_default_icon(
        self,
        slot_index: usize,
        ctx: &SessionIconContext<'_>,
    ) -> BuddyIconId {
        match self {
            Self::FitnessFrenzy => {
                BuddyIconId::FitnessFrenzy(BuddySpecies::from_sequence(slot_index))
            }
            Self::CodeBuddyStandard => {
                BuddyIconId::CodeBuddyStandard(StandardBuddy::from_sequence(slot_index))
            }
            Self::Agent => {
                let kind = ctx
                    .detected_agent
                    .and_then(|raw| DetectedAgentKind::parse(raw).ok())
                    .unwrap_or(DetectedAgentKind::Shell);
                BuddyIconId::Agent(kind)
            }
        }
    }

    /// Parses a case-insensitive icon pack slug or display label.
    ///
    /// Returns `Err(BuddyError::UnknownIconPack)` when `raw` does not match any registered pack.
    pub fn parse(raw: &str) -> Result<Self, BuddyError> {
        let normalized = normalize_identifier(raw);
        match normalized.as_str() {
            "fitnessfrenzy" => Ok(Self::FitnessFrenzy),
            "codebuddystandard" | "codebuddy" | "standard" => Ok(Self::CodeBuddyStandard),
            "agent" | "agentauto" | "auto" => Ok(Self::Agent),
            _ => Err(BuddyError::UnknownIconPack(raw.trim().to_string())),
        }
    }
}

/// Eight animated geometric companions shipping in the `CodeBuddyStandard` icon pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StandardBuddy {
    /// Rounded indigo squircle companion ("Buddy").
    Squircle,
    /// Friendly emerald capsule companion ("Pip").
    Pill,
    /// Four-point amber diamond star companion ("Nova").
    Spark,
    /// Soft rounded cyan hexagon companion ("Hex").
    Hex,
    /// Pillowy sky-blue cloud companion ("Puff").
    Cloud,
    /// Soft beveled coral cube companion ("Bit").
    Cube,
    /// Violet orb with tilted orbital ring companion ("Orb").
    Orbit,
    /// Teal wavy-hemmed friendly ghost companion ("Wisp").
    Ghost,
}

impl StandardBuddy {
    /// Complete ordered roster of all 8 `CodeBuddyStandard` companions.
    pub const ALL: [Self; 8] = [
        Self::Squircle,
        Self::Pill,
        Self::Spark,
        Self::Hex,
        Self::Cloud,
        Self::Cube,
        Self::Orbit,
        Self::Ghost,
    ];

    /// Picks a deterministic default companion for a zero-based sequence index.
    pub const fn from_sequence(sequence_index: usize) -> Self {
        Self::ALL[sequence_index % Self::ALL.len()]
    }

    /// Zero-based index matching `StandardBuddy::ALL`.
    pub const fn index(self) -> usize {
        match self {
            Self::Squircle => 0,
            Self::Pill => 1,
            Self::Spark => 2,
            Self::Hex => 3,
            Self::Cloud => 4,
            Self::Cube => 5,
            Self::Orbit => 6,
            Self::Ghost => 7,
        }
    }

    /// Number of deterministic animation frames per pose for this companion.
    pub const fn frame_count(self) -> usize {
        let _ = self;
        STANDARD_BUDDY_FRAME_COUNT
    }

    /// Friendly display name rendered in the Buddy Character Picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Squircle => "Buddy",
            Self::Pill => "Pip",
            Self::Spark => "Nova",
            Self::Hex => "Hex",
            Self::Cloud => "Puff",
            Self::Cube => "Bit",
            Self::Orbit => "Orb",
            Self::Ghost => "Wisp",
        }
    }

    /// Canonical snake_case identifier used in `"<pack>:<slug>"` wire IDs.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Squircle => "squircle",
            Self::Pill => "pill",
            Self::Spark => "spark",
            Self::Hex => "hex",
            Self::Cloud => "cloud",
            Self::Cube => "cube",
            Self::Orbit => "orbit",
            Self::Ghost => "ghost",
        }
    }

    /// Parses a case-insensitive companion slug or friendly label.
    ///
    /// Returns `Err(BuddyError::UnknownIconId)` when `raw` does not match any `StandardBuddy`.
    pub fn parse(raw: &str) -> Result<Self, BuddyError> {
        let normalized = normalize_identifier(raw);
        match normalized.as_str() {
            "squircle" | "buddy" => Ok(Self::Squircle),
            "pill" | "pip" => Ok(Self::Pill),
            "spark" | "nova" => Ok(Self::Spark),
            "hex" => Ok(Self::Hex),
            "cloud" | "puff" => Ok(Self::Cloud),
            "cube" | "bit" => Ok(Self::Cube),
            "orbit" | "orb" => Ok(Self::Orbit),
            "ghost" | "wisp" => Ok(Self::Ghost),
            _ => Err(BuddyError::UnknownIconId(raw.trim().to_string())),
        }
    }
}

/// Unified built-in icon identifier spanning every registered `IconPackId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuddyIconId {
    /// Pixel-art pet from the Fitness Frenzy pack.
    FitnessFrenzy(BuddySpecies),
    /// Anti-aliased geometric companion from the Code Buddy Standard pack.
    CodeBuddyStandard(StandardBuddy),
    /// Live auto-detected coding agent or shell icon from the Agent pack.
    Agent(DetectedAgentKind),
}

impl BuddyIconId {
    /// Total count of built-in icons across all packs, sizing flat O(1) sprite-atlas caches.
    pub const TOTAL_COUNT: usize =
        BuddySpecies::ALL.len() + StandardBuddy::ALL.len() + DetectedAgentKind::ALL.len();

    /// Returns the owning `IconPackId` for this icon.
    pub const fn pack(self) -> IconPackId {
        match self {
            Self::FitnessFrenzy(_) => IconPackId::FitnessFrenzy,
            Self::CodeBuddyStandard(_) => IconPackId::CodeBuddyStandard,
            Self::Agent(_) => IconPackId::Agent,
        }
    }

    /// Returns a contiguous zero-based index (`0..Self::TOTAL_COUNT`) for zero-alloc frame signatures
    /// and flat `BuddySpriteAtlas` lookups (`0..13` matches `species_index` for backward compatibility).
    pub const fn dense_index(self) -> usize {
        match self {
            Self::FitnessFrenzy(species) => species_index(species),
            Self::CodeBuddyStandard(buddy) => BuddySpecies::ALL.len() + buddy.index(),
            Self::Agent(kind) => BuddySpecies::ALL.len() + StandardBuddy::ALL.len() + kind.index(),
        }
    }

    /// Number of deterministic animation frames per pose for this icon.
    pub const fn frame_count(self) -> usize {
        match self {
            Self::FitnessFrenzy(species) => species.frame_count(),
            Self::CodeBuddyStandard(buddy) => buddy.frame_count(),
            Self::Agent(kind) => kind.frame_count(),
        }
    }

    /// Human-readable character display label shown in the picker grid.
    pub const fn label(self) -> &'static str {
        match self {
            Self::FitnessFrenzy(species) => species.label(),
            Self::CodeBuddyStandard(buddy) => buddy.label(),
            Self::Agent(kind) => kind.label(),
        }
    }

    /// Character slug within its pack (for example `"mumbo"`, `"squircle"`, or `"claude_code"`).
    pub const fn slug(self) -> &'static str {
        match self {
            Self::FitnessFrenzy(species) => species.slug(),
            Self::CodeBuddyStandard(buddy) => buddy.slug(),
            Self::Agent(kind) => kind.slug(),
        }
    }

    /// Canonical `"<pack>:<slug>"` wire identifier persisted in `sessions.json` and MCP responses.
    pub fn wire_id(self) -> String {
        format!("{}:{}", self.pack().slug(), self.slug())
    }

    /// Parses a canonical `"<pack>:<slug>"` wire identifier into a `BuddyIconId`.
    ///
    /// Returns `Err(BuddyError::UnknownIconPack)` for an unrecognized pack prefix or
    /// `Err(BuddyError::UnknownIconId)` for missing `:` syntax or an unrecognized character slug.
    pub fn parse_wire_id(raw: &str) -> Result<Self, BuddyError> {
        let trimmed = raw.trim();
        let Some((raw_pack, raw_character)) = trimmed.split_once(':') else {
            return Err(BuddyError::UnknownIconId(trimmed.to_string()));
        };
        let pack = IconPackId::parse(raw_pack)?;
        match pack {
            IconPackId::FitnessFrenzy => parse_species_name(raw_character)
                .map(Self::FitnessFrenzy)
                .map_err(|_| BuddyError::UnknownIconId(trimmed.to_string())),
            IconPackId::CodeBuddyStandard => StandardBuddy::parse(raw_character)
                .map(Self::CodeBuddyStandard)
                .map_err(|_| BuddyError::UnknownIconId(trimmed.to_string())),
            IconPackId::Agent => DetectedAgentKind::parse(raw_character)
                .map(Self::Agent)
                .map_err(|_| BuddyError::UnknownIconId(trimmed.to_string())),
        }
    }

    /// Extracts the underlying Fitness Frenzy `BuddySpecies` when this icon belongs to Pack 1.
    pub const fn as_fitness_frenzy(self) -> Option<BuddySpecies> {
        match self {
            Self::FitnessFrenzy(species) => Some(species),
            Self::CodeBuddyStandard(_) | Self::Agent(_) => None,
        }
    }
}

/// Strips common identifier punctuation and lowercases ASCII for forgiving name parsing (`RULE-027`).
pub(crate) fn normalize_identifier(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | ' ' | '.' | '(' | ')'))
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}
