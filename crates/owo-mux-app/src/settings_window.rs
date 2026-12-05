use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, FontWeight, ImageSource, KeyDownEvent, MouseButton,
    ObjectFit, Render, RenderImage, SharedString, Subscription, Task, TitlebarOptions, WeakEntity,
    Window, WindowBounds, WindowHandle, WindowOptions, div, img, prelude::*, px, rgb, rgba, size,
};
use owo_mux_core::{
    AddonLifecycleAction, AmbientPreset, AppSettings, BuddyIconId, BuddyPose, BuddyStateController,
    CockpitRuntime, CoreError, CustomAmbientSpec, DEFAULT_TMUX_SESSION_NAME,
    DEFAULT_TOAST_AUTO_DISMISS_SECS, DefaultSidebarMode, HostConfigError, HostConnectionStatus,
    HostId, IconPackId, KeyModifiers, LocalBuddyPack, MAX_TOAST_AUTO_DISMISS_SECS,
    MIN_TOAST_AUTO_DISMISS_SECS, NotificationSettings, OwOAddonId, PanelSlot, RemoteHostConfig,
    SessionBackend, SettingsTab, SpeakTabMode, StatusBarSettings, StatusBarSettingsUpdate,
    TYPING_FRAME_DURATION_MS, TerminalBackend, TerminalSettings, ThemeColors, ThemePreset,
    ToastKind, format_hex_rgb_color, frame_index_for_icon_at, parse_hex_rgb_color,
    resolve_toast_accent_color,
};

use crate::buddy_sprites::BuddySpriteAtlas;
use crate::cockpit_shell::{CockpitShell, to_key_modifiers};
use crate::macos_window;
use crate::panels::{
    build_ambient_frame_image, resolve_icon_sprite_source, simple_tooltip_builder,
};
use crate::settings_terminal_tab::TerminalTabState;

/// Default width in logical pixels of the native macOS Settings window (580 px gives all 5 tabs, live terminal preview, and controls comfortable breathing room).
pub const SETTINGS_WINDOW_WIDTH_PX: f32 = 580.0;
/// Default height in logical pixels of the native macOS Settings window (600 px fits the pinned Terminal preview plus scrollable cards comfortably).
pub const SETTINGS_WINDOW_HEIGHT_PX: f32 = 600.0;
/// Maximum number of animated character sprites shown per Icon Pack preview strip (8 sprites plus a `+N` overflow badge fit on a single card row).
pub const SETTINGS_PREVIEW_MAX_ICONS: usize = 8;
/// Logical width and height in pixels of each animated Buddy preview sprite (28 px keeps 8 sprites plus an overflow badge on one row with comfortable gaps).
pub const SETTINGS_PREVIEW_SPRITE_PX: f32 = 28.0;
/// Logical width in pixels of each wrapping Theme preset swatch card inside the 580 px Settings window (128 px fits 4 cards per row cleanly with 8 px gaps inside the 548 px inner body).
const SETTINGS_THEME_CARD_WIDTH_PX: f32 = 128.0;
/// Logical height in pixels of each Theme preset miniature preview swatch (28 px gives clear 16:9-like window proportions inside 116 px cards).
const SETTINGS_THEME_SWATCH_HEIGHT_PX: f32 = 28.0;
/// Logical width in pixels of the miniature sidebar bar inside each Theme preset preview swatch (14 px matches ~18% sidebar-to-window ratio).
const SETTINGS_THEME_SWATCH_SIDEBAR_PX: f32 = 14.0;
/// Diameter in logical pixels of the miniature status dots inside each Theme preset preview swatch (6 px keeps 3 dots legible inside a 28 px tall swatch).
const SETTINGS_THEME_SWATCH_DOT_PX: f32 = 6.0;
/// Size in logical pixels of each rounded-square Needs-Attention color swatch button in Settings (18 px is easy to click while keeping all swatches on one compact row).
const SETTINGS_ATTENTION_SWATCH_PX: f32 = 18.0;

/// Curated Needs-Attention border highlight swatch offered inside the Settings window (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionColorSwatch {
    /// Stable lowercase slug used for GPUI element IDs.
    pub slug: &'static str,
    /// Human-readable swatch name rendered in hover tooltips.
    pub label: &'static str,
    /// Explicit `0xRRGGBB` override, or `None` to inherit the active palette's default `status_attention`.
    pub color: Option<u32>,
}

/// Ordered Needs-Attention color swatch choices rendered in the Settings window's `THEME` section.
pub const ATTENTION_COLOR_SWATCHES: [AttentionColorSwatch; 8] = [
    AttentionColorSwatch {
        slug: "palette-default",
        label: "Palette Default",
        color: None,
    },
    AttentionColorSwatch {
        slug: "amber",
        label: "Amber",
        color: Some(0xFBBF24),
    },
    AttentionColorSwatch {
        slug: "cyan",
        label: "Cyan",
        color: Some(0x22D3EE),
    },
    AttentionColorSwatch {
        slug: "violet",
        label: "Violet",
        color: Some(0xA78BFA),
    },
    AttentionColorSwatch {
        slug: "emerald",
        label: "Emerald",
        color: Some(0x34D399),
    },
    AttentionColorSwatch {
        slug: "coral",
        label: "Coral",
        color: Some(0xFF7A59),
    },
    AttentionColorSwatch {
        slug: "crisp-white",
        label: "Crisp White",
        color: Some(0xF5F5F5),
    },
    AttentionColorSwatch {
        slug: "crisp-ink",
        label: "Crisp Ink",
        color: Some(0x18181B),
    },
];
/// Width in logical pixels of the rounded toggle switch track (38 px matches standard macOS compact switch width).
const SETTINGS_TOGGLE_TRACK_WIDTH_PX: f32 = 38.0;
/// Height in logical pixels of the rounded toggle switch track (20 px aligns vertically with single-line `text_sm` row titles).
const SETTINGS_TOGGLE_TRACK_HEIGHT_PX: f32 = 20.0;
/// Diameter in logical pixels of the circular knob inside the toggle switch (14 px leaves a 3 px inset inside the 20 px track).
const SETTINGS_TOGGLE_KNOB_PX: f32 = 14.0;
/// Width in logical pixels of numeric stepper readout boxes inside Settings (`46 px` holds `28 px` or `146%` cleanly without layout jitter).
pub(crate) const SETTINGS_FONT_SIZE_READOUT_WIDTH_PX: f32 = 46.0;
/// Width and height in logical pixels of the compact `-` / `+` stepper buttons.
pub(crate) const SETTINGS_STEPPER_BUTTON_SIZE_PX: f32 = 22.0;
/// Animation tick interval for live Settings character strip previews (matches 8 FPS `TYPING_FRAME_DURATION_MS`).
const SETTINGS_ANIMATION_INTERVAL: Duration = Duration::from_millis(TYPING_FRAME_DURATION_MS);
/// Maximum character count accepted per inline Add Remote Host text input field so form fields stay bounded.
const MAX_HOST_FORM_FIELD_CHARS: usize = 256;
/// Maximum character count accepted in an inline `#RRGGBB` toast color hex input (`#` + 6 hex digits = 7 chars).
const MAX_TOAST_HEX_INPUT_CHARS: usize = 7;
/// Size in logical pixels of each rounded-square toast accent color swatch in Settings.
const SETTINGS_TOAST_SWATCH_PX: f32 = 16.0;
/// Logical width in pixels of inline `#RRGGBB` hex input boxes across Settings.
pub(crate) const SETTINGS_TOAST_HEX_INPUT_WIDTH_PX: f32 = 84.0;
/// Logical height in pixels of the inline visual Ambient preview banner inside Settings' `AMBIENT BAR` card.
pub const SETTINGS_AMBIENT_PREVIEW_HEIGHT_PX: f32 = 42.0;
/// Representative animation phase in milliseconds rendered in Settings' static Ambient preview banner so motion features are clearly visible.
const SETTINGS_AMBIENT_PREVIEW_PHASE_MS: u64 = 4_200;
/// Semi-opaque dark frosted badge fill behind the Settings Ambient preview caption (`#090C12` at 80% opacity) ensuring contrast across light and dark scenes.
const SETTINGS_AMBIENT_PREVIEW_BADGE_BG_RGBA: u32 = 0x090C_12CC;
/// Crisp near-white caption text color rendered inside the Settings Ambient preview badge.
const SETTINGS_AMBIENT_PREVIEW_BADGE_TEXT_RGB: u32 = 0xF8FAFC;
/// 64-bit FNV-1a offset basis used to hash canonical custom ambient JSON specs deterministically (`PROG-051`).
const FNV1A_OFFSET_BASIS_64: u64 = 0xcbf2_9ce4_8422_2325;
/// 64-bit FNV-1a prime multiplier used to hash canonical custom ambient JSON specs deterministically (`PROG-051`).
const FNV1A_PRIME_64: u64 = 0x0000_0100_0000_01b3;

/// Pure-Rust inline `#RRGGBB` hex color input state for one toast category inside `SettingsWindow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastColorHexEditor {
    /// Toast category currently being edited.
    pub target: ToastKind,
    /// Current draft hex text (for example `"#38BDF8"`).
    pub buffer: String,
    /// Validation error shown beneath the input if submission failed.
    pub error: Option<String>,
}

impl ToastColorHexEditor {
    /// Starts editing `target` seeded with its current `#RRGGBB` override or empty string for theme default.
    pub fn new(target: ToastKind, initial_color: Option<u32>) -> Self {
        Self {
            target,
            buffer: initial_color.map(format_hex_rgb_color).unwrap_or_default(),
            error: None,
        }
    }

    /// Appends hex-safe ASCII characters (`#` and `0-9`, `A-F`, `a-f`) up to `MAX_TOAST_HEX_INPUT_CHARS`.
    pub fn insert_text(&mut self, raw: &str) -> bool {
        let existing = self.buffer.chars().count();
        if existing >= MAX_TOAST_HEX_INPUT_CHARS {
            return false;
        }
        let budget = MAX_TOAST_HEX_INPUT_CHARS - existing;
        let before_len = self.buffer.len();
        for ch in raw
            .chars()
            .filter(|ch| *ch == '#' || ch.is_ascii_hexdigit())
            .take(budget)
        {
            self.buffer.push(ch.to_ascii_uppercase());
        }
        if self.buffer.len() > before_len {
            self.error = None;
            true
        } else {
            false
        }
    }

    /// Removes the last character from the hex input buffer.
    pub fn backspace(&mut self) {
        self.buffer.pop();
        self.error = None;
    }

    /// Clears the hex input buffer completely.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.error = None;
    }

    /// Validates the draft buffer: empty clears to theme default (`Ok(None)`), valid `#RRGGBB` returns `Ok(Some(rgb))`.
    pub fn parse_override(&self) -> Result<Option<u32>, String> {
        let trimmed = self.buffer.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        parse_hex_rgb_color(trimmed)
            .map(Some)
            .ok_or_else(|| format!("Invalid hex `{trimmed}` (expected #RRGGBB)"))
    }
}

/// Live Host summary row projected from `CockpitShell` into `SettingsWindow`'s `HOSTS` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsHostRow {
    /// Stable Host identifier (for example `"local"` or `"devbox"`).
    pub id: HostId,
    /// Human-readable Host display label shown in the Sidebar and Settings.
    pub label: String,
    /// `true` for the local Host running this instance (cannot be removed).
    pub is_local: bool,
    /// OpenSSH host alias for remote Hosts (`None` for the local Host).
    pub ssh_alias: Option<String>,
    /// Configured `tmux` anchor session name for remote Hosts, if any.
    pub tmux_session: Option<String>,
    /// Optional configured default working directory for remote Hosts.
    pub default_working_directory: Option<String>,
    /// Live connection status projected from `MultiHostSessionBackend`.
    pub connection_status: HostConnectionStatus,
}

/// Ordered text input fields inside the Settings window's inline Add Remote Host form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddRemoteHostField {
    /// Required Host identifier (`[hosts.<id>]`, e.g. `devbox`).
    HostId,
    /// Optional human-readable display label (defaults to Host ID when blank).
    Label,
    /// Required OpenSSH host alias from `~/.ssh/config` (e.g. `devbox`).
    SshAlias,
    /// Optional remote `tmux` session name (defaults to `owo-mux`).
    TmuxSession,
    /// Optional default working directory path on the remote Host.
    DefaultWorkingDirectory,
}

impl AddRemoteHostField {
    /// Canonical ordered list of all fields in the Add Remote Host form.
    pub const ALL: [Self; 5] = [
        Self::HostId,
        Self::Label,
        Self::SshAlias,
        Self::TmuxSession,
        Self::DefaultWorkingDirectory,
    ];

