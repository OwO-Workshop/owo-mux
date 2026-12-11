use crate::agent_detect::DetectedAgentKind;
use crate::buddies::BuddyError;
use crate::domain::Session;
use crate::theme::{ThemeColors, ThemePreset};

/// Number of animation frames per pose for every built-in `OwOStandard` companion.
pub const STANDARD_BUDDY_FRAME_COUNT: usize = 8;

/// Built-in OwO Standard icons exposed via `IconPackId::OwOStandard::icons()`.
const OWO_STANDARD_ICONS: [BuddyIconId; StandardBuddy::ALL.len()] = [
    BuddyIconId::OwOStandard(StandardBuddy::Pincer),
    BuddyIconId::OwOStandard(StandardBuddy::OwoBot),
    BuddyIconId::OwOStandard(StandardBuddy::Neko),
    BuddyIconId::OwOStandard(StandardBuddy::Clack),
    BuddyIconId::OwOStandard(StandardBuddy::Pip),
    BuddyIconId::OwOStandard(StandardBuddy::Hex),
    BuddyIconId::OwOStandard(StandardBuddy::Spark),
    BuddyIconId::OwOStandard(StandardBuddy::Wisp),
    BuddyIconId::OwOStandard(StandardBuddy::Hoot),
    BuddyIconId::OwOStandard(StandardBuddy::Squid),
    BuddyIconId::OwOStandard(StandardBuddy::Sprout),
    BuddyIconId::OwOStandard(StandardBuddy::Byte),
    BuddyIconId::OwOStandard(StandardBuddy::Moth),
    BuddyIconId::OwOStandard(StandardBuddy::Bolt),
    BuddyIconId::OwOStandard(StandardBuddy::Shell),
    BuddyIconId::OwOStandard(StandardBuddy::Cloud),
];

/// Built-in Agent (Auto) icons exposed via `IconPackId::Agent::icons()`.
const AGENT_ICONS: [BuddyIconId; DetectedAgentKind::ALL.len()] = [
    BuddyIconId::Agent(DetectedAgentKind::ClaudeCode),
    BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity),
    BuddyIconId::Agent(DetectedAgentKind::GeminiCli),
    BuddyIconId::Agent(DetectedAgentKind::Codex),
    BuddyIconId::Agent(DetectedAgentKind::Grok),
    BuddyIconId::Agent(DetectedAgentKind::Kimi),
    BuddyIconId::Agent(DetectedAgentKind::OpenCli),
    BuddyIconId::Agent(DetectedAgentKind::Shell),
];

/// Borrowed Session metadata passed into `IconPackId::resolve_default_icon` so context-driven
/// packs (such as the live `"Agent (Auto)"` pack) plug in without changing call sites.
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
    /// Clean-room 16-character minimal 2-color OwO Standard pixel companion kit (`pincer` #1 flagship).
    #[default]
    OwOStandard,
    /// Context-driven pack that morphs live to match the coding agent running in each Session.
    Agent,
}

impl IconPackId {
    /// Ordered list of every registered icon pack rendered in pickers and Settings strips.
    pub const ALL: [Self; 2] = [Self::OwOStandard, Self::Agent];

    /// Zero-based index matching `IconPackId::ALL`.
    pub const fn index(self) -> usize {
        match self {
            Self::OwOStandard => 0,
            Self::Agent => 1,
        }
    }

    /// Canonical snake_case identifier used in `sessions.json`, `settings.json`, and MCP payloads.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::OwOStandard => "owo_standard",
            Self::Agent => "agent",
        }
    }

    /// Human-readable pack tab and Settings heading label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OwOStandard => "OwO",
            Self::Agent => "Agent (Auto)",
        }
    }

    /// Returns the ordered selectable icons belonging to this pack without allocating.
    pub const fn icons(self) -> &'static [BuddyIconId] {
        match self {
            Self::OwOStandard => &OWO_STANDARD_ICONS,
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
            Self::OwOStandard => BuddyIconId::OwOStandard(StandardBuddy::from_sequence(slot_index)),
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
            "owostandard" | "owo" | "standard" | "fitnessfrenzy" => Ok(Self::OwOStandard),
            "agent" | "agentauto" | "auto" => Ok(Self::Agent),
            _ => Err(BuddyError::UnknownIconPack(raw.trim().to_string())),
        }
    }
}

