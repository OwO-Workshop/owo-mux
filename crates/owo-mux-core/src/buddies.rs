use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::controller::CockpitController;
use crate::domain::{BuddySpecies, Session, SessionId, SessionStatus};
use crate::icon_packs::{BuddyIconId, IconPackId, SessionIconContext, StandardBuddy};
use crate::power::{
    LID_SAFE_BADGE_PREFIX, LID_SAFE_BADGE_SUFFIX, lid_safe_badge_host_name, lid_safe_badge_label,
};

/// Single Unicode horizontal ellipsis appended when Buddy labels or notes exceed their character cap.
const ELLIPSIS_CHAR: char = '\u{2026}';
/// UTF-8 string slice matching `ELLIPSIS_CHAR` (`RULE-027`).
const ELLIPSIS_UTF8: &str = "\u{2026}";

/// Number of deterministic animation frames cycled per built-in Buddy pose across all 4 poses.
pub const BUDDY_ANIMATION_FRAME_COUNT: usize = 8;
/// Logical pixel grid width and height (`16x16` upscaled 4x to `64x64` Retina) for built-in OwO Standard Buddies.
pub const BUDDY_SPRITE_GRID_SIZE: usize = 16;
/// Maximum allowed width or height in pixels for an agent-supplied custom RGBA Buddy sprite.
pub const MAX_CUSTOM_SPRITE_DIM: u32 = 128;
/// Frame duration in milliseconds for `BuddyPose::Typing` (8 fps).
pub const TYPING_FRAME_DURATION_MS: u64 = 125;
/// Frame duration in milliseconds for `BuddyPose::Waving` (8 fps lively hop with `!` badge).
pub const WAVING_FRAME_DURATION_MS: u64 = 125;
/// Frame duration in milliseconds for `BuddyPose::Snoozing` (2 fps dimmed rest with drifting `z`).
pub const SNOOZING_FRAME_DURATION_MS: u64 = 500;
/// Frame duration in milliseconds for `BuddyPose::Alarmed` (~9 fps urgent shake with `?` badge).
pub const ALARMED_FRAME_DURATION_MS: u64 = 110;
/// Maximum character count for a compact Ticket/project pill underneath a Buddy.
pub const MAX_PILL_LABEL_CHARS: usize = 16;
/// Maximum character count for an agent-supplied custom Buddy note (`set_buddy_note`).
pub const MAX_CUSTOM_NOTE_CHARS: usize = 32;
/// Maximum character count rendered inline beside a Buddy sprite so cards stay compact inside the 56 px sliver.
pub const MAX_BUDDY_NOTE_DISPLAY_CHARS: usize = 18;
/// Consecutive rapid clicks on the `"Choose Character"` header required to unlock hidden local Buddy packs.
pub const EASTER_EGG_REQUIRED_CLICKS: u8 = 8;
/// Maximum allowed inter-click gap in milliseconds before the Easter egg click streak resets.
pub const EASTER_EGG_MAX_CLICK_GAP_MS: u64 = 700;
/// Number of RGBA channels per pixel in custom sprite buffers.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// FNV-1a 64-bit offset basis for deterministic frame signature hashing.
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime multiplier for deterministic frame signature hashing.
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

/// Visual animation pose derived from a Session's live status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuddyPose {
    /// Session is actively running (`SessionStatus::Running`) — lively 8 FPS sprite animation with blink on frame 6.
    Typing,
    /// Session requires user input (`SessionStatus::NeedsAttention`) — energetic hop with white `!` badge.
    Waving,
    /// Session is stopped (`SessionStatus::Stopped`) — slow ~62% dimmed rest with drifting white `z`.
    Snoozing,
    /// Session encountered an error (`SessionStatus::Error`) — urgent shake with flashing white `?` badge.
    Alarmed,
}

impl BuddyPose {
    /// Fixed ordered list of every supported Buddy pose.
    pub const ALL: [Self; 4] = [Self::Typing, Self::Waving, Self::Snoozing, Self::Alarmed];

    /// Zero-based index matching `BuddyPose::ALL` for O(1) sprite-atlas lookups.
    pub const fn index(self) -> usize {
        match self {
            Self::Typing => 0,
            Self::Waving => 1,
            Self::Snoozing => 2,
            Self::Alarmed => 3,
        }
    }

    /// Frame cadence duration in milliseconds for this pose.
    pub const fn frame_duration_ms(self) -> u64 {
        match self {
            Self::Typing => TYPING_FRAME_DURATION_MS,
            Self::Waving => WAVING_FRAME_DURATION_MS,
            Self::Snoozing => SNOOZING_FRAME_DURATION_MS,
            Self::Alarmed => ALARMED_FRAME_DURATION_MS,
        }
    }
}

/// Typed validation errors for Buddy customization seams (`set_buddy_species`, `set_buddy_sprite`, `set_buddy_note`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuddyError {
    /// Supplied species string did not match any supported `BuddySpecies`.
    UnknownSpeciesName(String),
    /// Supplied icon pack string did not match any registered `IconPackId`.
    UnknownIconPack(String),
    /// Supplied `"<pack>:<slug>"` or companion name did not match any registered `BuddyIconId`.
    UnknownIconId(String),
    /// Custom sprite dimensions must be strictly positive and within `MAX_CUSTOM_SPRITE_DIM`.
    InvalidSpriteDimensions { width: u32, height: u32 },
    /// Custom RGBA byte slice length did not equal `width * height * 4`.
    SpriteBufferLengthMismatch { expected: usize, actual: usize },
    /// Custom note text was empty or whitespace-only (pass `None` to clear).
    EmptyNote,
    /// Custom note exceeded `MAX_CUSTOM_NOTE_CHARS`.
    NoteTooLong { max: usize, actual: usize },
}