    /// Short display label rendered above the input box.
    pub const fn label(self) -> &'static str {
        match self {
            Self::HostId => "Host ID *",
            Self::Label => "Label",
            Self::SshAlias => "SSH Alias *",
            Self::TmuxSession => "tmux Session",
            Self::DefaultWorkingDirectory => "Default Working Directory",
        }
    }

    /// Placeholder text rendered when the field is empty.
    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::HostId => "devbox",
            Self::Label => "Dev Box (optional)",
            Self::SshAlias => "devbox",
            Self::TmuxSession => DEFAULT_TMUX_SESSION_NAME,
            Self::DefaultWorkingDirectory => "~/projects (optional)",
        }
    }

    /// Stable lowercase slug used for GPUI element IDs.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::HostId => "host-id",
            Self::Label => "label",
            Self::SshAlias => "ssh-alias",
            Self::TmuxSession => "tmux-session",
            Self::DefaultWorkingDirectory => "default-cwd",
        }
    }

    /// Advances focus to the next field in form order, wrapping around at the end.
    pub const fn next(self) -> Self {
        match self {
            Self::HostId => Self::Label,
            Self::Label => Self::SshAlias,
            Self::SshAlias => Self::TmuxSession,
            Self::TmuxSession => Self::DefaultWorkingDirectory,
            Self::DefaultWorkingDirectory => Self::HostId,
        }
    }

    /// Moves focus to the previous field in form order, wrapping around at the start.
    pub const fn previous(self) -> Self {
        match self {
            Self::HostId => Self::DefaultWorkingDirectory,
            Self::Label => Self::HostId,
            Self::SshAlias => Self::Label,
            Self::TmuxSession => Self::SshAlias,
            Self::DefaultWorkingDirectory => Self::TmuxSession,
        }
    }
}

/// Pure-Rust editable state for the Settings window's inline Add Remote Host form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRemoteHostFormState {
    /// Currently focused input field receiving typed characters and backspace.
    active_field: AddRemoteHostField,
    /// Draft Host ID value (`[hosts.<id>]`).
    host_id: String,
    /// Optional draft display label value.
    label: String,
    /// Draft OpenSSH host alias value.
    ssh_alias: String,
    /// Optional draft `tmux` session override value.
    tmux_session: String,
    /// Optional draft default remote working directory value.
    default_working_directory: String,
}

impl Default for AddRemoteHostFormState {
    fn default() -> Self {
        Self::new()
    }
}

impl AddRemoteHostFormState {
    /// Creates an empty Add Remote Host form focused on `AddRemoteHostField::HostId`.
    pub fn new() -> Self {
        Self {
            active_field: AddRemoteHostField::HostId,
            host_id: String::new(),
            label: String::new(),
            ssh_alias: String::new(),
            tmux_session: String::new(),
            default_working_directory: String::new(),
        }
    }

    /// Returns the currently focused form field.
    pub const fn active_field(&self) -> AddRemoteHostField {
        self.active_field
    }

    /// Focuses `field` for subsequent text input.
    pub fn set_active_field(&mut self, field: AddRemoteHostField) {
        self.active_field = field;
    }

    /// Moves keyboard focus to the next field in tab order.
    pub fn focus_next_field(&mut self) {
        self.active_field = self.active_field.next();
    }

    /// Moves keyboard focus to the previous field in reverse tab order.
    pub fn focus_previous_field(&mut self) {
        self.active_field = self.active_field.previous();
    }

    /// Returns the current text stored in `field`.
    pub fn field_value(&self, field: AddRemoteHostField) -> &str {
        match field {
            AddRemoteHostField::HostId => &self.host_id,
            AddRemoteHostField::Label => &self.label,
            AddRemoteHostField::SshAlias => &self.ssh_alias,
            AddRemoteHostField::TmuxSession => &self.tmux_session,
            AddRemoteHostField::DefaultWorkingDirectory => &self.default_working_directory,
        }
    }

    /// Returns a mutable reference to the currently focused field buffer.
    fn active_buffer_mut(&mut self) -> &mut String {
        match self.active_field {
            AddRemoteHostField::HostId => &mut self.host_id,
            AddRemoteHostField::Label => &mut self.label,
            AddRemoteHostField::SshAlias => &mut self.ssh_alias,
            AddRemoteHostField::TmuxSession => &mut self.tmux_session,
            AddRemoteHostField::DefaultWorkingDirectory => &mut self.default_working_directory,
        }
    }

    /// Appends single-line non-control characters from `raw` into the active field, bounded to `MAX_HOST_FORM_FIELD_CHARS`.
    ///
    /// Returns `true` when at least one character was inserted.
    pub fn insert_text(&mut self, raw: &str) -> bool {
        let buffer = self.active_buffer_mut();
        let existing_chars = buffer.chars().count();
        if existing_chars >= MAX_HOST_FORM_FIELD_CHARS {
            return false;
        }
        let budget = MAX_HOST_FORM_FIELD_CHARS - existing_chars;
        let before_len = buffer.len();
        for ch in raw.chars().filter(|ch| !ch.is_control()).take(budget) {
            buffer.push(ch);
        }
        buffer.len() > before_len
    }

    /// Removes the last Unicode scalar from the active field, if non-empty.
    pub fn backspace(&mut self) {
        self.active_buffer_mut().pop();
    }

    /// Clears the entire active field buffer.
    pub fn clear_active_field(&mut self) {
        self.active_buffer_mut().clear();
    }

    /// Validates all form inputs and constructs a `RemoteHostConfig` ready for persistence and live registration (`PROG-064`, `PROG-075`).
    pub fn build_remote_host_config(&self) -> Result<RemoteHostConfig, HostConfigError> {
        let host_id = self.host_id.trim();
        let ssh_alias = self.ssh_alias.trim();
        let label_trimmed = self.label.trim();
        let effective_label = if label_trimmed.is_empty() {
            host_id
        } else {
            label_trimmed
        };
        let mut config = RemoteHostConfig::new(HostId::new(host_id), effective_label, ssh_alias)?;
        let tmux_trimmed = self.tmux_session.trim();
        if !tmux_trimmed.is_empty() {
            config.tmux_session = tmux_trimmed.to_string();
        }
        let cwd_trimmed = self.default_working_directory.trim();
        if !cwd_trimmed.is_empty() {
            config.default_working_directory = Some(cwd_trimmed.to_string());
        }
        config.validate()?;
        Ok(config)
    }
}

/// Outcome of handling a keystroke while the native macOS Settings window has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsWindowKeyAction {
    /// Close the Settings window without quitting OwO Mux (`Esc` or `Cmd+W`).
    Close,
    /// Leave the keystroke unhandled so global shortcuts or normal focus continue.
    Ignore,
}

/// Returns `true` for the standard macOS `Cmd+W` close-window shortcut (`RULE-027`).
fn is_cmd_w_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key.eq_ignore_ascii_case("w")
}

/// Resolves whether a keystroke in the focused Settings window should close it (`Esc` or `Cmd+W`).
pub fn resolve_settings_window_key(key: &str, modifiers: KeyModifiers) -> SettingsWindowKeyAction {
    let is_plain_escape = !modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key == "escape";
    if is_plain_escape || is_cmd_w_shortcut(key, modifiers) {
        SettingsWindowKeyAction::Close
    } else {
        SettingsWindowKeyAction::Ignore
    }
}

/// Resolves macOS `Cmd+1`..`Cmd+5` tab-switching shortcuts inside the focused Settings window.
pub fn resolve_settings_tab_shortcut(key: &str, modifiers: KeyModifiers) -> Option<SettingsTab> {
    if !modifiers.platform || modifiers.control || modifiers.alt || modifiers.shift {
        return None;
    }
    match key {
        "1" => Some(SettingsTab::Appearance),
        "2" => Some(SettingsTab::Terminal),
        "3" => Some(SettingsTab::Workspace),
        "4" => Some(SettingsTab::Alerts),
        "5" => Some(SettingsTab::Hosts),
        _ => None,
    }
}

/// Returns the stable GPUI element identifier for a top-level segmented tab button in `SettingsWindow`.
pub const fn settings_tab_button_id(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::Appearance => "settings-tab-appearance",
        SettingsTab::Terminal => "settings-tab-terminal",
        SettingsTab::Workspace => "settings-tab-workspace",
        SettingsTab::Alerts => "settings-tab-alerts",
        SettingsTab::Hosts => "settings-tab-hosts",
    }
}

/// Dynamic slice of preview icons and overflow count projected from any registered `IconPackId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackPreviewStrip {
    /// Up to `SETTINGS_PREVIEW_MAX_ICONS` representative icons animated in the pack card.
    pub icons: &'static [BuddyIconId],
    /// Count of additional icons in the pack beyond `SETTINGS_PREVIEW_MAX_ICONS`.
    pub overflow_count: usize,
}

/// Projects the animated preview strip for any `IconPackId` without allocating (`RULE-027`).
pub fn pack_preview_strip(pack: IconPackId) -> PackPreviewStrip {
    let all = pack.icons();
    let visible_len = all.len().min(SETTINGS_PREVIEW_MAX_ICONS);
    PackPreviewStrip {
        icons: &all[..visible_len],
        overflow_count: all.len() - visible_len,
    }
}

/// Returns the stable GPUI element identifier for an Ambient preset button inside `SettingsWindow`.
pub const fn settings_ambient_preset_button_id(preset: AmbientPreset) -> &'static str {
    match preset {
        AmbientPreset::AuroraDrift => "settings-ambient-preset-aurora-drift",
        AmbientPreset::LiquidPlasma => "settings-ambient-preset-liquid-plasma",
        AmbientPreset::BreathingMoire => "settings-ambient-preset-breathing-moire",
        AmbientPreset::LavaFlow => "settings-ambient-preset-lava-flow",
        AmbientPreset::Aquarium => "settings-ambient-preset-aquarium",
        AmbientPreset::Space => "settings-ambient-preset-space",
        AmbientPreset::AssemblyLine => "settings-ambient-preset-assembly-line",
        AmbientPreset::CorridorCrawl => "settings-ambient-preset-corridor-crawl",
        AmbientPreset::TorchlitDungeon => "settings-ambient-preset-torchlit-dungeon",
    }
}

/// Non-persisted hover-preview target tracked inside `SettingsWindow`'s `AMBIENT BAR` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAmbientPreviewSelection {
    /// Hovering a built-in ambient preset pill.
    Builtin(AmbientPreset),
    /// Hovering a saved custom ambient pill identified by slug.
    Custom(String),
}

/// Resolved display state for the Settings `AMBIENT BAR` inline preview banner (`RULE-024`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsAmbientPreviewDisplay<'a> {
    /// Built-in preset rendered when `effective_custom_id` is `None`.
    pub effective_preset: AmbientPreset,
    /// Active or hovered custom ambient slug overriding `effective_preset`, if any.
    pub effective_custom_id: Option<&'a str>,
    /// Human-readable style label rendered inside the preview banner caption.
    pub label: &'a str,
    /// `true` when the displayed style comes from a live hover preview rather than the committed selection.
    pub is_previewing: bool,
}

/// Clears `slot` only when it still matches `target`, preventing stale hover-leave events from cancelling a newly hovered pill.
pub fn clear_hovered_ambient_preview_if_matches(
    slot: &mut Option<SettingsAmbientPreviewSelection>,
    target: &SettingsAmbientPreviewSelection,
) -> bool {
    if slot.as_ref() == Some(target) {
        *slot = None;
        true
    } else {
        false
    }
}

/// Purely resolves the effective ambient style, display label, and preview badge flag for Settings' inline preview banner (`RULE-024`).
///
/// Falls back to the committed selection if a hovered custom ambient slug has been deleted.
pub fn resolve_settings_ambient_preview_display<'a>(
    committed_preset: AmbientPreset,
    committed_custom_id: Option<&'a str>,
    hovered: Option<&'a SettingsAmbientPreviewSelection>,
    custom_ambients: &'a [(String, String)],
) -> SettingsAmbientPreviewDisplay<'a> {
    let find_custom_label = |id: &str| -> Option<&'a str> {
        custom_ambients
            .iter()
            .find(|(saved_id, _)| saved_id == id)
            .map(|(_, label)| label.as_str())
    };
    let committed_display = || match committed_custom_id {
        Some(id) => SettingsAmbientPreviewDisplay {
            effective_preset: committed_preset,
            effective_custom_id: Some(id),
            label: find_custom_label(id).unwrap_or(id),
            is_previewing: false,
        },
        None => SettingsAmbientPreviewDisplay {
            effective_preset: committed_preset,
            effective_custom_id: None,
            label: committed_preset.label(),
            is_previewing: false,
        },
    };

    match hovered {
        Some(SettingsAmbientPreviewSelection::Builtin(preset)) => SettingsAmbientPreviewDisplay {
            effective_preset: *preset,
            effective_custom_id: None,
            label: preset.label(),
            is_previewing: committed_custom_id.is_some() || *preset != committed_preset,
        },
        Some(SettingsAmbientPreviewSelection::Custom(id)) => match find_custom_label(id.as_str()) {
            Some(label) => SettingsAmbientPreviewDisplay {
                effective_preset: committed_preset,
                effective_custom_id: Some(id.as_str()),
                label,
                is_previewing: committed_custom_id != Some(id.as_str()),
            },
            None => committed_display(),
        },
        None => committed_display(),
    }
}

/// Deterministic cache key identifying one rendered Settings Ambient preview frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbientPreviewCacheKey {
    /// Built-in preset key when `custom_id` is `None`.
    pub preset: AmbientPreset,
    /// Saved custom ambient slug when rendering a declarative custom spec.
    pub custom_id: Option<String>,
    /// Deterministic FNV-1a content hash of the active custom spec fields (`0` for built-in presets).
    pub custom_spec_hash: u64,
}