/// Sixteen clean-room 2-color Pincer-family pixel companions shipping in `IconPackId::OwOStandard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StandardBuddy {
    /// Flagship blocky pixel crab with raised claws and 4 legs (`#FF6A5C`, "Pincer").
    Pincer,
    /// Blocky invader-bot with 2 antenna nubs and 2 feet (`#8DB4FF`, "Owo").
    OwoBot,
    /// Blocky pixel cat with 2 triangle ears and tiny tail (`#7C5CFF`, "Neko").
    Neko,
    /// Blocky keycap-critter with top switch stem and 2 feet (`#C8A86B`, "Clack").
    Clack,
    /// Blocky blob/frog-bot with tiny arms and 2 feet (`#56D364`, "Pip").
    Pip,
    /// Blocky hex chip-critter with 2 feelers and 3 pin-feet (`#39C5CF`, "Hex").
    Hex,
    /// Blocky axolotl/star-tuft critter with side frills and 2 feet (`#E3B341`, "Spark").
    Spark,
    /// Blocky 3-bump wavy pixel ghost (`#949494`, "Wisp").
    Wisp,
    /// Blocky pixel owl with twin ear-tufts, flapping side wings, and 2 talon-feet (`#C8A86B`, "Hoot").
    Hoot,
    /// Blocky pixel squid/octo with domed mantle, tiny side fins, and 4 wiggly tentacles (`#39C5CF`, "Squid").
    Squid,
    /// Blocky pixel seedling/radish critter with 2-leaf top sprout and 2 stubby feet (`#56D364`, "Sprout").
    Sprout,
    /// Blocky pixel mini-dino/chomper with dorsal spikes, tiny tail, and 2 stomping feet (`#FF6A5C`, "Byte").
    Byte,
    /// Blocky pixel moth/bat critter with feathery twin antennae and wide flapping wings (`#7C5CFF`, "Moth").
    Moth,
    /// Blocky pixel zap-fox with tall pointed ears, lightning tail, and 2 quick feet (`#E3B341`, "Bolt").
    Bolt,
    /// Blocky pixel turtle/shell-bot with ridged dome shell and 3 stubby feet (`#8DB4FF`, "Shell").
    Shell,
    /// Blocky pixel cumulus/puff critter with 3-lobe cloud crown and floating rain-drop feet (`#949494`, "Cloud").
    Cloud,
}

impl StandardBuddy {
    /// Complete ordered roster of all 16 `OwOStandard` companions (`pincer` #1 flagship).
    pub const ALL: [Self; 16] = [
        Self::Pincer,
        Self::OwoBot,
        Self::Neko,
        Self::Clack,
        Self::Pip,
        Self::Hex,
        Self::Spark,
        Self::Wisp,
        Self::Hoot,
        Self::Squid,
        Self::Sprout,
        Self::Byte,
        Self::Moth,
        Self::Bolt,
        Self::Shell,
        Self::Cloud,
    ];

    /// Picks a deterministic default companion for a zero-based sequence index.
    pub const fn from_sequence(sequence_index: usize) -> Self {
        Self::ALL[sequence_index % Self::ALL.len()]
    }

    /// Zero-based index matching `StandardBuddy::ALL` and row group in `owo-buddies-sheet.png`.
    pub const fn index(self) -> usize {
        match self {
            Self::Pincer => 0,
            Self::OwoBot => 1,
            Self::Neko => 2,
            Self::Clack => 3,
            Self::Pip => 4,
            Self::Hex => 5,
            Self::Spark => 6,
            Self::Wisp => 7,
            Self::Hoot => 8,
            Self::Squid => 9,
            Self::Sprout => 10,
            Self::Byte => 11,
            Self::Moth => 12,
            Self::Bolt => 13,
            Self::Shell => 14,
            Self::Cloud => 15,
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
            Self::Pincer => "Pincer",
            Self::OwoBot => "Owo",
            Self::Neko => "Neko",
            Self::Clack => "Clack",
            Self::Pip => "Pip",
            Self::Hex => "Hex",
            Self::Spark => "Spark",
            Self::Wisp => "Wisp",
            Self::Hoot => "Hoot",
            Self::Squid => "Squid",
            Self::Sprout => "Sprout",
            Self::Byte => "Byte",
            Self::Moth => "Moth",
            Self::Bolt => "Bolt",
            Self::Shell => "Shell",
            Self::Cloud => "Cloud",
        }
    }