impl fmt::Display for BuddyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSpeciesName(name) => write!(f, "unknown buddy species: {name}"),
            Self::UnknownIconPack(pack) => write!(f, "unknown buddy icon pack: {pack}"),
            Self::UnknownIconId(icon) => write!(f, "unknown buddy icon: {icon}"),
            Self::InvalidSpriteDimensions { width, height } => write!(
                f,
                "invalid custom buddy sprite dimensions {width}x{height} (must be 1..={MAX_CUSTOM_SPRITE_DIM})"
            ),
            Self::SpriteBufferLengthMismatch { expected, actual } => write!(
                f,
                "custom buddy sprite RGBA buffer length {actual} does not match expected {expected}"
            ),
            Self::EmptyNote => write!(f, "buddy note cannot be empty or whitespace-only"),
            Self::NoteTooLong { max, actual } => {
                write!(
                    f,
                    "buddy note length {actual} exceeds maximum {max} characters"
                )
            }
        }
    }
}

impl std::error::Error for BuddyError {}

/// Validated custom RGBA pixel grid supplied for a Buddy via `set_buddy_sprite`.
///
/// Fields stay private behind read-only getters so dimensions, buffer length, and `content_hash`
/// remain invariant after construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSpriteGrid {
    /// Validated horizontal pixel count (`1..=MAX_CUSTOM_SPRITE_DIM`).
    width: u32,
    /// Validated vertical pixel count (`1..=MAX_CUSTOM_SPRITE_DIM`).
    height: u32,
    /// Tightly packed RGBA8 pixel bytes (`width * height * 4` bytes) shared cheaply across Buddy frame projections.
    rgba: Arc<[u8]>,
    /// Precomputed 64-bit FNV-1a hash of `(width, height, rgba)` for renderer texture cache keys.
    content_hash: u64,
}

impl CustomSpriteGrid {
    /// Validates dimensions and RGBA byte length before constructing a custom sprite grid.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, BuddyError> {
        if width == 0
            || height == 0
            || width > MAX_CUSTOM_SPRITE_DIM
            || height > MAX_CUSTOM_SPRITE_DIM
        {
            return Err(BuddyError::InvalidSpriteDimensions { width, height });
        }

        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or(BuddyError::InvalidSpriteDimensions { width, height })?;
        let expected_bytes = pixel_count
            .checked_mul(RGBA_BYTES_PER_PIXEL)
            .ok_or(BuddyError::InvalidSpriteDimensions { width, height })?;

        if rgba.len() != expected_bytes {
            return Err(BuddyError::SpriteBufferLengthMismatch {
                expected: expected_bytes,
                actual: rgba.len(),
            });
        }

        let mut hash = fnv1a_u64(FNV1A_OFFSET_BASIS, u64::from(width));
        hash = fnv1a_u64(hash, u64::from(height));
        hash = fnv1a_bytes(hash, &rgba);

        Ok(Self {
            width,
            height,
            rgba: Arc::from(rgba),
            content_hash: hash,
        })
    }

    /// Returns the validated pixel width of this custom grid.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the validated pixel height of this custom grid.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns the validated RGBA pixel slice (`width * height * 4` bytes).
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Returns the deterministic FNV-1a content hash used for renderer texture caching.
    pub const fn content_hash(&self) -> u64 {
        self.content_hash
    }
}

/// Multi-state animated custom Buddy character holding validated `CustomSpriteGrid` frames per pose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomBuddyCharacter {
    /// Validated lowercase asset slug matching `assets/buddies/<id>/`.
    id: String,
    /// Human-readable display label shown in the Choose Character picker.
    label: String,
    /// Frames played for `BuddyPose::Snoozing` (`SessionStatus::Stopped`).
    idle: Vec<CustomSpriteGrid>,
    /// Frames played for `BuddyPose::Typing` (`SessionStatus::Running`).
    working: Vec<CustomSpriteGrid>,
    /// Frames played for `BuddyPose::Waving` (`SessionStatus::NeedsAttention`).
    attention: Vec<CustomSpriteGrid>,
    /// Frames played for `BuddyPose::Alarmed` (`SessionStatus::Error`).
    error: Vec<CustomSpriteGrid>,
}

impl CustomBuddyCharacter {
    /// Constructs an animated custom Buddy character from non-empty per-pose frame slices.
    pub fn new(
        id: String,
        label: String,
        idle: Vec<CustomSpriteGrid>,
        working: Vec<CustomSpriteGrid>,
        attention: Vec<CustomSpriteGrid>,
        error: Vec<CustomSpriteGrid>,
    ) -> Self {
        Self {
            id,
            label,
            idle,
            working,
            attention,
            error,
        }
    }

    /// Returns the validated lowercase asset slug for this custom Buddy character.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the human-readable display label for this custom Buddy character.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns the ordered animation frames associated with `pose`.
    pub fn frames_for_pose(&self, pose: BuddyPose) -> &[CustomSpriteGrid] {
        match pose {
            BuddyPose::Snoozing => &self.idle,
            BuddyPose::Typing => &self.working,
            BuddyPose::Waving => &self.attention,
            BuddyPose::Alarmed => &self.error,
        }
    }

    /// Returns the deterministic frame for `(session_id, pose, now_ms)` with whole-frame session stagger.
    pub fn frame_for_session(
        &self,
        session_id: SessionId,
        pose: BuddyPose,
        now_ms: u64,
    ) -> Option<&CustomSpriteGrid> {
        let frames = self.frames_for_pose(pose);
        let frame_count = frames.len() as u64;
        if frame_count == 0 {
            return None;
        }
        let stagger_slot = session_id.raw().saturating_sub(1) % frame_count;
        let step = now_ms / pose.frame_duration_ms();
        let idx = (step.wrapping_add(stagger_slot) % frame_count) as usize;
        frames.get(idx)
    }

    /// Returns the deterministic preview frame at `(pose, now_ms)` without session stagger.
    pub fn preview_frame_at(&self, pose: BuddyPose, now_ms: u64) -> Option<&CustomSpriteGrid> {
        let frames = self.frames_for_pose(pose);
        let frame_count = frames.len() as u64;
        if frame_count == 0 {
            return None;
        }
        let step = now_ms / pose.frame_duration_ms();
        let idx = (step % frame_count) as usize;
        frames.get(idx)
    }
}