/// Folds `bytes` into an FNV-1a 64-bit accumulator with zero heap allocations (`PROG-027`).
fn fnv1a_fold_bytes(mut acc: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        acc = (acc ^ u64::from(byte)).wrapping_mul(FNV1A_PRIME_64);
    }
    acc
}

/// Folds canonical `f32` bits (normalizing `-0.0` to `+0.0`) into an FNV-1a accumulator (`RULE-027`).
fn fnv1a_fold_f32(acc: u64, value: f32) -> u64 {
    let canonical = if value == 0.0 { 0.0_f32 } else { value };
    fnv1a_fold_bytes(acc, &canonical.to_bits().to_le_bytes())
}

/// Hashes every field of `spec` deterministically with zero heap allocations for 8 FPS render-path cache lookups.
fn hash_custom_ambient_spec(spec: &CustomAmbientSpec) -> u64 {
    let mut h = fnv1a_fold_bytes(FNV1A_OFFSET_BASIS_64, spec.id.as_bytes());
    h = fnv1a_fold_bytes(h, &[0xff]);
    h = fnv1a_fold_bytes(h, spec.label.as_bytes());
    h = fnv1a_fold_f32(h, spec.speed);
    h = fnv1a_fold_bytes(h, &(spec.gradient.len() as u64).to_le_bytes());
    for stop in &spec.gradient {
        h = fnv1a_fold_f32(h, stop.pos);
        h = fnv1a_fold_bytes(h, &stop.color.to_le_bytes());
    }
    h = fnv1a_fold_bytes(h, &(spec.layers.len() as u64).to_le_bytes());
    for layer in &spec.layers {
        h = fnv1a_fold_bytes(h, layer.kind.as_str().as_bytes());
        h = fnv1a_fold_bytes(h, &layer.color.to_le_bytes());
        h = fnv1a_fold_f32(h, layer.opacity);
        h = fnv1a_fold_f32(h, layer.frequency);
        h = fnv1a_fold_f32(h, layer.amplitude);
        h = fnv1a_fold_f32(h, layer.speed);
        h = fnv1a_fold_f32(h, layer.y_center);
        h = fnv1a_fold_f32(h, layer.sharpness);
        h = fnv1a_fold_f32(h, layer.phase);
    }
    h = fnv1a_fold_bytes(h, &(spec.particles.len() as u64).to_le_bytes());
    for group in &spec.particles {
        h = fnv1a_fold_bytes(h, group.motion.as_str().as_bytes());
        h = fnv1a_fold_bytes(h, &group.color.to_le_bytes());
        h = fnv1a_fold_bytes(h, &(group.count as u64).to_le_bytes());
        h = fnv1a_fold_f32(h, group.size);
        h = fnv1a_fold_f32(h, group.speed);
        h = fnv1a_fold_f32(h, group.opacity);
        h = fnv1a_fold_f32(h, group.direction);
        h = fnv1a_fold_bytes(h, &group.seed.to_le_bytes());
    }
    h = fnv1a_fold_bytes(h, &(spec.events.len() as u64).to_le_bytes());
    for event in &spec.events {
        h = fnv1a_fold_bytes(h, event.kind.as_str().as_bytes());
        h = fnv1a_fold_bytes(h, &event.color.to_le_bytes());
        h = fnv1a_fold_bytes(h, &event.period_ms.to_le_bytes());
        h = fnv1a_fold_bytes(h, &event.duration_ms.to_le_bytes());
        h = fnv1a_fold_bytes(h, &event.offset_ms.to_le_bytes());
        h = fnv1a_fold_f32(h, event.intensity);
        h = fnv1a_fold_f32(h, event.size);
    }
    h
}

/// Builds the deterministic `AmbientPreviewCacheKey` for `(preset, custom_spec)`.
pub fn ambient_preview_cache_key(
    preset: AmbientPreset,
    custom_spec: Option<&CustomAmbientSpec>,
) -> AmbientPreviewCacheKey {
    match custom_spec {
        Some(spec) => AmbientPreviewCacheKey {
            preset,
            custom_id: Some(spec.id.clone()),
            custom_spec_hash: hash_custom_ambient_spec(spec),
        },
        None => AmbientPreviewCacheKey {
            preset,
            custom_id: None,
            custom_spec_hash: 0,
        },
    }
}

/// Single-slot cached GPUI `RenderImage` holder for Settings' inline Ambient preview banner with safe atlas retirement.
pub struct SettingsAmbientPreviewCache {
    /// Cache key matching the currently stored `image`.
    active_key: Option<AmbientPreviewCacheKey>,
    /// Cached BGRA8 `RenderImage` for `active_key`.
    image: Option<Arc<RenderImage>>,
    /// Tracks whether `image` was presented to GPUI so superseded presented images are dropped via `cx.drop_image`.
    image_presented: bool,
    /// Superseded presented `RenderImage`s waiting for GPUI to release its previous scene-graph clone.
    retired: Vec<Arc<RenderImage>>,
}

impl Default for SettingsAmbientPreviewCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsAmbientPreviewCache {
    /// Creates an empty Settings Ambient preview cache with zero allocated images.
    pub fn new() -> Self {
        Self {
            active_key: None,
            image: None,
            image_presented: false,
            retired: Vec::new(),
        }
    }

    /// Returns a cached `RenderImage` for `(preset, custom_spec)` or renders and caches one on key change.
    pub fn resolve_frame(
        &mut self,
        preset: AmbientPreset,
        custom_spec: Option<&CustomAmbientSpec>,
    ) -> Option<Arc<RenderImage>> {
        let next_key = ambient_preview_cache_key(preset, custom_spec);
        if self.active_key.as_ref() == Some(&next_key)
            && let Some(existing) = self.image.as_ref()
        {
            return Some(Arc::clone(existing));
        }

        let built =
            build_ambient_frame_image(preset, custom_spec, SETTINGS_AMBIENT_PREVIEW_PHASE_MS)?;
        if let Some(previous) = self.image.replace(Arc::clone(&built))
            && self.image_presented
        {
            self.retired.push(previous);
        }
        self.active_key = Some(next_key);
        self.image_presented = false;
        Some(built)
    }

    /// Marks the currently cached preview image as presented to GPUI so future replacements retire it cleanly.
    pub fn mark_presented(&mut self) {
        if self.image.is_some() {
            self.image_presented = true;
        }
    }

    /// Drains retired preview images with no remaining GPUI holders (`Arc::strong_count == 1`) for safe `cx.drop_image`.
    pub fn drain_droppable(&mut self) -> Vec<Arc<RenderImage>> {
        let mut droppable = Vec::new();
        let mut retained = Vec::new();
        for image in self.retired.drain(..) {
            if Arc::strong_count(&image) == 1 {
                droppable.push(image);
            } else {
                retained.push(image);
            }
        }
        self.retired = retained;
        droppable
    }
}

/// Snapshot of one first-party OwO sibling add-on's local install, busy, error, and disclosure state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsAddonSnapshot {
    /// True when passive local detection found this sibling add-on on this Mac.
    pub installed: bool,
    /// Active background `Install` or `Uninstall` operation, if any.
    pub busy: Option<AddonLifecycleAction>,
    /// Concise sanitized error message from the most recent failed lifecycle action, if any.
    pub last_error: Option<String>,
    /// True when the inline `Learn more` detail block is expanded.
    pub learn_more_expanded: bool,
}

/// Live snapshot of cockpit settings read by `SettingsWindow` on every render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSnapshot {
    /// Active workspace-wide Buddy Icon Pack.
    pub icon_pack: IconPackId,
    /// Active workspace-wide local Buddy sprite pack slug overriding `icon_pack`, or `None`.
    pub active_local_pack_id: Option<String>,
    /// Unlocked/visible local Buddy sprite packs rendered alongside built-in Icon Packs in Settings.
    pub visible_local_packs: Vec<Arc<LocalBuddyPack>>,
    /// Active cockpit Theme Preset (fallback when `custom_palette_id` is `None`).
    pub theme_preset: ThemePreset,
    /// Active saved custom palette slug overriding `theme_preset`, or `None`.
    pub custom_palette_id: Option<String>,
    /// Saved custom palettes `(id, label, ThemeColors)` rendered alongside built-in presets in Settings.
    pub custom_palettes: Vec<(String, String, ThemeColors)>,
    /// Optional user-selected Needs-Attention highlight override (`None` = active palette default).
    pub attention_color: Option<u32>,
    /// Resolved live RGB palette applied to both cockpit and Settings windows.
    pub theme_colors: ThemeColors,
    /// Whether inline Sidebar Buddy sprites are currently visible.
    pub show_inline_buddies: bool,
    /// Persisted preferred Left Sessions Sidebar mode (`Expanded` or `Condensed`).
    pub default_sidebar_mode: DefaultSidebarMode,
    /// Active terminal monospace font size in logical pixels (`9..=28`).
    pub terminal_font_size_px: u8,
    /// Complete Ghostty-compatible terminal typography, palette, cursor, layout, and input settings.
    pub terminal: TerminalSettings,
    /// Whether the top-middle native ambient visualization bar is currently visible.
    pub ambient_visible: bool,
    /// Currently selected built-in ambient visualization preset.
    pub ambient_preset: AmbientPreset,
    /// Active saved custom ambient slug overriding `ambient_preset`, or `None`.
    pub custom_ambient_id: Option<String>,
    /// Saved custom procedural ambients `(id, label)` rendered alongside built-in presets in Settings.
    pub custom_ambients: Vec<(String, String)>,
    /// Whether supported coding agents launch with skip-permissions flags enabled (off by default).
    pub dangerously_skip_permissions: bool,
    /// Whether interactive UI close triggers open a confirmation dialog before closing a Session (on by default).
    pub confirm_close_session: bool,
    /// Whether OwO Mux's macOS Keep Alive ("caffeine") assertion is enabled (on by default).
    pub keep_alive_enabled: bool,
    /// Whether developer Debug Mode is active (off by default, zero overhead when disabled).
    pub debug_mode: bool,
    /// Honest macOS Keep Alive / Clamshell status headline displayed in the `KEEP ALIVE` section.
    pub keep_alive_headline: &'static str,
    /// Persisted bottom-right toast and macOS Bell notification preferences.
    pub notifications: NotificationSettings,
    /// Persisted Bottom Status Bar visibility and per-segment display toggles.
    pub status_bar: StatusBarSettings,
    /// When `true`, hides the `OwO Control` Context Tile in the right drawer.
    pub control_tile_hidden: bool,
    /// Persisted `OwO Speak` `Dictation` right-drawer tab visibility mode (`Auto`, `Always`, or `Hidden`).
    pub speak_tab_mode: SpeakTabMode,
    /// True when passive local auto-detection found `OwO Speak` on this Mac.
    pub speak_installed: bool,
    /// Effective visibility of the `Dictation` Context Tile.
    pub speak_transcripts_tab: bool,
    /// Ordered per-add-on snapshots aligned with `OwOAddonId::ALL` (`Speak`, `Control`, `Hardware`, `Harness`).
    pub addons: [SettingsAddonSnapshot; 4],
    /// Count of live Sessions currently carrying an explicit Buddy sprite override.
    pub session_override_count: usize,
    /// Ordered list of the local Host and configured remote SSH Hosts for the `HOSTS` section.
    pub hosts: Vec<SettingsHostRow>,
}

/// Applies loaded `AppSettings` to `runtime` and `buddies` on startup, returning the resolved `(ThemePreset, ThemeColors)`.
pub fn apply_startup_app_settings<S, T>(
    runtime: &mut CockpitRuntime<S, T>,
    buddies: &mut BuddyStateController,
    settings: &AppSettings,
) -> Result<(ThemePreset, ThemeColors), CoreError>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    buddies.set_active_pack(settings.icon_pack);
    runtime.set_panel_visible(PanelSlot::BuddiesSliver, settings.show_inline_buddies)?;
    runtime.set_panel_visible(PanelSlot::Sidebar, true)?;
    let theme_colors = ThemeColors::resolve(settings.theme_preset, settings.attention_color);
    runtime.apply_terminal_config(settings.terminal.to_vt_config(&theme_colors));
    runtime.set_option_as_alt(settings.terminal.macos_option_as_alt);
    runtime.set_debug_mode(settings.debug_mode);
    Ok((settings.theme_preset, theme_colors))
}

/// Builds centered `580×600` native macOS `WindowOptions` for the single-instance Settings window.
pub(crate) fn settings_window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(
        None,
        size(px(SETTINGS_WINDOW_WIDTH_PX), px(SETTINGS_WINDOW_HEIGHT_PX)),
        cx,
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(crate::SETTINGS_WINDOW_TITLE.into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: true,
        is_minimizable: false,
        window_min_size: Some(size(
            px(SETTINGS_WINDOW_WIDTH_PX),
            px(SETTINGS_WINDOW_HEIGHT_PX),
        )),
        ..Default::default()
    }
}