    /// Canonical snake_case identifier used in `"<pack>:<slug>"` wire IDs and MCP payloads.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Pincer => "pincer",
            Self::OwoBot => "owo_bot",
            Self::Neko => "neko",
            Self::Clack => "clack",
            Self::Pip => "pip",
            Self::Hex => "hex",
            Self::Spark => "spark",
            Self::Wisp => "wisp",
            Self::Hoot => "hoot",
            Self::Squid => "squid",
            Self::Sprout => "sprout",
            Self::Byte => "byte",
            Self::Moth => "moth",
            Self::Bolt => "bolt",
            Self::Shell => "shell",
            Self::Cloud => "cloud",
        }
    }

    /// Canonical flat signature RGB color from `owo-spec/tokens/tokens.json` used to decode the source silhouette mask.
    pub const fn signature_rgb(self) -> [u8; 3] {
        match self {
            Self::Pincer => [0xFF, 0x6A, 0x5C],
            Self::OwoBot => [0x8D, 0xB4, 0xFF],
            Self::Neko => [0x7C, 0x5C, 0xFF],
            Self::Clack => [0xC8, 0xA8, 0x6B],
            Self::Pip => [0x56, 0xD3, 0x64],
            Self::Hex => [0x39, 0xC5, 0xCF],
            Self::Spark => [0xE3, 0xB3, 0x41],
            Self::Wisp => [0x94, 0x94, 0x94],
            Self::Hoot => [0xC8, 0xA8, 0x6B],
            Self::Squid => [0x39, 0xC5, 0xCF],
            Self::Sprout => [0x56, 0xD3, 0x64],
            Self::Byte => [0xFF, 0x6A, 0x5C],
            Self::Moth => [0x7C, 0x5C, 0xFF],
            Self::Bolt => [0xE3, 0xB3, 0x41],
            Self::Shell => [0x8D, 0xB4, 0xFF],
            Self::Cloud => [0x94, 0x94, 0x94],
        }
    }

    /// Canonical Figma Page 17.2 semantic theme color-slot key (`states.*` / `brand.*`).
    pub const fn semantic_slot_name(self) -> &'static str {
        match self {
            Self::Pincer | Self::Byte => "states.alert",
            Self::OwoBot | Self::Shell => "brand.starlight",
            Self::Neko | Self::Moth => "states.idle",
            Self::Clack | Self::Hoot => "brand.brass",
            Self::Pip | Self::Sprout => "states.happy",
            Self::Hex | Self::Squid => "states.thinking",
            Self::Spark | Self::Bolt => "states.working",
            Self::Wisp | Self::Cloud => "brand.keycapGray",
        }
    }

    /// Resolves this Buddy's matte primary body RGB from the active `ThemeColors` semantic slot (zero hardcoded body hexes).
    pub fn theme_body_rgb(self, colors: &ThemeColors) -> [u8; 3] {
        match self.semantic_slot_name() {
            "states.alert" => rgb_u32_to_bytes(colors.status_error),
            "brand.starlight" => rgb_u32_to_bytes(colors.border_accent),
            "states.idle" => rgb_u32_to_bytes(colors.status_stopped),
            "brand.brass" => rgb_u32_to_bytes(colors.accent_primary),
            "states.happy" => rgb_u32_to_bytes(colors.status_running),
            "states.thinking" => resolve_thinking_accent_rgb(colors),
            "states.working" => rgb_u32_to_bytes(colors.status_attention),
            _ => rgb_u32_to_bytes(colors.text_muted),
        }
    }

    /// Canonical warm-white eye RGB (`#FFFFFF`, never black) invariant across all 9 dark and light themes.
    pub const fn warm_white_eye_rgb() -> [u8; 3] {
        [0xFF, 0xFF, 0xFF]
    }

    /// Parses a case-insensitive companion slug or friendly label.
    ///
    /// Returns `Err(BuddyError::UnknownIconId)` when `raw` does not match any `StandardBuddy`.
    pub fn parse(raw: &str) -> Result<Self, BuddyError> {
        let normalized = normalize_identifier(raw);
        match normalized.as_str() {
            "pincer" | "crab" => Ok(Self::Pincer),
            "owobot" | "owo" => Ok(Self::OwoBot),
            "neko" | "cat" => Ok(Self::Neko),
            "clack" | "keycap" => Ok(Self::Clack),
            "pip" | "frog" => Ok(Self::Pip),
            "hex" | "chip" => Ok(Self::Hex),
            "spark" | "axolotl" => Ok(Self::Spark),
            "wisp" | "ghost" => Ok(Self::Wisp),
            "hoot" | "owl" => Ok(Self::Hoot),
            "squid" | "octo" | "octopus" => Ok(Self::Squid),
            "sprout" | "seedling" | "radish" => Ok(Self::Sprout),
            "byte" | "dino" => Ok(Self::Byte),
            "moth" | "bat" => Ok(Self::Moth),
            "bolt" | "fox" => Ok(Self::Bolt),
            "shell" | "turtle" => Ok(Self::Shell),
            "cloud" | "puff" => Ok(Self::Cloud),
            _ => Err(BuddyError::UnknownIconId(raw.trim().to_string())),
        }
    }
}