/// Outcome returned by `EasterEggClickTracker::register_click` on each rapid click event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EasterEggClickOutcome {
    /// Click streak advanced without reaching `EASTER_EGG_REQUIRED_CLICKS` yet.
    Progress {
        /// Current consecutive rapid click count (`1..EASTER_EGG_REQUIRED_CLICKS`).
        clicks: u8,
        /// Target click count needed to unlock (`EASTER_EGG_REQUIRED_CLICKS`).
        required: u8,
    },
    /// Streak reached `EASTER_EGG_REQUIRED_CLICKS` within the rapid-click window and reset.
    Unlocked,
}

/// Pure monotonic-clock state machine tracking 8 consecutive rapid clicks to unlock hidden local Buddy packs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EasterEggClickTracker {
    /// Current count of consecutive clicks within `EASTER_EGG_MAX_CLICK_GAP_MS`.
    clicks: u8,
    /// Monotonic millisecond timestamp of the previous click, if any.
    last_click_ms: Option<u64>,
}

impl EasterEggClickTracker {
    /// Creates a fresh tracker with zero recorded clicks.
    pub const fn new() -> Self {
        Self {
            clicks: 0,
            last_click_ms: None,
        }
    }

    /// Returns the current consecutive rapid-click count.
    pub const fn clicks(&self) -> u8 {
        self.clicks
    }

    /// Resets the click counter and timestamp back to zero.
    pub fn reset(&mut self) {
        self.clicks = 0;
        self.last_click_ms = None;
    }

    /// Records a click at monotonic `now_ms`, advancing the streak when within `EASTER_EGG_MAX_CLICK_GAP_MS` or resetting to `1`.
    pub fn register_click(&mut self, now_ms: u64) -> EasterEggClickOutcome {
        let within_window = self.last_click_ms.is_some_and(|prev| {
            now_ms >= prev && now_ms.saturating_sub(prev) <= EASTER_EGG_MAX_CLICK_GAP_MS
        });
        self.clicks = if within_window {
            self.clicks.saturating_add(1)
        } else {
            1
        };
        self.last_click_ms = Some(now_ms);
        if self.clicks >= EASTER_EGG_REQUIRED_CLICKS {
            self.reset();
            EasterEggClickOutcome::Unlocked
        } else {
            EasterEggClickOutcome::Progress {
                clicks: self.clicks,
                required: EASTER_EGG_REQUIRED_CLICKS,
            }
        }
    }
}

/// Decoded local Buddy sprite pack loaded from `assets/packs/<id>/pack.json` ready for picker tabs, Settings cards, and workspace cycling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBuddyPack {
    /// Validated lowercase pack slug matching `assets/packs/<id>/`.
    id: String,
    /// Human-readable pack tab and Settings heading label.
    label: String,
    /// Optional short subtitle shown in Settings or pack tooltips.
    description: Option<String>,
    /// Whether this pack remains invisible until unlocked via the 8-fast-click Easter egg.
    hidden: bool,
    /// Ordered animated characters belonging to this local pack (always non-empty for loaded packs).
    characters: Vec<Arc<CustomBuddyCharacter>>,
}

impl LocalBuddyPack {
    /// Constructs a decoded local Buddy pack from validated metadata and animated characters.
    pub fn new(
        id: String,
        label: String,
        description: Option<String>,
        hidden: bool,
        characters: Vec<Arc<CustomBuddyCharacter>>,
    ) -> Self {
        Self {
            id,
            label,
            description,
            hidden,
            characters,
        }
    }

    /// Returns the validated lowercase pack slug.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the human-readable display label for this pack.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns the optional pack subtitle description.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Returns `true` when this pack requires the Easter egg unlock before appearing in the UI.
    pub const fn hidden(&self) -> bool {
        self.hidden
    }

    /// Returns the ordered animated characters belonging to this pack.
    pub fn characters(&self) -> &[Arc<CustomBuddyCharacter>] {
        &self.characters
    }

    /// Returns the deterministic character assigned to a non-overridden Session at `slot_index`.
    pub fn character_for_slot(&self, slot_index: usize) -> Option<&Arc<CustomBuddyCharacter>> {
        if self.characters.is_empty() {
            return None;
        }
        self.characters.get(slot_index % self.characters.len())
    }

    /// Looks up a character in this pack by its composite `id` (`"pack:<pack-id>:<char-id>"`).
    pub fn character_by_id(&self, id: &str) -> Option<&Arc<CustomBuddyCharacter>> {
        self.characters.iter().find(|ch| ch.id() == id)
    }
}

/// Optional sprite override stored per Session for MCP or Character Picker customization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuddySpriteOverride {
    /// Render a specific built-in icon from any registered Icon Pack instead of the active pack default.
    Icon(BuddyIconId),
    /// Render a validated single-frame custom RGBA pixel-art grid instead of any built-in pack icon.
    CustomGrid(CustomSpriteGrid),
    /// Render a persisted multi-state animated custom Buddy character from `assets/buddies/<id>/`.
    CustomCharacter(Arc<CustomBuddyCharacter>),
}

/// Per-Session sprite and note overrides set via MCP, picker, or restored from `sessions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BuddyCustomization {
    /// Optional built-in icon or custom pixel grid replacing the Session's active-pack default.
    sprite_override: Option<BuddySpriteOverride>,
    /// Optional short status note overriding any Ticket-derived Buddy note.
    note_override: Option<String>,
}