/// Opens the single-instance native macOS Settings window or brings the existing instance to the foreground.
///
/// Defers `cx.activate(true)` onto the next foreground turn so synchronous AppKit `windowDidBecomeKey:`
/// callbacks never re-enter GPUI while `AppCell` is mutably borrowed.
pub(crate) fn open_or_focus_settings_window(
    cockpit: &Entity<CockpitShell>,
    slot: &Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
    settings_window_id: &Rc<Cell<Option<u32>>>,
    cx: &mut App,
) {
    SettingsWindow::open_for_tab(cockpit, slot, settings_window_id, None, cx);
}

/// Closes the Settings window if one is currently open (called when the main cockpit window closes or via `ctl ui settings close`).
pub(crate) fn close_settings_window_if_open(
    slot: &Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
    settings_window_id: &Rc<Cell<Option<u32>>>,
    cx: &mut App,
) {
    settings_window_id.set(None);
    if let Some(handle) = slot.take() {
        let _ = handle.update(cx, |view, window, cx| {
            view.clear_ambient_preview_on_cockpit(cx);
            window.remove_window();
        });
    }
}

/// Dedicated native macOS GPUI Settings window synchronized live with `CockpitShell`.
pub struct SettingsWindow {
    /// Weak handle to the main `CockpitShell` entity so Settings never prevents cockpit teardown.
    pub(crate) cockpit: WeakEntity<CockpitShell>,
    /// Shared cell publishing this Settings window's live macOS `CGWindowID` to `CockpitShell`.
    settings_window_id: Rc<Cell<Option<u32>>>,
    /// Last `CGWindowID` captured for this window instance so `Drop` only clears its own ID.
    own_window_id: Option<u32>,
    /// Focus handle keeping `Esc`, `Cmd+W`, tab shortcuts, and inline text editors active inside Settings.
    pub(crate) focus_handle: FocusHandle,
    /// Currently active top-level Settings navigation tab.
    active_tab: SettingsTab,
    /// Lazy built-in BGRA8 `RenderImage` cache backing live animated Icon Pack preview strips.
    sprites: BuddySpriteAtlas,
    /// Last rendered `SettingsSnapshot` used to skip unfocused repaints during streaming PTY updates.
    last_snapshot: SettingsSnapshot,
    /// Tracks window activation so the 8 FPS preview timer pauses at 0 Hz when unfocused.
    window_is_active: bool,
    /// Launch timestamp driving deterministic animation phase across all pack preview strips.
    started_at: Instant,
    /// Subscription repainting Settings only when cockpit preference state actually changes.
    _cockpit_subscription: Subscription,
    /// Subscription pausing/resuming the preview animation timer on window focus changes.
    _activation_subscription: Subscription,
    /// Lightweight 8 FPS animation task active only while focused on the `Appearance` tab.
    animation_task: Option<Task<()>>,
    /// Active inline Add Remote Host form state when the user opens the Hosts add panel.
    pub(crate) add_host_form: Option<AddRemoteHostFormState>,
    /// Inline validation or persistence error shown beneath the Hosts list/form.
    host_action_error: Option<String>,
    /// Active inline `#RRGGBB` hex color editor for one toast category, if focused.
    pub(crate) toast_color_editor: Option<ToastColorHexEditor>,
    /// Terminal tab local UI state (installed font cache, inline font/color editors, Ghostty import banner).
    pub(crate) terminal_tab: TerminalTabState,
    /// Transient hovered ambient preset pill inside Settings driving live top-bar and inline preview.
    hovered_ambient_preview: Option<SettingsAmbientPreviewSelection>,
    /// Cached BGRA8 `RenderImage` for Settings' inline Ambient preview banner.
    ambient_preview_cache: SettingsAmbientPreviewCache,
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        if self.own_window_id.is_some() && self.settings_window_id.get() == self.own_window_id {
            self.settings_window_id.set(None);
        }
    }
}