/// Unified built-in icon identifier spanning every registered `IconPackId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuddyIconId {
    /// Clean-room 2-color pixel companion from the OwO Standard pack.
    OwOStandard(StandardBuddy),
    /// Live auto-detected coding agent or shell icon from the Agent pack.
    Agent(DetectedAgentKind),
}

impl BuddyIconId {
    /// Total count of built-in icons across all packs, sizing flat O(1) sprite-atlas caches.
    pub const TOTAL_COUNT: usize = StandardBuddy::ALL.len() + DetectedAgentKind::ALL.len();

    /// Returns the owning `IconPackId` for this icon.
    pub const fn pack(self) -> IconPackId {
        match self {
            Self::OwOStandard(_) => IconPackId::OwOStandard,
            Self::Agent(_) => IconPackId::Agent,
        }
    }

    /// Returns a contiguous zero-based index (`0..Self::TOTAL_COUNT`) for zero-alloc frame signatures
    /// and flat `BuddySpriteAtlas` lookups.
    pub const fn dense_index(self) -> usize {
        match self {
            Self::OwOStandard(buddy) => buddy.index(),
            Self::Agent(kind) => StandardBuddy::ALL.len() + kind.index(),
        }
    }

    /// Number of deterministic animation frames per pose for this icon.
    pub const fn frame_count(self) -> usize {
        match self {
            Self::OwOStandard(buddy) => buddy.frame_count(),
            Self::Agent(kind) => kind.frame_count(),
        }
    }

    /// Human-readable character display label shown in the picker grid.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OwOStandard(buddy) => buddy.label(),
            Self::Agent(kind) => kind.label(),
        }
    }

    /// Character slug within its pack (for example `"pincer"` or `"claude_code"`).
    pub const fn slug(self) -> &'static str {
        match self {
            Self::OwOStandard(buddy) => buddy.slug(),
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
            IconPackId::OwOStandard => StandardBuddy::parse(raw_character)
                .map(Self::OwOStandard)
                .map_err(|_| BuddyError::UnknownIconId(trimmed.to_string())),
            IconPackId::Agent => DetectedAgentKind::parse(raw_character)
                .map(Self::Agent)
                .map_err(|_| BuddyError::UnknownIconId(trimmed.to_string())),
        }
    }

    /// Extracts the underlying `StandardBuddy` when this icon belongs to `IconPackId::OwOStandard`.
    pub const fn as_owo_standard(self) -> Option<StandardBuddy> {
        match self {
            Self::OwOStandard(buddy) => Some(buddy),
            Self::Agent(_) => None,
        }
    }
}

/// Unpacks a `0xRRGGBB` theme token integer into `[r, g, b]` bytes.
#[inline]
const fn rgb_u32_to_bytes(color: u32) -> [u8; 3] {
    [
        ((color >> 16) & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        (color & 0xFF) as u8,
    ]
}

/// Resolves the canonical `states.thinking` cyan/teal RGB token for `colors`, falling back to `border_accent` for custom palettes.
fn resolve_thinking_accent_rgb(colors: &ThemeColors) -> [u8; 3] {
    for preset in ThemePreset::ALL {
        let base = ThemeColors::from_preset(preset);
        if base.bg_window == colors.bg_window
            && base.bg_panel == colors.bg_panel
            && base.accent_primary == colors.accent_primary
            && base.border_accent == colors.border_accent
        {
            return match preset {
                ThemePreset::OwoBrass => [0x39, 0xC5, 0xCF],
                ThemePreset::Midnight => [0x38, 0xBD, 0xF8],
                ThemePreset::Nord => [0x88, 0xC0, 0xD0],
                ThemePreset::Gruvbox => [0x8E, 0xC0, 0x7C],
                ThemePreset::Catppuccin => [0x94, 0xE2, 0xD5],
                ThemePreset::TokyoNight => [0x7D, 0xCF, 0xFF],
                ThemePreset::MonochromeDark => [0xB3, 0xB3, 0xB3],
                ThemePreset::SlateLight => [0x0E, 0x74, 0x90],
                ThemePreset::MonochromeLight => [0x40, 0x40, 0x40],
            };
        }
    }
    rgb_u32_to_bytes(colors.border_accent)
}

/// Strips common identifier punctuation and lowercases ASCII for forgiving name parsing (`RULE-027`).
pub(crate) fn normalize_identifier(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | ' ' | '.' | '(' | ')'))
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}