/// Deterministic render-ready projection for a single Buddy in the Sidebar row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuddyViewState {
    /// Owning Session identifier for this projected Buddy.
    pub session_id: SessionId,
    /// Effective OwO Standard species (matches `icon` for Pack 1, or the Session's assigned species for Pack 2).
    pub species: BuddySpecies,
    /// Effective built-in icon across all registered Icon Packs used when `custom_sprite` is `None`.
    pub icon: BuddyIconId,
    /// Validated custom RGBA pixel grid when an agent or custom character overrode the Buddy sprite.
    pub custom_sprite: Option<CustomSpriteGrid>,
    /// Saved custom Buddy asset slug when rendered from `assets/buddies/<id>/`, or `None`.
    pub custom_buddy_id: Option<String>,
    /// Live lifecycle status of the owning Session.
    pub status: SessionStatus,
    /// Animation pose derived from `status`.
    pub pose: BuddyPose,
    /// Deterministic zero-based animation frame index for the current `now_ms`.
    pub frame_index: usize,
    /// True when the owning Session is currently focused in the cockpit.
    pub is_active: bool,
    /// True when the owning Session has unacknowledged `NeedsAttention` status.
    pub unread_attention: bool,
    /// Compact Ticket, project basename, or Session title label shown beside the Buddy.
    pub pill_label: String,
    /// Compact optional status note rendered beneath or alongside the Buddy.
    pub note: Option<String>,
    /// Remote lid-safe badge label (for example `devbox`), or `None` for local Sessions.
    pub lid_safe_badge: Option<String>,
}

/// Pure-Rust Buddy animation and customization controller.
///
/// Consumes `CockpitController` snapshots plus a monotonic `now_ms` value seam (`PROG-039`),
/// tracks the active workspace `IconPackId`, and holds optional per-Session sprite/note overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuddyStateController {
    /// Workspace-wide active Icon Pack applied live to all Sessions without an explicit sprite override.
    active_pack: IconPackId,
    /// Optional workspace-wide saved custom Buddy character applied to all non-overridden Sessions.
    active_custom_buddy: Option<Arc<CustomBuddyCharacter>>,
    /// Optional workspace-wide unlocked local Buddy pack cycling across non-overridden Sessions by slot.
    active_local_pack: Option<Arc<LocalBuddyPack>>,
    /// Active sprite and note overrides keyed by `SessionId` and pruned when Sessions close.
    customizations: BTreeMap<SessionId, BuddyCustomization>,
}

impl BuddyStateController {
    /// Creates a Buddy controller with default `IconPackId::OwOStandard` and no overrides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently active workspace Icon Pack applied to non-overridden Sessions.
    pub const fn active_pack(&self) -> IconPackId {
        self.active_pack
    }

    /// Switches the workspace Icon Pack live, immediately re-skinning all non-overridden Sessions and clearing any workspace custom Buddy or local pack.
    pub fn set_active_pack(&mut self, pack: IconPackId) {
        self.active_pack = pack;
        self.active_custom_buddy = None;
        self.active_local_pack = None;
    }

    /// Returns the currently active workspace-wide custom Buddy character, if any.
    pub fn active_custom_buddy(&self) -> Option<&Arc<CustomBuddyCharacter>> {
        self.active_custom_buddy.as_ref()
    }

    /// Returns the asset slug of the workspace-wide custom Buddy character, if any.
    pub fn active_custom_buddy_id(&self) -> Option<&str> {
        self.active_custom_buddy
            .as_deref()
            .map(CustomBuddyCharacter::id)
    }

    /// Sets or clears a workspace-wide saved custom Buddy character applied to all non-overridden Sessions.
    pub fn set_active_custom_buddy(&mut self, character: Option<Arc<CustomBuddyCharacter>>) {
        if character.is_some() {
            self.active_local_pack = None;
        }
        self.active_custom_buddy = character;
    }

    /// Returns the currently active workspace-wide local Buddy sprite pack, if any.
    pub fn active_local_pack(&self) -> Option<&Arc<LocalBuddyPack>> {
        self.active_local_pack.as_ref()
    }

    /// Returns the slug ID of the active workspace-wide local Buddy sprite pack, if any.
    pub fn active_local_pack_id(&self) -> Option<&str> {
        self.active_local_pack.as_deref().map(LocalBuddyPack::id)
    }

    /// Sets or clears a workspace-wide local Buddy sprite pack cycling across all non-overridden Sessions.
    pub fn set_active_local_pack(&mut self, pack: Option<Arc<LocalBuddyPack>>) {
        if pack.is_some() {
            self.active_custom_buddy = None;
        }
        self.active_local_pack = pack;
    }

    /// Overrides a single Session's Buddy with a multi-state saved custom Buddy character.
    pub fn set_custom_character_override(
        &mut self,
        session_id: SessionId,
        character: Arc<CustomBuddyCharacter>,
    ) {
        let entry = self.customizations.entry(session_id).or_default();
        entry.sprite_override = Some(BuddySpriteOverride::CustomCharacter(character));
    }

    /// Returns the saved custom Buddy slug overriding `session_id`, if any.
    pub fn custom_character_override_id(&self, session_id: SessionId) -> Option<&str> {
        match self
            .customizations
            .get(&session_id)
            .and_then(|entry| entry.sprite_override.as_ref())
        {
            Some(BuddySpriteOverride::CustomCharacter(character)) => Some(character.id()),
            _ => None,
        }
    }

    /// Clears any workspace or per-Session references to a deleted custom Buddy slug `buddy_id`.
    pub fn clear_custom_buddy_by_id(&mut self, buddy_id: &str) -> bool {
        let mut changed = false;
        if self
            .active_custom_buddy
            .as_deref()
            .is_some_and(|ch| ch.id() == buddy_id)
        {
            self.active_custom_buddy = None;
            changed = true;
        }
        self.customizations.retain(|_, entry| {
            let matches_deleted = matches!(
                entry.sprite_override.as_ref(),
                Some(BuddySpriteOverride::CustomCharacter(ch)) if ch.id() == buddy_id
            );
            if matches_deleted {
                entry.sprite_override = None;
                changed = true;
            }
            entry.sprite_override.is_some() || entry.note_override.is_some()
        });
        changed
    }