impl SettingsWindow {
    /// Opens or focuses the single-instance Settings window, optionally switching directly to `tab`.
    pub fn open_for_tab(
        cockpit: &Entity<CockpitShell>,
        slot: &Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
        settings_window_id: &Rc<Cell<Option<u32>>>,
        tab: Option<SettingsTab>,
        cx: &mut App,
    ) {
        if let Some(handle) = slot.get() {
            let activated = handle.update(cx, |view, window, cx| {
                if let Some(id) = macos_window::cg_window_id_from_window(window) {
                    view.own_window_id = Some(id);
                    view.settings_window_id.set(Some(id));
                }
                if let Some(target_tab) = tab {
                    view.set_active_tab(target_tab, cx);
                }
                view.focus_handle.focus(window);
                window.activate_window();
                window.refresh();
            });
            if activated.is_ok() {
                cx.spawn(async move |cx| {
                    let _ = cx.update(|cx| cx.activate(true));
                })
                .detach();
                return;
            }
            slot.set(None);
            settings_window_id.set(None);
        }

        let cockpit_entity = cockpit.clone();
        let shared_window_id = Rc::clone(settings_window_id);
        let initial_tab = tab.unwrap_or(SettingsTab::Appearance);
        let options = settings_window_options(cx);
        match cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                SettingsWindow::new_on_tab(
                    cockpit_entity,
                    shared_window_id,
                    initial_tab,
                    window,
                    cx,
                )
            })
        }) {
            Ok(handle) => {
                slot.set(Some(handle));
                cx.spawn(async move |cx| {
                    let _ = cx.update(|cx| cx.activate(true));
                })
                .detach();
            }
            Err(err) => {
                settings_window_id.set(None);
                eprintln!("owo-mux failed to open Settings window: {err}");
            }
        }
    }

    /// Creates a new `SettingsWindow` on the default `Appearance` tab bound live to `cockpit`.
    pub fn new(
        cockpit: Entity<CockpitShell>,
        settings_window_id: Rc<Cell<Option<u32>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_on_tab(
            cockpit,
            settings_window_id,
            SettingsTab::Appearance,
            window,
            cx,
        )
    }

    /// Creates a new `SettingsWindow` opened directly on `initial_tab`, records its macOS `CGWindowID`, and focuses its root keyboard handler.
    pub fn new_on_tab(
        cockpit: Entity<CockpitShell>,
        settings_window_id: Rc<Cell<Option<u32>>>,
        initial_tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_is_active = window.is_window_active();
        let own_window_id = macos_window::cg_window_id_from_window(window);
        settings_window_id.set(own_window_id);
        let initial_snapshot = cockpit.read(cx).settings_snapshot();

        let cockpit_subscription = cx.observe(&cockpit, |view, cockpit, cx| {
            let next_snapshot = cockpit.read(cx).settings_snapshot();
            if next_snapshot != view.last_snapshot {
                view.last_snapshot = next_snapshot;
                cx.notify();
            }
        });
        let activation_subscription = cx.observe_window_activation(window, |view, window, cx| {
            view.window_is_active = window.is_window_active();
            if view.window_is_active {
                view.focus_handle.focus(window);
            } else {
                view.clear_ambient_preview_on_cockpit(cx);
            }
            view.sync_animation_task(cx);
            cx.notify();
        });
        let cockpit_for_close = cockpit.downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(cockpit) = cockpit_for_close.upgrade() {
                cockpit.update(cx, |shell, cx| {
                    shell.clear_ambient_preview(cx);
                });
            }
            true
        });

        let mut view = Self {
            cockpit: cockpit.downgrade(),
            settings_window_id,
            own_window_id,
            focus_handle,
            active_tab: initial_tab,
            sprites: BuddySpriteAtlas::new(),
            last_snapshot: initial_snapshot,
            window_is_active,
            started_at: Instant::now(),
            _cockpit_subscription: cockpit_subscription,
            _activation_subscription: activation_subscription,
            animation_task: None,
            add_host_form: None,
            host_action_error: None,
            toast_color_editor: None,
            terminal_tab: TerminalTabState::default(),
            hovered_ambient_preview: None,
            ambient_preview_cache: SettingsAmbientPreviewCache::new(),
        };
        view.sync_animation_task(cx);
        view
    }

    /// Returns the currently active top-level Settings navigation tab.
    pub const fn active_tab(&self) -> SettingsTab {
        self.active_tab
    }

    /// Switches the active Settings tab programmatically, clearing transient inline editors and hover previews.
    pub fn set_active_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        if self.active_tab == SettingsTab::Appearance {
            self.clear_ambient_preview_on_cockpit(cx);
        }
        self.clear_all_inline_editors();
        self.active_tab = tab;
        self.sync_animation_task(cx);
        cx.notify();
    }

    /// Closes every active inline text editor across all Settings tabs so keyboard focus stays unambiguous.
    pub(crate) fn clear_all_inline_editors(&mut self) {
        self.toast_color_editor = None;
        self.add_host_form = None;
        self.terminal_tab.clear_editors();
    }

    /// Starts or stops the 8 FPS Buddy preview animation timer based on window focus and active tab.
    fn sync_animation_task(&mut self, cx: &mut Context<Self>) {
        if !self.window_is_active || self.active_tab != SettingsTab::Appearance {
            self.animation_task = None;
            return;
        }
        if self.animation_task.is_some() {
            return;
        }
        self.animation_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(SETTINGS_ANIMATION_INTERVAL)
                    .await;
                let keep_running = this.update(cx, |view, cx| {
                    if !view.window_is_active || view.active_tab != SettingsTab::Appearance {
                        view.animation_task = None;
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep_running, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Returns monotonic milliseconds elapsed since Settings opened, saturating at `u64::MAX`.
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Clears any local Settings Ambient hover preview and restores the committed style on `CockpitShell`.
    fn clear_ambient_preview_on_cockpit(&mut self, cx: &mut Context<Self>) {
        if self.hovered_ambient_preview.take().is_some()
            && let Some(cockpit) = self.cockpit.upgrade()
        {
            cockpit.update(cx, |shell, cx| {
                shell.clear_ambient_preview(cx);
            });
        }
    }

    /// Closes the Settings window cleanly on `Esc` or `Cmd+W`, or routes keyboard input to the active inline Add Remote Host form.
    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = to_key_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();
        if is_cmd_w_shortcut(key, modifiers) {
            cx.stop_propagation();
            self.clear_ambient_preview_on_cockpit(cx);
            window.remove_window();
            return;
        }

        if self.handle_terminal_tab_key_down(event, modifiers, key, cx) {
            return;
        }

        if let Some(editor) = self.toast_color_editor.as_mut() {
            if key == "escape" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.toast_color_editor = None;
                    cx.notify();
                }
                return;
            }
            if key == "enter" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.submit_toast_color_editor(cx);
                }
                return;
            }
            if key == "backspace" {
                cx.stop_propagation();
                if modifiers.platform {
                    editor.clear();
                } else {
                    editor.backspace();
                }
                cx.notify();
                return;
            }
            if modifiers.platform
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.shift
                && key.eq_ignore_ascii_case("v")
            {
                cx.stop_propagation();
                if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text())
                    && editor.insert_text(&pasted)
                {
                    cx.notify();
                }
                return;
            }
            if !modifiers.platform && !modifiers.control {
                let inserted = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .or_else(|| {
                        if modifiers.alt || key.chars().count() != 1 {
                            None
                        } else {
                            Some(key)
                        }
                    });
                if let Some(text) = inserted {
                    cx.stop_propagation();
                    if editor.insert_text(text) {
                        cx.notify();
                    }
                    return;
                }
            }
            return;
        }

        if let Some(form) = self.add_host_form.as_mut() {
            if key == "escape" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.add_host_form = None;
                    self.host_action_error = None;
                    cx.notify();
                }
                return;
            }
            if key == "tab" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt {
                    cx.stop_propagation();
                    if modifiers.shift {
                        form.focus_previous_field();
                    } else {
                        form.focus_next_field();
                    }
                    cx.notify();
                }
                return;
            }
            if key == "enter" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.submit_add_remote_host(cx);
                }
                return;
            }
            if key == "backspace" {
                cx.stop_propagation();
                if modifiers.platform {
                    form.clear_active_field();
                } else {
                    form.backspace();
                }
                self.host_action_error = None;
                cx.notify();
                return;
            }
            if modifiers.platform
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.shift
                && key.eq_ignore_ascii_case("v")
            {
                cx.stop_propagation();
                if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text())
                    && form.insert_text(&pasted)
                {
                    self.host_action_error = None;
                    cx.notify();
                }
                return;
            }
            if !modifiers.platform && !modifiers.control {
                let inserted = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .or_else(|| {
                        if modifiers.alt {
                            None
                        } else if key == "space" {
                            Some(" ")
                        } else if key.chars().count() == 1 {
                            Some(key)
                        } else {
                            None
                        }
                    });
                if let Some(text) = inserted {
                    cx.stop_propagation();
                    if form.insert_text(text) {
                        self.host_action_error = None;
                        cx.notify();
                    }
                    return;
                }
            }
            return;
        }

        if let Some(tab) = resolve_settings_tab_shortcut(key, modifiers) {
            cx.stop_propagation();
            self.set_active_tab(tab, cx);
            return;
        }

        if resolve_settings_window_key(key, modifiers) == SettingsWindowKeyAction::Close {
            cx.stop_propagation();
            self.clear_ambient_preview_on_cockpit(cx);
            window.remove_window();
        }
    }

    /// Validates and commits the active inline toast hex color editor onto `CockpitShell`.
    fn submit_toast_color_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.toast_color_editor.as_mut() else {
            return;
        };
        let target = editor.target;
        match editor.parse_override() {
            Ok(parsed_color) => {
                if let Some(cockpit) = self.cockpit.upgrade() {
                    cockpit.update(cx, |shell, cx| {
                        shell.set_toast_kind_color(target, parsed_color, cx);
                    });
                }
                self.toast_color_editor = None;
            }
            Err(message) => {
                editor.error = Some(message);
            }
        }
        cx.notify();
    }

    /// Validates the inline Add Remote Host form and asks `CockpitShell` to persist and hot-register the Host.
    fn submit_add_remote_host(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.add_host_form.as_ref() else {
            return;
        };
        let config = match form.build_remote_host_config() {
            Ok(config) => config,
            Err(err) => {
                self.host_action_error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let Some(cockpit) = self.cockpit.upgrade() else {
            return;
        };
        let result = cockpit.update(cx, |shell, cx| shell.add_remote_host(config, cx));
        match result {
            Ok(()) => {
                self.add_host_form = None;
                self.host_action_error = None;
            }
            Err(err) => {
                self.host_action_error = Some(err);
            }
        }
        cx.notify();
    }

    /// Asks `CockpitShell` to remove remote Host `host_id` from `config.toml` and live runtime state.
    fn remove_remote_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let Some(cockpit) = self.cockpit.upgrade() else {
            return;
        };
        let result = cockpit.update(cx, |shell, cx| shell.remove_remote_host(&host_id, cx));
        match result {
            Ok(()) => {
                self.host_action_error = None;
            }
            Err(err) => {
                self.host_action_error = Some(err);
            }
        }
        cx.notify();
    }

    /// Renders the dynamic Buddy Icon Pack selector cards (iterating `IconPackId::ALL`) and override reset button.
    fn render_icon_pack_section(
        &mut self,
        snapshot: &SettingsSnapshot,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let has_overrides = snapshot.session_override_count > 0;
        let reset_label = if has_overrides {
            format!(
                "Reset All Session Overrides ({})",
                snapshot.session_override_count
            )
        } else {
            "Reset All Session Overrides".to_string()
        };

        let mut cards = div().w_full().min_w_0().flex().flex_col().gap_2();
        for pack in IconPackId::ALL {
            let is_active = pack == snapshot.icon_pack && snapshot.active_local_pack_id.is_none();
            let strip = pack_preview_strip(pack);
            let total_icons = pack.icons().len();

            let mut sprite_row = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5();
            for &icon in strip.icons {
                let frame_index = frame_index_for_icon_at(icon, BuddyPose::Typing, now_ms);
                let sprite_element = match resolve_icon_sprite_source(
                    icon,
                    BuddyPose::Typing,
                    frame_index,
                    &mut self.sprites,
                ) {
                    Some(source) => img(source)
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                    None => div()
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                };
                sprite_row = sprite_row.child(sprite_element);
            }
            if strip.overflow_count > 0 {
                sprite_row = sprite_row.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("+{}", strip.overflow_count)),
                );
            }

            cards = cards.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-icon-pack-{}",
                        pack.slug()
                    )))
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_active_icon_pack(pack, cx);
                                });
                            }
                        }),
                    )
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text_primary))
                                            .child(pack.label()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(if is_active {
                                                rgb(colors.text_secondary)
                                            } else {
                                                rgb(colors.text_muted)
                                            })
                                            .child(format!("{total_icons} icons")),
                                    ),
                            )
                            .when(is_active, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(colors.bg_window))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child("Active"),
                                )
                            }),
                    )
                    .child(sprite_row),
            );
        }

        for local_pack in &snapshot.visible_local_packs {
            let pack_id = local_pack.id().to_string();
            let pack_id_for_click = pack_id.clone();
            let is_active = snapshot.active_local_pack_id.as_deref() == Some(local_pack.id());
            let characters = local_pack.characters();
            let total_icons = characters.len();
            let visible_count = total_icons.min(SETTINGS_PREVIEW_MAX_ICONS);
            let overflow_count = total_icons.saturating_sub(visible_count);

            let mut sprite_row = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5();
            for character in &characters[..visible_count] {
                let sprite_element = match character
                    .preview_frame_at(BuddyPose::Typing, now_ms)
                    .and_then(|grid| self.sprites.custom_image(grid).ok())
                    .map(ImageSource::Render)
                {
                    Some(source) => img(source)
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                    None => div()
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                };
                sprite_row = sprite_row.child(sprite_element);
            }
            if overflow_count > 0 {
                sprite_row = sprite_row.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("+{overflow_count}")),
                );
            }

            cards = cards.child(
                div()
                    .id(SharedString::from(format!("settings-local-pack-{pack_id}")))
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_active_local_pack(&pack_id_for_click, cx);
                                });
                            }
                        }),
                    )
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text_primary))
                                            .child(local_pack.label().to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(if is_active {
                                                rgb(colors.text_secondary)
                                            } else {
                                                rgb(colors.text_muted)
                                            })
                                            .child(format!("{total_icons} icons")),
                                    ),
                            )
                            .when(is_active, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(colors.bg_window))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child("Active"),
                                )
                            }),
                    )
                    .when_some(local_pack.description(), |el, desc| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(desc.to_string()),
                        )
                    })
                    .child(sprite_row),
            );
        }

        div()
            .w_full()
            .min_w_0()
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
                    .gap_2()
                    .child(
                        div()
                            .id("settings-icon-pack-heading")
                            .flex_1()
                            .min_w_0()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cockpit) = view.cockpit.upgrade() {
                                        cockpit.update(cx, |shell, cx| {
                                            shell.handle_easter_egg_header_click(cx);
                                        });
                                    }
                                }),
                            )
                            .child(section_heading("BUDDY ICON PACK", colors)),
                    )
                    .child(
                        div()
                            .id("settings-reset-all-overrides")
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .border_1()
                            .border_color(if has_overrides {
                                rgb(colors.border_accent)
                            } else {
                                rgb(colors.border_subtle)
                            })
                            .bg(rgb(colors.bg_surface))
                            .when(has_overrides, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.reset_all_buddy_overrides(cx);
                                                });
                                            }
                                        }),
                                    )
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_overrides {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .child(reset_label),
                    ),
            )
            .child(cards)
    }

    /// Renders the wrapping Theme Preset swatch cards (`ThemePreset::ALL` + saved custom palettes) and Needs-Attention highlight color picker.
    fn render_theme_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let palette_default_attention = snapshot
            .custom_palette_id
            .as_deref()
            .and_then(|active_id| {
                snapshot
                    .custom_palettes
                    .iter()
                    .find(|(id, _, _)| id == active_id)
                    .map(|(_, _, palette)| palette.status_attention)
            })
            .unwrap_or_else(|| ThemeColors::from_preset(snapshot.theme_preset).status_attention);
        let active_palette_label = snapshot
            .custom_palette_id
            .as_deref()
            .and_then(|active_id| {
                snapshot
                    .custom_palettes
                    .iter()
                    .find(|(id, _, _)| id == active_id)
                    .map(|(_, label, _)| label.as_str())
            })
            .unwrap_or_else(|| snapshot.theme_preset.label());
        let mut swatches = div().w_full().min_w_0().flex().flex_wrap().gap_2();

        for preset in ThemePreset::ALL {
            let is_active = snapshot.custom_palette_id.is_none() && preset == snapshot.theme_preset;
            let palette = ThemeColors::from_preset(preset);
            swatches = swatches.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-theme-{}",
                        preset.as_str()
                    )))
                    .w(px(SETTINGS_THEME_CARD_WIDTH_PX))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_1p5()
                    .py_2()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_theme_preset(preset, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(SETTINGS_THEME_SWATCH_HEIGHT_PX))
                            .rounded_sm()
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgb(palette.border_subtle))
                            .bg(rgb(palette.terminal_bg))
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .w(px(SETTINGS_THEME_SWATCH_SIDEBAR_PX))
                                    .h_full()
                                    .bg(rgb(palette.bg_panel))
                                    .border_r_1()
                                    .border_color(rgb(palette.border_subtle)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .px_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .child(swatch_dot(palette.border_accent))
                                    .child(swatch_dot(palette.status_running))
                                    .child(swatch_dot(palette.status_attention)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_center()
                            .text_xs()
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_secondary)
                            })
                            .child(preset.label()),
                    ),
            );
        }

        for (custom_id, custom_label, palette) in &snapshot.custom_palettes {
            let is_active = snapshot.custom_palette_id.as_deref() == Some(custom_id.as_str());
            let id_for_click = custom_id.clone();
            let palette = *palette;
            swatches = swatches.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-theme-custom-{custom_id}"
                    )))
                    .w(px(SETTINGS_THEME_CARD_WIDTH_PX))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_1p5()
                    .py_2()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_custom_palette(&id_for_click, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(SETTINGS_THEME_SWATCH_HEIGHT_PX))
                            .rounded_sm()
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgb(palette.border_subtle))
                            .bg(rgb(palette.terminal_bg))
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .w(px(SETTINGS_THEME_SWATCH_SIDEBAR_PX))
                                    .h_full()
                                    .bg(rgb(palette.bg_panel))
                                    .border_r_1()
                                    .border_color(rgb(palette.border_subtle)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .px_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .child(swatch_dot(palette.border_accent))
                                    .child(swatch_dot(palette.status_running))
                                    .child(swatch_dot(palette.status_attention)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_center()
                            .text_xs()
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_secondary)
                            })
                            .child(custom_label.clone()),
                    ),
            );
        }

        let mut attention_row = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5();
        for swatch in ATTENTION_COLOR_SWATCHES {
            let is_selected = snapshot.attention_color == swatch.color;
            let fill_color = swatch.color.unwrap_or(palette_default_attention);
            let tooltip_text = match swatch.color {
                Some(_) => swatch.label.to_string(),
                None => format!("{} ({})", swatch.label, active_palette_label),
            };
            attention_row = attention_row.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-attention-color-{}",
                        swatch.slug
                    )))
                    .p_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if is_selected {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.border_color(rgb(colors.text_secondary)))
                    .tooltip(simple_tooltip_builder(tooltip_text, colors))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_attention_color(swatch.color, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .size(px(SETTINGS_ATTENTION_SWATCH_PX))
                            .rounded_sm()
                            .bg(rgb(fill_color))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .when(swatch.color.is_none(), |el| {
                                el.flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(crate::theme::contrasting_foreground_for_bg(
                                        fill_color,
                                    )))
                                    .child("•")
                            }),
                    ),
            );
        }

        let attention_card = settings_card(colors)
            .px_3()
            .py_2p5()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(settings_row_label_column(
                        "Attention Color",
                        "Border cue when a Session waits for you",
                        colors.text_primary,
                        colors,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(colors.bg_panel))
                            .border_2()
                            .border_color(rgb(colors.status_attention))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(swatch_dot(colors.status_attention))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .child("Preview"),
                            ),
                    ),
            )
            .child(attention_row)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(swatch_dot(colors.status_error))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child("Errors always highlight red"),
                    ),
            );

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("THEME", colors))
            .child(swatches)
            .child(attention_card)
    }

    /// Renders the Interface preferences section (inline Sidebar Buddies toggle, default Sidebar mode selector, terminal font size stepper, and Session close confirmation toggle).
    fn render_interface_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let inline_enabled = snapshot.show_inline_buddies;
        let confirm_close_enabled = snapshot.confirm_close_session;

        let mut sidebar_mode_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for mode in DefaultSidebarMode::ALL {
            let is_selected = mode == snapshot.default_sidebar_mode;
            sidebar_mode_buttons = sidebar_mode_buttons.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-sidebar-mode-{}",
                        mode.slug()
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .when(!is_selected, |el| {
                        el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    })
                    .text_xs()
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_secondary)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_default_sidebar_mode(mode, cx);
                                });
                            }
                        }),
                    )
                    .child(mode.label()),
            );
        }

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("INTERFACE", colors))
            .child(
                settings_card(colors)
                    .child(render_notification_toggle_row(
                        "settings-toggle-inline-buddies",
                        "Inline Sidebar Buddies",
                        "Show animated characters beside Sessions",
                        inline_enabled,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_show_inline_buddies(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(settings_row_label_column(
                                "Default Sidebar Mode",
                                "Left Sessions rail layout on launch",
                                colors.text_primary,
                                colors,
                            ))
                            .child(sidebar_mode_buttons),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-toggle-confirm-close-session",
                        "Confirm before closing a Session",
                        "Ask before closing via ×, ⌘W, or Close menu",
                        confirm_close_enabled,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_confirm_close_session(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(settings_row_label_column(
                                "Refresh All",
                                "Re-sync sessions, metrics, tickets, artifacts, and installed apps",
                                colors.text_primary,
                                colors,
                            ))
                            .child(
                                div()
                                    .id("settings-refresh-all-button")
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(rgb(colors.bg_window))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .hover(|style| {
                                        style
                                            .bg(rgb(colors.bg_surface_hover))
                                            .border_color(rgb(colors.border_accent))
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .tooltip(simple_tooltip_builder(
                                        "Force a full refresh across sessions, stats, tickets, and context tiles (⌘R)",
                                        colors,
                                    ))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.refresh_all_with_toast(cx);
                                                });
                                            }
                                        }),
                                    )
                                    .child("Refresh All (⌘R)"),
                            ),
                    ),
            )
    }

    /// Renders the Ambient Bar section with the `Show Ambient Bar` toggle, inline visual preview banner, and hover-previewable preset selector covering `AmbientPreset::ALL` and saved custom ambients.
    fn render_ambient_bar_section(
        &self,
        snapshot: &SettingsSnapshot,
        preview_label: &str,
        is_previewing: bool,
        preview_frame: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = snapshot.theme_colors;
        let ambient_visible = snapshot.ambient_visible;
        let active_preset = snapshot.ambient_preset;
        let active_custom_ambient_id = snapshot.custom_ambient_id.as_deref();

        let preview_caption = if is_previewing {
            format!("Preview · {preview_label}")
        } else {
            preview_label.to_string()
        };
        let preview_banner = div()
            .id("settings-ambient-preview-banner")
            .relative()
            .w_full()
            .min_w_0()
            .h(px(SETTINGS_AMBIENT_PREVIEW_HEIGHT_PX))
            .rounded_md()
            .overflow_hidden()
            .border_1()
            .border_color(if is_previewing {
                rgb(colors.border_accent)
            } else {
                rgb(colors.border_subtle)
            })
            .bg(rgb(colors.bg_window))
            .when_some(preview_frame, |el, frame| {
                el.child(
                    img(ImageSource::Render(frame))
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                )
            })
            .child(
                div()
                    .absolute()
                    .bottom_1()
                    .right_1p5()
                    .max_w_full()
                    .overflow_hidden()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgba(SETTINGS_AMBIENT_PREVIEW_BADGE_BG_RGBA))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(SETTINGS_AMBIENT_PREVIEW_BADGE_TEXT_RGB))
                    .child(preview_caption),
            );

        let mut preset_pills = div().w_full().min_w_0().flex().flex_wrap().gap_1p5();
        for preset in AmbientPreset::ALL {
            let is_selected = active_custom_ambient_id.is_none() && preset == active_preset;
            preset_pills = preset_pills.child(
                div()
                    .id(settings_ambient_preset_button_id(preset))
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_selected {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_selected {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .when(!is_selected, |el| {
                        el.hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .text_color(rgb(colors.text_primary))
                        })
                    })
                    .text_xs()
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_secondary)
                    })
                    .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                        let target = SettingsAmbientPreviewSelection::Builtin(preset);
                        if *hovered {
                            view.hovered_ambient_preview = Some(target);
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.preview_ambient_preset(preset, cx);
                                });
                            }
                            cx.notify();
                        } else if clear_hovered_ambient_preview_if_matches(
                            &mut view.hovered_ambient_preview,
                            &target,
                        ) {
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.clear_ambient_preset_preview(preset, cx);
                                });
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            view.hovered_ambient_preview = None;
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_ambient_preset(preset, cx);
                                });
                            }
                            cx.notify();
                        }),
                    )
                    .child(preset.label()),
            );
        }
        for (custom_id, custom_label) in &snapshot.custom_ambients {
            let is_selected = active_custom_ambient_id == Some(custom_id.as_str());
            let id_for_hover = custom_id.clone();
            let id_for_click = custom_id.clone();
            preset_pills = preset_pills.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-ambient-custom-{custom_id}"
                    )))
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_selected {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_selected {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .when(!is_selected, |el| {
                        el.hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .text_color(rgb(colors.text_primary))
                        })
                    })
                    .text_xs()
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_secondary)
                    })
                    .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                        let target = SettingsAmbientPreviewSelection::Custom(id_for_hover.clone());
                        if *hovered {
                            view.hovered_ambient_preview = Some(target);
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.preview_custom_ambient(&id_for_hover, cx);
                                });
                            }
                            cx.notify();
                        } else if clear_hovered_ambient_preview_if_matches(
                            &mut view.hovered_ambient_preview,
                            &target,
                        ) {
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.clear_custom_ambient_preview(&id_for_hover, cx);
                                });
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            view.hovered_ambient_preview = None;
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_custom_ambient(&id_for_click, cx);
                                });
                            }
                            cx.notify();
                        }),
                    )
                    .child(custom_label.clone()),
            );
        }

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("AMBIENT BAR", colors))
            .child(
                settings_card(colors)
                    .child(render_notification_toggle_row(
                        "settings-toggle-ambient-bar",
                        "Show Ambient Bar",
                        "Display the animated bar above the Terminal (⌘⇧V)",
                        ambient_visible,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_ambient_visible(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child("Ambient Style"),
                                    )
                                    .child(
                                        div().text_xs().text_color(rgb(colors.text_muted)).child(
                                            "Hover any style to preview live; click to apply",
                                        ),
                                    ),
                            )
                            .child(preview_banner)
                            .child(preset_pills),
                    ),
            )
    }

    /// Renders the `CONTEXT TILES & APPS` section with automatic background Install/Uninstall, Disable/Enable, and inline `Learn more` controls.
    fn render_context_tiles_and_apps_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let dictation_visible = snapshot.speak_transcripts_tab;
        let control_visible = !snapshot.control_tile_hidden;

        let mut card = settings_card(colors);
        for (idx, addon) in OwOAddonId::ALL.into_iter().enumerate() {
            if idx > 0 {
                card = card.child(div().h_px().w_full().bg(rgb(colors.border_subtle)));
            }
            let addon_state = &snapshot.addons[idx];
            let installed = addon_state.installed;
            let busy = addon_state.busy;
            let expanded = addon_state.learn_more_expanded;
            let error = addon_state.last_error.clone();

            let title = match addon {
                OwOAddonId::Speak => "OwO Speak (Dictation)",
                OwOAddonId::Control => "OwO Control",
                OwOAddonId::Hardware => "OwO Hardware",
                OwOAddonId::Harness => "OwO Harness",
            };
            let status_prefix = if let Some(action) = busy {
                action.busy_label()
            } else if installed {
                "Installed"
            } else {
                "Not installed"
            };
            let subtitle = format!("{status_prefix} · {}", addon.summary());

            let tile_visibility: Option<bool> = match addon {
                OwOAddonId::Speak => Some(dictation_visible),
                OwOAddonId::Control => Some(control_visible),
                OwOAddonId::Hardware | OwOAddonId::Harness => None,
            };

            let mut controls = div().flex_shrink_0().flex().items_center().gap_1p5();

            if let Some(action) = busy {
                controls = controls.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_secondary))
                        .child(action.busy_label()),
                );
            } else if !installed {
                controls = controls.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-addon-install-{}",
                            addon.slug()
                        )))
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface_active))
                        .border_1()
                        .border_color(rgb(colors.accent_primary))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.accent_primary_hover))
                        })
                        .tooltip(simple_tooltip_builder(
                            format!(
                                "Install {} automatically in the background",
                                addon.display_name()
                            ),
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, _window, cx| {
                                cx.stop_propagation();
                                if let Some(cockpit) = view.cockpit.upgrade() {
                                    cockpit.update(cx, |shell, cx| {
                                        shell.run_addon_lifecycle_action(
                                            addon,
                                            AddonLifecycleAction::Install,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        )
                        .child("Install"),
                );
            }

            if let Some(currently_visible) = tile_visibility {
                let toggle_label = if currently_visible {
                    "Disable"
                } else {
                    "Enable"
                };
                controls = controls.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-addon-visibility-{}",
                            addon.slug()
                        )))
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_secondary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(
                            if currently_visible {
                                format!(
                                    "Hide {} tile from the Context Drawer",
                                    addon.display_name()
                                )
                            } else {
                                format!("Show {} tile in the Context Drawer", addon.display_name())
                            },
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, _window, cx| {
                                cx.stop_propagation();
                                if let Some(cockpit) = view.cockpit.upgrade() {
                                    cockpit.update(cx, |shell, cx| {
                                        if currently_visible {
                                            shell.disable_context_tile(addon, None, cx);
                                        } else {
                                            shell.enable_context_tile(addon, cx);
                                        }
                                    });
                                }
                            }),
                        )
                        .child(toggle_label),
                );
            }

            if installed && busy.is_none() {
                controls = controls.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-addon-uninstall-{}",
                            addon.slug()
                        )))
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.status_error))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.status_error))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .tooltip(simple_tooltip_builder(
                            format!(
                                "Uninstall {} automatically in the background",
                                addon.display_name()
                            ),
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, _window, cx| {
                                cx.stop_propagation();
                                if let Some(cockpit) = view.cockpit.upgrade() {
                                    cockpit.update(cx, |shell, cx| {
                                        shell.run_addon_lifecycle_action(
                                            addon,
                                            AddonLifecycleAction::Uninstall,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        )
                        .child("Uninstall"),
                );
            }

            controls = controls.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-addon-learn-more-{}",
                        addon.slug()
                    )))
                    .flex_shrink_0()
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .text_color(rgb(colors.text_primary))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_addon_learn_more(addon, cx);
                                });
                            }
                        }),
                    )
                    .child(if expanded { "Hide" } else { "Learn more" }),
            );

            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-addon-row-{}",
                        addon.slug()
                    )))
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2p5()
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
                            .gap_3()
                            .child(settings_row_label_column(
                                title,
                                subtitle,
                                colors.text_primary,
                                colors,
                            ))
                            .child(controls),
                    )
                    .when_some(error, |el, message| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.status_error))
                                .text_xs()
                                .text_color(rgb(colors.status_error))
                                .child(message),
                        )
                    })
                    .when(expanded, |el| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text_secondary))
                                        .child(addon.trust_badge()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(colors.text_muted))
                                        .child(addon.airgap_instructions()),
                                ),
                        )
                    }),
            );
        }

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("CONTEXT TILES & APPS", colors))
            .child(card)
    }

    /// Renders the Bottom Status Bar section exposing master visibility and all six per-segment toggles.
    fn render_status_bar_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let sb = snapshot.status_bar;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_muted))
                    .child("STATUS BAR"),
            )
            .child(
                settings_card(colors)
                    .child(render_notification_toggle_row(
                        "settings-status-bar-visible",
                        "Show Bottom Status Bar",
                        "Compact 22 px terminal bar for context fill, plan quota, pace, and Keep Alive",
                        sb.visible,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            visible: Some(!sb.visible),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-context-window",
                        "Context Window %",
                        "Show active Session context fill (ctx 27%)",
                        sb.show_context_window,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_context_window: Some(!sb.show_context_window),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-subagents",
                        "Active Subagents",
                        "Show running subagent badge (⚡ 2) when active",
                        sb.show_subagents,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_subagents: Some(!sb.show_subagents),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-5h-quota",
                        "5-Hour Plan Quota",
                        "Show 5-hour rolling plan usage and reset countdown",
                        sb.show_5h_quota,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_5h_quota: Some(!sb.show_5h_quota),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-7d-quota",
                        "7-Day Plan Quota",
                        "Show 7-day rolling plan usage and reset countdown",
                        sb.show_7d_quota,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_7d_quota: Some(!sb.show_7d_quota),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-pace",
                        "Burn Pace",
                        "Show signed 7-day burn-rate pace delta (pace +4%)",
                        sb.show_pace,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_pace: Some(!sb.show_pace),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-status-bar-system-summary",
                        "System / Keep Alive Pill",
                        "Show clickable right-hand Keep Alive pill toggling System Monitor (⌘S)",
                        sb.show_system_summary,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.apply_status_bar_settings_update(
                                        StatusBarSettingsUpdate {
                                            show_system_summary: Some(!sb.show_system_summary),
                                            ..Default::default()
                                        },
                                        cx,
                                    );
                                });
                            }
                        }),
                    )),
            )
    }

    /// Renders the Notifications section exposing toast/bell toggles, auto-dismiss vs click-to-dismiss mode, duration stepper, category filters, and per-kind color pickers + hex inputs.
    fn render_notifications_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let notif = snapshot.notifications;
        let base_theme = snapshot.theme_colors;

        let dismiss_mode_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .child(render_dismiss_mode_pill(
                "settings-toast-mode-auto",
                "Auto-dismiss",
                notif.auto_dismiss,
                true,
                colors,
                cx,
            ))
            .child(render_dismiss_mode_pill(
                "settings-toast-mode-click",
                "Click to dismiss",
                !notif.auto_dismiss,
                false,
                colors,
                cx,
            ));

        let can_dec_secs =
            notif.auto_dismiss && notif.auto_dismiss_secs > MIN_TOAST_AUTO_DISMISS_SECS;
        let can_inc_secs =
            notif.auto_dismiss && notif.auto_dismiss_secs < MAX_TOAST_AUTO_DISMISS_SECS;
        let can_reset_secs =
            notif.auto_dismiss && notif.auto_dismiss_secs != DEFAULT_TOAST_AUTO_DISMISS_SECS;

        let duration_stepper = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .p_0p5()
                    .gap_0p5()
                    .rounded_md()
                    .bg(rgb(colors.bg_window))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .child(
                        div()
                            .id("settings-toast-duration-decrease")
                            .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if can_dec_secs {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .when(can_dec_secs, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.step_toast_auto_dismiss_secs(-1, cx);
                                                });
                                            }
                                        }),
                                    )
                            })
                            .child("−"),
                    )
                    .child(
                        div()
                            .w(px(SETTINGS_FONT_SIZE_READOUT_WIDTH_PX))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if notif.auto_dismiss {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .child(format!("{} s", notif.auto_dismiss_secs)),
                    )
                    .child(
                        div()
                            .id("settings-toast-duration-increase")
                            .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if can_inc_secs {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .when(can_inc_secs, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.step_toast_auto_dismiss_secs(1, cx);
                                                });
                                            }
                                        }),
                                    )
                            })
                            .child("+"),
                    ),
            )
            .child(
                div()
                    .id("settings-toast-duration-reset")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if can_reset_secs {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(rgb(colors.bg_window))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if can_reset_secs {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_muted)
                    })
                    .when(can_reset_secs, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cockpit) = view.cockpit.upgrade() {
                                        cockpit.update(cx, |shell, cx| {
                                            shell.reset_toast_auto_dismiss_secs(cx);
                                        });
                                    }
                                }),
                            )
                    })
                    .child("Reset"),
            );

        let mut color_rows = settings_card(colors);

        for (index, kind) in ToastKind::ALL.into_iter().enumerate() {
            if index > 0 {
                color_rows = color_rows.child(div().h_px().w_full().bg(rgb(colors.border_subtle)));
            }
            let current_override = match kind {
                ToastKind::Info => notif.toast_info_color,
                ToastKind::NeedsAttention => notif.toast_attention_color,
                ToastKind::Error => notif.toast_error_color,
                ToastKind::Success => notif.toast_success_color,
            };
            let theme_default =
                resolve_toast_accent_color(&NotificationSettings::default(), kind, base_theme);
            let effective_color = resolve_toast_accent_color(&notif, kind, base_theme);
            let active_editor = self
                .toast_color_editor
                .as_ref()
                .filter(|editor| editor.target == kind);
            let is_editing = active_editor.is_some();
            let hex_display = if let Some(editor) = active_editor {
                if editor.buffer.is_empty() {
                    "#RRGGBB".to_string()
                } else {
                    editor.buffer.clone()
                }
            } else {
                current_override
                    .map(format_hex_rgb_color)
                    .unwrap_or_else(|| "Theme".to_string())
            };

            let mut swatch_strip = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1();
            for swatch in ATTENTION_COLOR_SWATCHES {
                let is_selected = current_override == swatch.color;
                let fill_color = swatch.color.unwrap_or(theme_default);
                let tooltip_label = match swatch.color {
                    Some(_) => format!("{} ({})", swatch.label, kind.label()),
                    None => format!("Theme Default ({})", kind.label()),
                };
                swatch_strip = swatch_strip.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-toast-color-{}-{}",
                            kind.as_str(),
                            swatch.slug
                        )))
                        .p_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .border_2()
                        .border_color(if is_selected {
                            rgb(colors.border_accent)
                        } else {
                            rgb(colors.bg_surface)
                        })
                        .hover(|style| style.border_color(rgb(colors.text_secondary)))
                        .tooltip(simple_tooltip_builder(tooltip_label, colors))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, _window, cx| {
                                cx.stop_propagation();
                                view.toast_color_editor = None;
                                if let Some(cockpit) = view.cockpit.upgrade() {
                                    cockpit.update(cx, |shell, cx| {
                                        shell.set_toast_kind_color(kind, swatch.color, cx);
                                    });
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .size(px(SETTINGS_TOAST_SWATCH_PX))
                                .rounded_sm()
                                .bg(rgb(fill_color))
                                .border_1()
                                .border_color(rgb(colors.border_subtle)),
                        ),
                );
            }

            let editor_error = active_editor.and_then(|editor| editor.error.clone());
            color_rows = color_rows.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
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
                                    .gap_1p5()
                                    .child(swatch_dot(effective_color))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child(kind.label()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "settings-toast-hex-input-{}",
                                                kind.as_str()
                                            )))
                                            .w(px(SETTINGS_TOAST_HEX_INPUT_WIDTH_PX))
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_text()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(if is_editing {
                                                rgb(colors.border_accent)
                                            } else {
                                                rgb(colors.border_subtle)
                                            })
                                            .hover(|style| {
                                                style.border_color(rgb(colors.border_accent))
                                            })
                                            .tooltip(simple_tooltip_builder(
                                                "Click to enter custom #RRGGBB hex (Enter to apply, empty for theme default)",
                                                colors,
                                            ))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |view, _, window, cx| {
                                                    cx.stop_propagation();
                                                    view.clear_all_inline_editors();
                                                    view.toast_color_editor = Some(
                                                        ToastColorHexEditor::new(
                                                            kind,
                                                            current_override,
                                                        ),
                                                    );
                                                    view.focus_handle.focus(window);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(
                                                        if is_editing || current_override.is_some()
                                                        {
                                                            rgb(colors.text_primary)
                                                        } else {
                                                            rgb(colors.text_muted)
                                                        },
                                                    )
                                                    .child(hex_display),
                                            ),
                                    )
                                    .when(is_editing, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "settings-toast-hex-apply-{}",
                                                    kind.as_str()
                                                )))
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .bg(rgb(colors.accent_primary))
                                                .border_1()
                                                .border_color(rgb(colors.border_accent))
                                                .hover(|style| {
                                                    style.bg(rgb(colors.accent_primary_hover))
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(colors.text_primary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|view, _, _window, cx| {
                                                        cx.stop_propagation();
                                                        view.submit_toast_color_editor(cx);
                                                    }),
                                                )
                                                .child("Apply"),
                                        )
                                    }),
                            ),
                    )
                    .child(swatch_strip)
                    .when_some(editor_error, |el, err_msg| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(colors.status_error))
                                .child(err_msg),
                        )
                    }),
            );
        }

        div()
            .w_full()
            .min_w_0()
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
                    .gap_2()
                    .child(section_heading("NOTIFICATIONS", colors))
                    .child(
                        div()
                            .id("settings-send-test-toast")
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(colors.border_accent))
                            .bg(rgb(colors.bg_surface))
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cockpit) = view.cockpit.upgrade() {
                                        cockpit.update(cx, |shell, cx| {
                                            shell.send_test_notification_toast(cx);
                                        });
                                    }
                                }),
                            )
                            .child("Test Toast"),
                    ),
            )
            .child(
                settings_card(colors)
                    .child(render_notification_toggle_row(
                        "settings-toggle-toast-enabled",
                        "Toast Notifications",
                        "Show bottom-right alert cards for cockpit events",
                        notif.toast_enabled,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_toast_enabled(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-toggle-bell-enabled",
                        "Bell Chime",
                        "Play macOS alert sound on Needs Attention and Ticket completion",
                        notif.bell_enabled,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_bell_enabled(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(settings_row_label_column(
                                "Dismiss Mode",
                                "Auto-expire toasts or keep until clicked",
                                colors.text_primary,
                                colors,
                            ))
                            .child(dismiss_mode_buttons),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(settings_row_label_column(
                                "Auto-dismiss Duration",
                                "Seconds before toasts expire (2–60 s)",
                                if notif.auto_dismiss {
                                    colors.text_primary
                                } else {
                                    colors.text_muted
                                },
                                colors,
                            ))
                            .child(duration_stepper),
                    ),
            )
            .child(
                settings_card(colors)
                    .child(render_notification_toggle_row(
                        "settings-toggle-notify-attention",
                        "Notify on Needs Attention",
                        "Alert when an unfocused Session waits for input",
                        notif.notify_on_attention,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_notify_on_attention(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-toggle-notify-error",
                        "Notify on Errors",
                        "Surface runtime and SSH Host errors as toasts",
                        notif.notify_on_error,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_notify_on_error(cx);
                                });
                            }
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-toggle-notify-info",
                        "Notify on Info & Ticket Done",
                        "Surface info messages and completed Ticket alerts",
                        notif.notify_on_info,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_notify_on_info(cx);
                                });
                            }
                        }),
                    )),
            )
            .child(color_rows)
    }

    /// Renders the Coding Agents launch section with the global opt-in `Dangerously Skip Permissions` toggle and warning subtitle.
    fn render_agents_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let enabled = snapshot.dangerously_skip_permissions;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("AGENTS", colors))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(if enabled {
                        rgb(colors.status_attention)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child("Dangerously Skip Permissions"),
                                    )
                                    .when(enabled, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(rgb(colors.bg_window))
                                                .border_1()
                                                .border_color(rgb(colors.status_attention))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(colors.status_attention))
                                                .child("Warning: Active"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if enabled {
                                        rgb(colors.status_attention)
                                    } else {
                                        rgb(colors.text_muted)
                                    })
                                    .child(
                                        "Off by default. Bypasses confirmation prompts on configured [agents.*] profiles that define skip_permissions_flag.",
                                    ),
                            ),
                    )
                    .child(render_toggle_switch(
                        "settings-toggle-dangerously-skip-permissions",
                        enabled,
                        colors.status_attention,
                        colors.status_attention,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_dangerously_skip_permissions(cx);
                                });
                            }
                        }),
                    )),
            )
    }

    /// Renders the Keep Alive ("Caffeine") section toggling OwO Mux's macOS idle-sleep assertion and linking to System Monitor.
    fn render_keep_alive_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let enabled = snapshot.keep_alive_enabled;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("KEEP ALIVE", colors))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child("Keep Alive (Caffeine)"),
                                    )
                                    .child(
                                        div()
                                            .id("settings-open-system-monitor")
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(rgb(colors.border_subtle))
                                            .hover(|style| {
                                                style
                                                    .bg(rgb(colors.bg_surface_hover))
                                                    .border_color(rgb(colors.border_accent))
                                            })
                                            .text_xs()
                                            .text_color(rgb(colors.text_secondary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|view, _, _window, cx| {
                                                    cx.stop_propagation();
                                                    if let Some(cockpit) = view.cockpit.upgrade() {
                                                        cockpit.update(cx, |shell, cx| {
                                                            shell.open_system_monitor_headless(cx);
                                                        });
                                                    }
                                                }),
                                            )
                                            .child("System Monitor ⌘S"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(snapshot.keep_alive_headline),
                            ),
                    )
                    .child(render_toggle_switch(
                        "settings-toggle-keep-alive",
                        enabled,
                        colors.border_accent,
                        colors.accent_primary,
                        colors,
                        cx.listener(|view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.toggle_keep_alive_setting(cx);
                                });
                            }
                        }),
                    )),
            )
    }

    /// Renders the Developer section toggling Debug Mode (zero overhead when off, unlocks F3 HUD & benchmarks when on).
    fn render_debug_mode_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let enabled = snapshot.debug_mode;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("DEVELOPER", colors))
            .child(settings_card(colors).child(render_notification_toggle_row(
                "settings-toggle-debug-mode",
                "Debug Mode",
                "Unlock F3 performance HUD and in-app benchmarks (zero CPU or memory overhead when off)",
                enabled,
                colors,
                cx.listener(|view, _, _window, cx| {
                    cx.stop_propagation();
                    if let Some(cockpit) = view.cockpit.upgrade() {
                        cockpit.update(cx, |shell, cx| {
                            shell.toggle_debug_mode(cx);
                        });
                    }
                }),
            )))
    }

    /// Renders the Hosts section listing the local Host and configured remote SSH Hosts with inline add and remove controls.
    fn render_hosts_section(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let form_open = self.add_host_form.is_some();

        let mut host_rows = settings_card(colors);

        for (index, host) in snapshot.hosts.iter().enumerate() {
            if index > 0 {
                host_rows = host_rows.child(div().h_px().w_full().bg(rgb(colors.border_subtle)));
            }
            let status_text = match &host.connection_status {
                HostConnectionStatus::Local => "Local".to_string(),
                HostConnectionStatus::Connected => "Connected".to_string(),
                HostConnectionStatus::Connecting => "Connecting…".to_string(),
                HostConnectionStatus::Reconnecting { attempt, .. } => {
                    format!("Reconnecting ({attempt})…")
                }
                HostConnectionStatus::Disconnected => "Offline".to_string(),
            };
            let status_color = match &host.connection_status {
                HostConnectionStatus::Local => colors.text_secondary,
                HostConnectionStatus::Connected => colors.status_running,
                HostConnectionStatus::Connecting | HostConnectionStatus::Reconnecting { .. } => {
                    colors.status_attention
                }
                HostConnectionStatus::Disconnected => colors.text_muted,
            };

            let mut detail_parts = vec![format!("id: {}", host.id)];
            if let Some(alias) = &host.ssh_alias {
                detail_parts.push(format!("ssh {alias}"));
            }
            if let Some(session) = &host.tmux_session {
                detail_parts.push(format!("tmux: {session}"));
            }
            if let Some(cwd) = &host.default_working_directory {
                detail_parts.push(cwd.clone());
            }
            let detail_line = detail_parts.join(" · ");
            let remove_host_id = host.id.clone();

            host_rows = host_rows.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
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
                                    .flex_nowrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child(host.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(rgb(colors.border_subtle))
                                            .text_xs()
                                            .text_color(rgb(status_color))
                                            .child(status_text),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(detail_line),
                            ),
                    )
                    .when(!host.is_local, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!(
                                    "settings-remove-host-{}",
                                    remove_host_id.as_str()
                                )))
                                .flex_shrink_0()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.status_error))
                                })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.status_error))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _window, cx| {
                                        cx.stop_propagation();
                                        view.remove_remote_host(remove_host_id.clone(), cx);
                                    }),
                                )
                                .child("Remove"),
                        )
                    }),
            );
        }

        let mut section = div()
            .w_full()
            .min_w_0()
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
                    .gap_2()
                    .child(section_heading("HOSTS", colors))
                    .child(
                        div()
                            .id("settings-add-remote-host-toggle")
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(colors.border_accent))
                            .bg(rgb(colors.bg_surface))
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    cx.stop_propagation();
                                    if view.add_host_form.is_some() {
                                        view.add_host_form = None;
                                    } else {
                                        view.clear_all_inline_editors();
                                        view.add_host_form = Some(AddRemoteHostFormState::new());
                                        view.focus_handle.focus(window);
                                    }
                                    view.host_action_error = None;
                                    cx.notify();
                                }),
                            )
                            .child(if form_open {
                                "Cancel"
                            } else {
                                "+ Add Remote Host"
                            }),
                    ),
            )
            .child(host_rows);

        if let Some(error) = &self.host_action_error {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_error))
                    .text_xs()
                    .text_color(rgb(colors.status_error))
                    .child(error.clone()),
            );
        }

        if let Some(form) = &self.add_host_form {
            let mut form_fields = div().w_full().min_w_0().flex().flex_col().gap_2();
            for field in AddRemoteHostField::ALL {
                let is_focused = form.active_field() == field;
                let value = form.field_value(field);
                let display_value = if value.is_empty() {
                    field.placeholder().to_string()
                } else {
                    value.to_string()
                };
                form_fields = form_fields.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_secondary))
                                .child(field.label()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "settings-host-field-{}",
                                    field.slug()
                                )))
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .cursor_text()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(if is_focused {
                                    rgb(colors.border_accent)
                                } else {
                                    rgb(colors.border_subtle)
                                })
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.toast_color_editor = None;
                                        view.terminal_tab.clear_editors();
                                        if let Some(active_form) = view.add_host_form.as_mut() {
                                            active_form.set_active_field(field);
                                        }
                                        view.focus_handle.focus(window);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(if value.is_empty() {
                                            rgb(colors.text_muted)
                                        } else {
                                            rgb(colors.text_primary)
                                        })
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(display_value),
                                )
                                .when(is_focused, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .ml_0p5()
                                            .w(px(1.5))
                                            .h(px(12.0))
                                            .bg(rgb(colors.border_accent)),
                                    )
                                }),
                        ),
                );
            }

            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_accent))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(form_fields)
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
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(
                                        "Saved to ~/.config/owo/mux.toml · Tab to switch fields",
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id("settings-host-form-cancel")
                                            .whitespace_nowrap()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(rgb(colors.border_subtle))
                                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                            .text_xs()
                                            .text_color(rgb(colors.text_secondary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|view, _, _window, cx| {
                                                    cx.stop_propagation();
                                                    view.add_host_form = None;
                                                    view.host_action_error = None;
                                                    cx.notify();
                                                }),
                                            )
                                            .child("Cancel"),
                                    )
                                    .child(
                                        div()
                                            .id("settings-host-form-submit")
                                            .whitespace_nowrap()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .bg(rgb(colors.accent_primary))
                                            .border_1()
                                            .border_color(rgb(colors.border_accent))
                                            .hover(|style| style.bg(rgb(colors.bg_surface_active)))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|view, _, _window, cx| {
                                                    cx.stop_propagation();
                                                    view.submit_add_remote_host(cx);
                                                }),
                                            )
                                            .child("Add Host"),
                                    ),
                            ),
                    ),
            );
        }

        section
    }

    /// Renders the fixed top 5-tab segmented bar (`Appearance | Terminal | Workspace | Alerts & Power | Agents & Hosts`).
    fn render_tab_bar(&self, colors: ThemeColors, cx: &mut Context<Self>) -> impl IntoElement {
        let mut strip = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));

        for tab in SettingsTab::ALL {
            let is_active = self.active_tab == tab;
            strip = strip.child(
                div()
                    .id(settings_tab_button_id(tab))
                    .flex_auto()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .whitespace_nowrap()
                    .px_2()
                    .py_1p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .bg(if is_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .when(!is_active, |el| {
                        el.hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .text_color(rgb(colors.text_primary))
                        })
                    })
                    .text_xs()
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_active {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_secondary)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            view.set_active_tab(tab, cx);
                        }),
                    )
                    .child(tab.label()),
            );
        }

        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(colors.border_subtle))
            .bg(rgb(colors.bg_panel))
            .child(strip)
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.own_window_id.is_none()
            && let Some(id) = macos_window::cg_window_id_from_window(window)
        {
            self.own_window_id = Some(id);
            self.settings_window_id.set(Some(id));
        }
        let Some(cockpit) = self.cockpit.upgrade() else {
            return div().size_full().into_any_element();
        };
        if self.active_tab == SettingsTab::Terminal {
            self.ensure_installed_fonts_loaded(window);
        }
        let snapshot = cockpit.read(cx).settings_snapshot();
        self.last_snapshot = snapshot.clone();
        let colors = snapshot.theme_colors;
        let now_ms = self.elapsed_ms();
        let ambient_preview = if self.active_tab == SettingsTab::Appearance {
            let display = resolve_settings_ambient_preview_display(
                snapshot.ambient_preset,
                snapshot.custom_ambient_id.as_deref(),
                self.hovered_ambient_preview.as_ref(),
                &snapshot.custom_ambients,
            );
            let cockpit_ref = cockpit.read(cx);
            let custom_spec = display
                .effective_custom_id
                .and_then(|id| cockpit_ref.custom_ambient_spec(id));
            let label = display.label.to_string();
            let is_previewing = display.is_previewing;
            let frame = self
                .ambient_preview_cache
                .resolve_frame(display.effective_preset, custom_spec);
            if frame.is_some() {
                self.ambient_preview_cache.mark_presented();
            }
            Some((label, is_previewing, frame))
        } else {
            None
        };
        for retired in self.ambient_preview_cache.drain_droppable() {
            cx.drop_image(retired, Some(window));
        }
        for evicted in self.sprites.drain_droppable_custom_images() {
            cx.drop_image(evicted, Some(window));
        }

        let active_tab = self.active_tab;
        let mut body = div()
            .id(SharedString::from(format!(
                "owo-mux-settings-body-{}",
                active_tab.slug()
            )))
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4();

        match active_tab {
            SettingsTab::Appearance => {
                body = body
                    .child(self.render_theme_section(&snapshot, cx))
                    .child(self.render_icon_pack_section(&snapshot, now_ms, cx));
                if let Some((label, is_previewing, frame)) = ambient_preview {
                    body = body.child(self.render_ambient_bar_section(
                        &snapshot,
                        &label,
                        is_previewing,
                        frame,
                        cx,
                    ));
                }
            }
            SettingsTab::Terminal => {
                body = body.child(self.render_terminal_tab_cards(&snapshot, cx));
            }
            SettingsTab::Workspace => {
                body = body
                    .child(self.render_interface_section(&snapshot, cx))
                    .child(self.render_status_bar_section(&snapshot, cx))
                    .child(self.render_context_tiles_and_apps_section(&snapshot, cx));
            }
            SettingsTab::Alerts => {
                body = body
                    .child(self.render_notifications_section(&snapshot, cx))
                    .child(self.render_keep_alive_section(&snapshot, cx))
                    .child(self.render_debug_mode_section(&snapshot, cx));
            }
            SettingsTab::Hosts => {
                body = body
                    .child(self.render_agents_section(&snapshot, cx))
                    .child(self.render_hosts_section(&snapshot, cx));
            }
        }

        div()
            .id("owo-mux-settings-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgb(colors.bg_window))
            .text_color(rgb(colors.text_primary))
            .child(self.render_tab_bar(colors, cx))
            .when(active_tab == SettingsTab::Terminal, |el| {
                el.child(self.render_terminal_tab_pinned_header(&snapshot, cx))
            })
            .child(body)
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors.border_subtle))
                    .bg(rgb(colors.bg_panel))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Saved automatically")
                    .child("⌘1–5 switch tabs · Esc or ⌘W to close"),
            )
            .into_any_element()
    }
}