    /// Replaces any live references to `character.id()` with the updated `character` definition.
    pub fn refresh_custom_buddy(&mut self, character: Arc<CustomBuddyCharacter>) {
        if self
            .active_custom_buddy
            .as_deref()
            .is_some_and(|ch| ch.id() == character.id())
        {
            self.active_custom_buddy = Some(character.clone());
        }
        for entry in self.customizations.values_mut() {
            if matches!(
                entry.sprite_override.as_ref(),
                Some(BuddySpriteOverride::CustomCharacter(ch)) if ch.id() == character.id()
            ) {
                entry.sprite_override =
                    Some(BuddySpriteOverride::CustomCharacter(character.clone()));
            }
        }
    }

    /// Overrides the built-in icon displayed for a Session's Buddy with any registered pack icon.
    pub fn set_icon_override(&mut self, session_id: SessionId, icon: BuddyIconId) {
        let entry = self.customizations.entry(session_id).or_default();
        entry.sprite_override = Some(BuddySpriteOverride::Icon(icon));
    }

    /// Overrides the built-in species displayed for a Session's Buddy (Pack 1 `OwOStandard` wrapper).
    pub fn set_species_override(&mut self, session_id: SessionId, species: BuddySpecies) {
        self.set_icon_override(session_id, BuddyIconId::OwOStandard(species));
    }

    /// Validates and attaches a custom RGBA pixel-art grid for a Session's Buddy.
    pub fn set_custom_sprite(
        &mut self,
        session_id: SessionId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Result<(), BuddyError> {
        let grid = CustomSpriteGrid::new(width, height, rgba)?;
        let entry = self.customizations.entry(session_id).or_default();
        entry.sprite_override = Some(BuddySpriteOverride::CustomGrid(grid));
        Ok(())
    }

    /// Clears any built-in icon or custom RGBA sprite override for a Session.
    pub fn clear_sprite_override(&mut self, session_id: SessionId) {
        if let Some(entry) = self.customizations.get_mut(&session_id) {
            entry.sprite_override = None;
            if entry.note_override.is_none() {
                self.customizations.remove(&session_id);
            }
        }
    }

    /// Clears every per-Session sprite override across all Sessions while preserving custom notes.
    pub fn clear_all_sprite_overrides(&mut self) {
        self.customizations.retain(|_, entry| {
            entry.sprite_override = None;
            entry.note_override.is_some()
        });
    }

    /// Sets or clears a compact custom note displayed alongside a Session's Buddy.
    pub fn set_note(
        &mut self,
        session_id: SessionId,
        note: Option<String>,
    ) -> Result<(), BuddyError> {
        match note {
            None => {
                if let Some(entry) = self.customizations.get_mut(&session_id) {
                    entry.note_override = None;
                    if entry.sprite_override.is_none() {
                        self.customizations.remove(&session_id);
                    }
                }
                Ok(())
            }
            Some(raw_note) => {
                let trimmed = raw_note.trim();
                if trimmed.is_empty() {
                    return Err(BuddyError::EmptyNote);
                }
                let char_count = trimmed.chars().count();
                if char_count > MAX_CUSTOM_NOTE_CHARS {
                    return Err(BuddyError::NoteTooLong {
                        max: MAX_CUSTOM_NOTE_CHARS,
                        actual: char_count,
                    });
                }
                let entry = self.customizations.entry(session_id).or_default();
                entry.note_override = Some(trimmed.to_string());
                Ok(())
            }
        }
    }

    /// Returns whether any sprite or note customization is currently stored for `session_id`.
    pub fn has_customization(&self, session_id: SessionId) -> bool {
        self.customizations.contains_key(&session_id)
    }

    /// Returns whether an explicit icon or custom RGBA sprite override is active for `session_id`.
    pub fn has_sprite_override(&self, session_id: SessionId) -> bool {
        self.customizations
            .get(&session_id)
            .is_some_and(|entry| entry.sprite_override.is_some())
    }

    /// Returns whether at least one Session currently has an explicit icon or custom RGBA sprite override.
    pub fn has_any_sprite_overrides(&self) -> bool {
        self.customizations
            .values()
            .any(|entry| entry.sprite_override.is_some())
    }

    /// Returns the explicit built-in icon override stored for `session_id`, if any.
    pub fn icon_override(&self, session_id: SessionId) -> Option<BuddyIconId> {
        match self
            .customizations
            .get(&session_id)
            .and_then(|entry| entry.sprite_override.as_ref())
        {
            Some(BuddySpriteOverride::Icon(icon)) => Some(*icon),
            _ => None,
        }
    }

    /// Returns the explicit `OwOStandard` species override stored for `session_id`, if any.
    pub fn species_override(&self, session_id: SessionId) -> Option<BuddySpecies> {
        self.icon_override(session_id)
            .and_then(BuddyIconId::as_owo_standard)
    }

    /// Returns the explicit custom Buddy note override stored for `session_id`, if any.
    pub fn note_override(&self, session_id: SessionId) -> Option<&str> {
        self.customizations
            .get(&session_id)
            .and_then(|entry| entry.note_override.as_deref())
    }

    /// Drops stored overrides for Sessions that have been closed.
    pub fn prune_closed_sessions(&mut self, active_sessions: &[Session]) {
        self.customizations
            .retain(|session_id, _| active_sessions.iter().any(|s| s.id == *session_id));
    }

    /// Projects all active Sessions into deterministic, render-ready Buddy states at `now_ms`.
    pub fn project_buddies(
        &self,
        controller: &CockpitController,
        now_ms: u64,
    ) -> Vec<BuddyViewState> {
        let active_id = controller.active_session_id();
        controller
            .sessions()
            .iter()
            .map(|session| self.project_single_buddy(controller, session, active_id, now_ms))
            .collect()
    }

    /// Computes a deterministic hash of every visible Buddy attribute and animation frame at `now_ms`.
    ///
    /// Shares projection logic with `project_buddies` (`RULE-027`) without cloning `CustomSpriteGrid`
    /// RGBA buffers or allocating per-Session strings, so 60 Hz polling stays zero-alloc.
    pub fn frame_signature(&self, controller: &CockpitController, now_ms: u64) -> u64 {
        let active_id = controller.active_session_id();
        let mut hash = fnv1a_u64(FNV1A_OFFSET_BASIS, controller.sessions().len() as u64);
        for session in controller.sessions() {
            let buddy = controller.buddy_for_session(session.id);
            let pose = pose_for_status(session.status);
            let (icon, _species, custom_grid, custom_buddy_id) =
                self.resolve_icon_and_custom_grid(session, buddy, pose, now_ms);
            let effective_frame = if custom_grid.is_some() {
                0
            } else {
                frame_index_for_icon_session(icon, session.id, pose, now_ms) as u64
            };
            let pill_source = resolve_pill_label_source(session);
            let note_source = self.resolve_note_source(buddy, session.id, pill_source);
            let lid_safe_host = controller
                .hosts()
                .iter()
                .find(|host| host.id == session.host_id)
                .and_then(lid_safe_badge_host_name);

            hash = fnv1a_u64(hash, session.id.raw());
            hash = fnv1a_u64(hash, pose.index() as u64);
            hash = fnv1a_u64(hash, effective_frame);
            hash = fnv1a_u64(hash, icon.dense_index() as u64);
            match custom_grid {
                None => {
                    hash = fnv1a_bytes(hash, &[0]);
                }
                Some(grid) => {
                    hash = fnv1a_bytes(hash, &[1]);
                    hash = fnv1a_u64(hash, grid.content_hash());
                }
            }
            if let Some(custom_id) = custom_buddy_id {
                hash = fnv1a_bytes(hash, custom_id.as_bytes());
            }
            hash = fnv1a_u64(hash, u64::from(active_id == Some(session.id)));
            hash = fnv1a_u64(hash, u64::from(session.unread_attention));
            hash = fnv1a_truncated_str(hash, pill_source, MAX_PILL_LABEL_CHARS);
            hash = fnv1a_opt_truncated_str(hash, note_source, MAX_BUDDY_NOTE_DISPLAY_CHARS);
            hash = fnv1a_lid_safe_badge(hash, lid_safe_host);
        }
        hash
    }

    /// Resolves effective built-in icon, backward-compatible species, optional custom sprite grid,
    /// and optional saved custom Buddy slug under priority:
    /// `Per-Session Override > Workspace Custom Buddy > active_pack.resolve_default_icon(...)`.
    ///
    /// Clamps raw `SessionId(0)` via `saturating_sub(1)` to slot `0` so synthetic zero IDs never underflow (`PROG-072`).
    fn resolve_icon_and_custom_grid<'a>(
        &'a self,
        session: &Session,
        buddy: Option<&crate::domain::Buddy>,
        pose: BuddyPose,
        now_ms: u64,
    ) -> (
        BuddyIconId,
        BuddySpecies,
        Option<&'a CustomSpriteGrid>,
        Option<&'a str>,
    ) {
        let assigned_species = buddy.map_or(StandardBuddy::Pincer, |b| b.species);
        let slot_index = usize::try_from(session.id.raw().saturating_sub(1)).unwrap_or(0);
        let context = SessionIconContext::from_session(session);
        let default_icon = self.active_pack.resolve_default_icon(slot_index, &context);
        let default_species = default_icon.as_owo_standard().unwrap_or(assigned_species);

        match self
            .customizations
            .get(&session.id)
            .and_then(|c| c.sprite_override.as_ref())
        {
            Some(BuddySpriteOverride::CustomGrid(grid)) => {
                (default_icon, default_species, Some(grid), None)
            }
            Some(BuddySpriteOverride::CustomCharacter(character)) => (
                default_icon,
                default_species,
                character.frame_for_session(session.id, pose, now_ms),
                Some(character.id()),
            ),
            Some(BuddySpriteOverride::Icon(override_icon)) => (
                *override_icon,
                override_icon.as_owo_standard().unwrap_or(assigned_species),
                None,
                None,
            ),
            None => {
                if let Some(character) = self.active_custom_buddy.as_deref() {
                    (
                        default_icon,
                        default_species,
                        character.frame_for_session(session.id, pose, now_ms),
                        Some(character.id()),
                    )
                } else if let Some(character) = self
                    .active_local_pack
                    .as_deref()
                    .and_then(|pack| pack.character_for_slot(slot_index))
                {
                    (
                        default_icon,
                        default_species,
                        character.frame_for_session(session.id, pose, now_ms),
                        Some(character.id()),
                    )
                } else {
                    (default_icon, default_species, None, None)
                }
            }
        }
    }