/// Renders a bounded Settings surface card container that prevents child text or controls from overflowing card borders.
pub(crate) fn settings_card(colors: ThemeColors) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded_lg()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
}

/// Renders a wrapping left-hand title and subtitle column (`flex_1().min_w_0()`) inside a horizontal Settings row.
pub(crate) fn settings_row_label_column(
    title: &'static str,
    subtitle: impl Into<SharedString>,
    title_color: u32,
    colors: ThemeColors,
) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(title_color))
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(subtitle.into()),
        )
}

/// Renders a consistent horizontal toggle row inside Settings cards (`RULE-027`).
pub(crate) fn render_notification_toggle_row(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    enabled: bool,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2p5()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(settings_row_label_column(
            title,
            subtitle,
            colors.text_primary,
            colors,
        ))
        .child(render_toggle_switch(
            id,
            enabled,
            colors.border_accent,
            colors.accent_primary,
            colors,
            on_click,
        ))
}

/// Renders one segment pill for the `Auto-dismiss | Click to dismiss` toggle (`RULE-027`).
fn render_dismiss_mode_pill(
    id: &'static str,
    label: &'static str,
    selected: bool,
    auto_dismiss_value: bool,
    colors: ThemeColors,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_window)
        })
        .when(!selected, |el| {
            el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        })
        .text_xs()
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if selected {
            rgb(colors.text_primary)
        } else {
            rgb(colors.text_secondary)
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                if let Some(cockpit) = view.cockpit.upgrade() {
                    cockpit.update(cx, |shell, cx| {
                        shell.set_toast_auto_dismiss(auto_dismiss_value, cx);
                    });
                }
            }),
        )
        .child(label)
}