    /// Resolves the trimmed, redundant-ticket-stripped display note slice before truncation.
    fn resolve_note_source<'a>(
        &'a self,
        buddy: Option<&'a crate::domain::Buddy>,
        session_id: SessionId,
        pill_source: &str,
    ) -> Option<&'a str> {
        match self
            .customizations
            .get(&session_id)
            .and_then(|customization| customization.note_override.as_deref())
        {
            Some(override_note) => resolve_display_note_source(override_note, None),
            None => buddy
                .and_then(|buddy_state| buddy_state.note.as_deref())
                .and_then(|raw_note| resolve_display_note_source(raw_note, Some(pill_source))),
        }
    }

    /// Returns the earliest monotonic millisecond timestamp at which any built-in Buddy advances its animation frame.
    ///
    /// Returns `None` when there are no Sessions or every Session displays a static custom RGBA sprite.
    pub fn next_frame_deadline_ms(
        &self,
        controller: &CockpitController,
        now_ms: u64,
    ) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        for session in controller.sessions() {
            let pose = pose_for_status(session.status);
            let is_static_custom = match self
                .customizations
                .get(&session.id)
                .and_then(|c| c.sprite_override.as_ref())
            {
                Some(BuddySpriteOverride::CustomGrid(_)) => true,
                Some(BuddySpriteOverride::CustomCharacter(ch)) => {
                    ch.frames_for_pose(pose).len() <= 1
                }
                Some(BuddySpriteOverride::Icon(_)) => false,
                None => {
                    if let Some(ch) = self.active_custom_buddy.as_deref() {
                        ch.frames_for_pose(pose).len() <= 1
                    } else if let Some(pack) = self.active_local_pack.as_deref() {
                        let slot_index =
                            usize::try_from(session.id.raw().saturating_sub(1)).unwrap_or(0);
                        pack.character_for_slot(slot_index)
                            .is_some_and(|ch| ch.frames_for_pose(pose).len() <= 1)
                    } else {
                        false
                    }
                }
            };
            if is_static_custom {
                continue;
            }
            let duration_ms = pose.frame_duration_ms();
            let next_boundary = (now_ms / duration_ms)
                .saturating_add(1)
                .saturating_mul(duration_ms);
            earliest = Some(match earliest {
                Some(current) => current.min(next_boundary),
                None => next_boundary,
            });
        }
        earliest
    }

    /// Projects a single `Session` and any active overrides into its deterministic `BuddyViewState` at `now_ms`.
    fn project_single_buddy(
        &self,
        controller: &CockpitController,
        session: &Session,
        active_id: Option<SessionId>,
        now_ms: u64,
    ) -> BuddyViewState {
        let buddy = controller.buddy_for_session(session.id);
        let pose = pose_for_status(session.status);
        let (icon, species, custom_grid, custom_buddy_id) =
            self.resolve_icon_and_custom_grid(session, buddy, pose, now_ms);
        let custom_sprite = custom_grid.cloned();
        let custom_buddy_id = custom_buddy_id.map(str::to_string);

        let pill_source = resolve_pill_label_source(session);
        let pill_label = truncate_with_ellipsis(pill_source, MAX_PILL_LABEL_CHARS);
        let note = self
            .resolve_note_source(buddy, session.id, pill_source)
            .map(|src| truncate_with_ellipsis(src, MAX_BUDDY_NOTE_DISPLAY_CHARS));

        let frame_index = frame_index_for_icon_session(icon, session.id, pose, now_ms);
        let lid_safe_badge = controller
            .hosts()
            .iter()
            .find(|host| host.id == session.host_id)
            .and_then(lid_safe_badge_label);

        BuddyViewState {
            session_id: session.id,
            species,
            icon,
            custom_sprite,
            custom_buddy_id,
            status: session.status,
            pose,
            frame_index,
            is_active: active_id == Some(session.id),
            unread_attention: session.unread_attention,
            pill_label,
            note,
            lid_safe_badge,
        }
    }
}

/// Maps a live `SessionStatus` to its corresponding animated `BuddyPose`.
pub const fn pose_for_status(status: SessionStatus) -> BuddyPose {
    match status {
        SessionStatus::Running => BuddyPose::Typing,
        SessionStatus::NeedsAttention => BuddyPose::Waving,
        SessionStatus::Stopped => BuddyPose::Snoozing,
        SessionStatus::Error => BuddyPose::Alarmed,
    }
}

/// Returns the deterministic animation frame index (`0..icon.frame_count()`) at `now_ms`.
pub const fn frame_index_for_icon_at(icon: BuddyIconId, pose: BuddyPose, now_ms: u64) -> usize {
    let duration_ms = pose.frame_duration_ms();
    let step = now_ms / duration_ms;
    (step % icon.frame_count() as u64) as usize
}

/// Returns the deterministic animation frame index (`0..species.frame_count()`) at `now_ms`.
pub const fn frame_index_at(species: BuddySpecies, pose: BuddyPose, now_ms: u64) -> usize {
    frame_index_for_icon_at(BuddyIconId::OwOStandard(species), pose, now_ms)
}

/// Returns the deterministic animation frame index for a specific Session and `BuddyIconId` with whole-frame stagger.
///
/// Staggering by whole frames instead of milliseconds keeps parallel Buddies on distinct frames
/// while advancing all sessions in the same pose on shared tick boundaries (avoiding ~60 FPS repaints).
pub const fn frame_index_for_icon_session(
    icon: BuddyIconId,
    session_id: SessionId,
    pose: BuddyPose,
    now_ms: u64,
) -> usize {
    let frame_count = icon.frame_count() as u64;
    // Session 1 has zero offset; clamp raw id 0 to slot 0 so stagger never underflows.
    let stagger_slot = session_id.raw().saturating_sub(1) % frame_count;
    let step = now_ms / pose.frame_duration_ms();
    // Wrapping add preserves total monotonicity even near u64::MAX without panicking.
    (step.wrapping_add(stagger_slot) % frame_count) as usize
}

/// Returns the deterministic animation frame index for a specific Session with whole-frame stagger.
pub const fn frame_index_for_session(
    species: BuddySpecies,
    session_id: SessionId,
    pose: BuddyPose,
    now_ms: u64,
) -> usize {
    frame_index_for_icon_session(BuddyIconId::OwOStandard(species), session_id, pose, now_ms)
}

/// Parses a case-insensitive `OwOStandard` companion slug or friendly display name.
pub fn parse_species_name(raw_name: &str) -> Result<BuddySpecies, BuddyError> {
    StandardBuddy::parse(raw_name)
        .map_err(|_| BuddyError::UnknownSpeciesName(raw_name.trim().to_string()))
}

/// Derives the compact Ticket or project pill label displayed underneath a Buddy.
///
/// Priority order:
/// 1. Linked Ticket identifier (`owner/repo#13` -> `#13`, or raw ID if no `#` suffix).
/// 2. Final directory component of `Session::working_directory` (project folder basename).
/// 3. Fallback to `Session::title`.
pub fn compact_pill_label(session: &Session) -> String {
    truncate_with_ellipsis(resolve_pill_label_source(session), MAX_PILL_LABEL_CHARS)
}