/// Renders a shared 38×20 rounded toggle switch control with circular thumb inside Settings rows (`RULE-027`).
fn render_toggle_switch(
    id: &'static str,
    enabled: bool,
    active_border: u32,
    active_bg: u32,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .w(px(SETTINGS_TOGGLE_TRACK_WIDTH_PX))
        .h(px(SETTINGS_TOGGLE_TRACK_HEIGHT_PX))
        .px_0p5()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if enabled {
            rgb(active_border)
        } else {
            rgb(colors.border_subtle)
        })
        .bg(if enabled {
            rgb(active_bg)
        } else {
            rgb(colors.bg_window)
        })
        .flex()
        .items_center()
        .when(enabled, |el| el.justify_end())
        .when(!enabled, |el| el.justify_start())
        .on_mouse_down(MouseButton::Left, on_click)
        .child(
            div()
                .size(px(SETTINGS_TOGGLE_KNOB_PX))
                .rounded_full()
                .bg(rgb(colors.text_primary)),
        )
}

/// Renders a consistent uppercase muted section heading inside the Settings window (`RULE-027`).
pub(crate) fn section_heading(title: &'static str, colors: ThemeColors) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(colors.text_muted))
        .child(title)
}

/// Renders one miniature accent dot inside a Theme preset preview swatch (`RULE-027`).
fn swatch_dot(color_rgb: u32) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .size(px(SETTINGS_THEME_SWATCH_DOT_PX))
        .rounded_full()
        .bg(rgb(color_rgb))
}

#[cfg(test)]
mod tests {
    use gpui::{Overflow, Styled, px, relative};
    use owo_mux_core::{ThemeColors, ThemePreset};

    use super::{
        render_notification_toggle_row, render_toggle_switch, settings_card,
        settings_row_label_column,
    };

    #[test]
    fn settings_card_row_label_column_and_toggle_switch_enforce_wrapping_and_bounds_styles() {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);

        let mut card = settings_card(colors);
        let card_style = card.style();
        assert_eq!(card_style.size.width, Some(relative(1.0).into()));
        assert_eq!(card_style.min_size.width, Some(px(0.0).into()));
        assert_eq!(card_style.overflow.x, Some(Overflow::Hidden));
        assert_eq!(card_style.overflow.y, Some(Overflow::Hidden));

        let mut label_col = settings_row_label_column(
            "Show Bottom Status Bar",
            "Compact 22 px terminal bar for context fill, plan quota, pace, and Keep Alive",
            colors.text_primary,
            colors,
        );
        let label_style = label_col.style();
        assert_eq!(label_style.flex_grow, Some(1.0));
        assert_eq!(label_style.flex_shrink, Some(1.0));
        assert_eq!(label_style.min_size.width, Some(px(0.0).into()));

        let mut row = render_notification_toggle_row(
            "settings-status-bar-visible",
            "Show Bottom Status Bar",
            "Compact 22 px terminal bar for context fill, plan quota, pace, and Keep Alive",
            true,
            colors,
            |_, _, _| {},
        );
        let row_style = row.style();
        assert_eq!(row_style.size.width, Some(relative(1.0).into()));
        assert_eq!(row_style.min_size.width, Some(px(0.0).into()));

        let mut switch = render_toggle_switch(
            "settings-status-bar-visible",
            true,
            colors.border_accent,
            colors.accent_primary,
            colors,
            |_, _, _| {},
        );
        assert_eq!(switch.style().flex_shrink, Some(0.0));
    }
}