/// Resolves the un-truncated borrowed label slice underlying `compact_pill_label` without allocating.
fn resolve_pill_label_source(session: &Session) -> &str {
    if let Some(ticket_id) = session.linked_ticket_id.as_ref() {
        let compact_ticket = compact_ticket_tag(ticket_id.as_str());
        if !compact_ticket.is_empty() {
            return compact_ticket;
        }
    }

    if let Some(working_dir) = session.working_directory.as_deref()
        && let Some(project_name) = extract_project_basename(working_dir)
    {
        return project_name;
    }

    session.title.trim()
}

/// Extracts the `#number` suffix from a canonical Ticket identifier (`owner/repo#13` -> `#13`), falling back to the trimmed raw slice.
fn compact_ticket_tag(raw_ticket_id: &str) -> &str {
    let trimmed = raw_ticket_id.trim();
    if let Some(hash_index) = trimmed.rfind('#') {
        let suffix = &trimmed[hash_index..];
        if suffix.len() > 1 {
            return suffix;
        }
    }
    trimmed
}

/// Returns the final non-empty path component of `path` across Unix (`/`) and Windows (`\`) separators.
fn extract_project_basename(path: &str) -> Option<&str> {
    path.trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|segment| !segment.is_empty())
}

/// Trims `raw_note` and strips a redundant leading `#ticket` prefix matching the rendered pill label without allocating.
fn resolve_display_note_source<'a>(
    raw_note: &'a str,
    redundant_pill_source: Option<&str>,
) -> Option<&'a str> {
    let mut trimmed = raw_note.trim();
    if let Some(pill_source) = redundant_pill_source
        && pill_source.starts_with('#')
    {
        let (prefix_slice, truncated) = truncate_parts(pill_source, MAX_PILL_LABEL_CHARS);
        let stripped = if truncated {
            trimmed
                .strip_prefix(prefix_slice)
                .and_then(|rest| rest.strip_prefix(ELLIPSIS_CHAR))
        } else {
            trimmed.strip_prefix(prefix_slice)
        };
        if let Some(rest) = stripped {
            trimmed = rest.trim_start_matches([' ', ':', '-', '\u{2014}', '\u{2013}']);
        }
    }
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed)
}

/// Computes the kept UTF-8 prefix slice and whether a trailing `…` ellipsis is required for `max_chars`.
///
/// Clamps `keep_chars` to `0` when `max_chars == 0` so non-empty labels degrade cleanly to an ellipsis without underflow.
fn truncate_parts(label: &str, max_chars: usize) -> (&str, bool) {
    let keep_chars = max_chars.saturating_sub(1);
    let mut keep_end_byte = label.len();
    let mut count = 0usize;
    for (byte_idx, _) in label.char_indices() {
        if count == keep_chars {
            keep_end_byte = byte_idx;
        }
        count += 1;
        if count > max_chars {
            return (&label[..keep_end_byte], true);
        }
    }
    (label, false)
}

/// Truncates `label` to at most `max_chars` Unicode scalar values, appending `…` when characters were dropped.
fn truncate_with_ellipsis(label: &str, max_chars: usize) -> String {
    let (prefix, needs_ellipsis) = truncate_parts(label, max_chars);
    if !needs_ellipsis {
        return prefix.to_string();
    }
    let mut truncated = String::with_capacity(prefix.len() + ELLIPSIS_UTF8.len());
    truncated.push_str(prefix);
    truncated.push(ELLIPSIS_CHAR);
    truncated
}

/// Folds a 64-bit little-endian integer into a running FNV-1a frame signature hash.
fn fnv1a_u64(hash: u64, value: u64) -> u64 {
    fnv1a_bytes(hash, &value.to_le_bytes())
}

/// Folds a truncated UTF-8 label into FNV-1a identically to `fnv1a_str(&truncate_with_ellipsis(...))` with zero allocations.
fn fnv1a_truncated_str(hash: u64, label: &str, max_chars: usize) -> u64 {
    let (prefix, needs_ellipsis) = truncate_parts(label, max_chars);
    let total_len = prefix.len()
        + if needs_ellipsis {
            ELLIPSIS_UTF8.len()
        } else {
            0
        };
    let hash = fnv1a_u64(hash, total_len as u64);
    let hash = fnv1a_bytes(hash, prefix.as_bytes());
    if needs_ellipsis {
        fnv1a_bytes(hash, ELLIPSIS_UTF8.as_bytes())
    } else {
        hash
    }
}

/// Folds an optional truncated UTF-8 string with a presence tag byte (`0` or `1`) into FNV-1a with zero allocations.
fn fnv1a_opt_truncated_str(hash: u64, text: Option<&str>, max_chars: usize) -> u64 {
    match text {
        None => fnv1a_bytes(hash, &[0]),
        Some(value) => {
            let hash = fnv1a_bytes(hash, &[1]);
            fnv1a_truncated_str(hash, value, max_chars)
        }
    }
}

/// Folds an optional `Lid-safe (<host>)` badge into FNV-1a identically to `lid_safe_badge_label` with zero allocations.
fn fnv1a_lid_safe_badge(hash: u64, host_name: Option<&str>) -> u64 {
    match host_name {
        None => fnv1a_bytes(hash, &[0]),
        Some(name) => {
            let total_len = LID_SAFE_BADGE_PREFIX.len() + name.len() + LID_SAFE_BADGE_SUFFIX.len();
            let hash = fnv1a_bytes(hash, &[1]);
            let hash = fnv1a_u64(hash, total_len as u64);
            let hash = fnv1a_bytes(hash, LID_SAFE_BADGE_PREFIX.as_bytes());
            let hash = fnv1a_bytes(hash, name.as_bytes());
            fnv1a_bytes(hash, LID_SAFE_BADGE_SUFFIX.as_bytes())
        }
    }
}

/// Folds raw bytes into a 64-bit FNV-1a hash state using wrapping multiplication.
fn fnv1a_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}
