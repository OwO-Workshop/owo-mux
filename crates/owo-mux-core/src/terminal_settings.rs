use std::collections::BTreeMap;

use crate::json::JsonValue;
use crate::settings::{
    DEFAULT_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_FONT_SIZE_PX,
    SettingsPersistenceError, clamp_terminal_font_size_px,
};
use crate::theme::{ThemeColors, format_hex_rgb_color, parse_hex_rgb_color};

/// Number of standard ANSI colors (0..=15) in a terminal palette.
pub const ANSI_PALETTE_LEN: usize = 16;
/// Total number of indexed colors (0..=255) in an xterm-256 / Ghostty terminal palette.
pub const FULL_PALETTE_LEN: usize = 256;
/// Default monospace font family used by the terminal renderer (`0xProto`, bundled OFL-1.1).
pub const DEFAULT_TERMINAL_FONT_FAMILY: &str = "0xProto";
/// Maximum character length accepted for `TerminalSettings::font_family`.
pub const MAX_TERMINAL_FONT_FAMILY_CHARS: usize = 128;
/// Default terminal line-height percentage (`146%` maps `13 px` to `19 px`).
pub const DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 146;
/// Minimum allowed terminal line-height percentage.
pub const MIN_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 100;
/// Maximum allowed terminal line-height percentage.
pub const MAX_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 200;
/// Default additive pixel adjustment applied to terminal cell height (`0 px`).
pub const DEFAULT_CELL_HEIGHT_ADJUST_PX: i16 = 0;
/// Minimum allowed additive pixel adjustment applied to terminal cell height (`-32 px`).
pub const MIN_CELL_HEIGHT_ADJUST_PX: i16 = -32;
/// Maximum allowed additive pixel adjustment applied to terminal cell height (`+32 px`).
pub const MAX_CELL_HEIGHT_ADJUST_PX: i16 = 32;
/// Maximum number of OpenType font feature overrides stored in `TerminalSettings::font_features`.
pub const MAX_TERMINAL_FONT_FEATURES: usize = 32;
/// Default minimum contrast ratio in tenths (`10` = `1.0`, disabled).
pub const DEFAULT_MINIMUM_CONTRAST_TENTHS: u16 = 10;
/// Minimum allowed contrast ratio in tenths (`10` = `1.0`).
pub const MIN_MINIMUM_CONTRAST_TENTHS: u16 = 10;
/// Maximum allowed contrast ratio in tenths (`210` = `21.0`, pure black/white WCAG ceiling).
pub const MAX_MINIMUM_CONTRAST_TENTHS: u16 = 210;
/// Default terminal cursor opacity percentage (`65%`).
pub const DEFAULT_CURSOR_OPACITY_PERCENT: u8 = 65;
/// Minimum allowed terminal cursor opacity percentage (`10%`).
pub const MIN_CURSOR_OPACITY_PERCENT: u8 = 10;
/// Maximum allowed terminal cursor opacity percentage (`100%`).
pub const MAX_CURSOR_OPACITY_PERCENT: u8 = 100;
/// Default horizontal inner terminal canvas padding in logical pixels.
pub const DEFAULT_TERMINAL_PADDING_X_PX: u16 = 10;
/// Default vertical inner terminal canvas padding in logical pixels.
pub const DEFAULT_TERMINAL_PADDING_Y_PX: u16 = 10;
/// Minimum allowed horizontal or vertical terminal canvas padding in logical pixels.
pub const MIN_TERMINAL_PADDING_PX: u16 = 0;
/// Maximum allowed horizontal or vertical terminal canvas padding in logical pixels.
pub const MAX_TERMINAL_PADDING_PX: u16 = 48;
/// Default per-terminal scrollback memory cap in bytes (10 MiB, matching Ghostty).
pub const DEFAULT_SCROLLBACK_LIMIT_BYTES: usize = 10_485_760;
/// Maximum allowed per-terminal scrollback memory cap in bytes (100 MiB).
pub const MAX_SCROLLBACK_LIMIT_BYTES: usize = 104_857_600;
/// Default mouse wheel scroll line multiplier.
pub const DEFAULT_MOUSE_SCROLL_MULTIPLIER: u8 = 3;
/// Minimum allowed mouse wheel scroll line multiplier.
pub const MIN_MOUSE_SCROLL_MULTIPLIER: u8 = 1;
/// Maximum allowed mouse wheel scroll line multiplier.
pub const MAX_MOUSE_SCROLL_MULTIPLIER: u8 = 10;
/// Minimum extra vertical leading in logical pixels above any terminal font size.
const MIN_TERMINAL_LINE_LEAD_PX: f32 = 2.0;

/// Known JSON field keys accepted inside a `terminal` settings object.
const KNOWN_TERMINAL_SETTINGS_KEYS: [&str; 29] = [
    "font_family",
    "font_size_px",
    "line_height_percent",
    "cell_height_adjust_px",
    "font_ligatures",
    "font_features",
    "ansi_palette_preset",
    "ansi_palette_overrides",
    "background_color",
    "foreground_color",
    "selection_background",
    "selection_foreground",
    "bold_is_bright",
    "minimum_contrast_tenths",
    "cursor_style",
    "cursor_blink",
    "cursor_opacity_percent",
    "cursor_color",
    "cursor_text_color",
    "padding_x_px",
    "padding_y_px",
    "scrollback_limit_bytes",
    "mouse_scroll_multiplier",
    "copy_on_select",
    "macos_option_as_alt",
    "mouse_hide_while_typing",
    "clipboard_write_policy",
    "clipboard_paste_protection",
    "predictive_echo",
];

/// OwO Mux Settings tabs; the slug is the `mux` webview Session route (`#/<slug>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsTab {
    #[default]
    Appearance,
    Terminal,
    Workspace,
    Alerts,
    Hosts,
}

impl SettingsTab {
    /// Canonical ordered list of all Settings tabs.
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Terminal,
        Self::Workspace,
        Self::Alerts,
        Self::Hosts,
    ];

    /// Stable lowercase wire identifier used by CLI and MCP navigation commands.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Terminal => "terminal",
            Self::Workspace => "workspace",
            Self::Alerts => "alerts",
            Self::Hosts => "hosts",
        }
    }

    /// Human-readable tab label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Terminal => "Terminal",
            Self::Workspace => "Workspace",
            Self::Alerts => "Alerts & Power",
            Self::Hosts => "Agents & Hosts",
        }
    }

    /// Parses a case-insensitive Settings tab name accepting hyphen, underscore, or space separators.
    pub fn parse(raw: &str) -> Result<Self, SettingsPersistenceError> {
        let normalized = raw
            .trim()
            .to_ascii_lowercase()
            .replace('&', "and")
            .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        match normalized.as_str() {
            "appearance" => Ok(Self::Appearance),
            "terminal" => Ok(Self::Terminal),
            "workspace" => Ok(Self::Workspace),
            "alerts" | "alerts-power" | "alerts-and-power" | "notifications" => Ok(Self::Alerts),
            "hosts" | "agents" | "agents-hosts" | "agents-and-hosts" => Ok(Self::Hosts),
            _ => Err(SettingsPersistenceError::Parse(format!(
                "unknown settings tab `{raw}` (expected appearance, terminal, workspace, alerts, or hosts)"
            ))),
        }
    }
}

/// Visual geometry of the rendered terminal cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminalCursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
    BlockHollow,
}

impl TerminalCursorStyle {
    /// Canonical ordered list of all supported terminal cursor styles.
    pub const ALL: [Self; 4] = [Self::Block, Self::Bar, Self::Underline, Self::BlockHollow];

    /// Stable lowercase wire identifier persisted in `settings.json` and Ghostty config.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Bar => "bar",
            Self::Underline => "underline",
            Self::BlockHollow => "block_hollow",
        }
    }

    /// Human-readable display label rendered in Settings controls.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Block => "Block",
            Self::Bar => "Bar",
            Self::Underline => "Underline",
            Self::BlockHollow => "Hollow Block",
        }
    }

    /// Parses a case-insensitive cursor style name (`block`, `bar`, `underline`, `block_hollow`).
    pub fn parse(raw: &str) -> Result<Self, SettingsPersistenceError> {
        let normalized = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match normalized.as_str() {
            "block" => Ok(Self::Block),
            "bar" | "beam" | "ibeam" => Ok(Self::Bar),
            "underline" => Ok(Self::Underline),
            "block_hollow" | "hollow" | "hollow_block" => Ok(Self::BlockHollow),
            _ => Err(SettingsPersistenceError::Parse(format!(
                "unknown cursor_style `{raw}` (expected block, bar, underline, or block_hollow)"
            ))),
        }
    }
}

/// Policy controlling whether terminal programs may write to the system clipboard via OSC 52.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminalClipboardWritePolicy {
    #[default]
    Allow,
    Deny,
}

impl TerminalClipboardWritePolicy {
    /// Canonical ordered list of all clipboard write policies.
    pub const ALL: [Self; 2] = [Self::Allow, Self::Deny];

    /// Stable lowercase wire identifier persisted in `settings.json`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    /// Human-readable display label rendered in Settings controls.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Deny => "Deny",
        }
    }

    /// Parses a case-insensitive clipboard write policy (`allow` or `deny`).
    pub fn parse(raw: &str) -> Result<Self, SettingsPersistenceError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            _ => Err(SettingsPersistenceError::Parse(format!(
                "unknown clipboard_write_policy `{raw}` (expected allow or deny)"
            ))),
        }
    }
}

/// Complete color definition for a built-in Ghostty-compatible 16-color terminal scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalPaletteSpec {
    pub slug: &'static str,
    pub label: &'static str,
    pub is_light: bool,
    pub background: u32,
    pub foreground: u32,
    pub cursor: u32,
    pub selection_bg: u32,
    pub selection_fg: Option<u32>,
    pub ansi: [u32; ANSI_PALETTE_LEN],
}

/// Curated Ghostty-compatible ANSI-16 terminal color scheme presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminalPalettePreset {
    #[default]
    ThemeDefault,
    GhosttyDefault,
    CatppuccinMocha,
    TokyoNight,
    GruvboxDark,
    Nord,
    Dracula,
    OneDark,
    RosePine,
    SolarizedDark,
    SolarizedLight,
}

impl TerminalPalettePreset {
    /// Canonical ordered list of all 11 built-in 16-color terminal palette presets.
    pub const ALL: [Self; 11] = [
        Self::ThemeDefault,
        Self::GhosttyDefault,
        Self::CatppuccinMocha,
        Self::TokyoNight,
        Self::GruvboxDark,
        Self::Nord,
        Self::Dracula,
        Self::OneDark,
        Self::RosePine,
        Self::SolarizedDark,
        Self::SolarizedLight,
    ];

    /// Stable lowercase wire identifier persisted in `settings.json` and MCP responses.
    pub const fn slug(self) -> &'static str {
        self.spec().slug
    }

    /// Human-readable display label rendered in Settings swatches and `list_terminal_themes`.
    pub const fn label(self) -> &'static str {
        self.spec().label
    }

    /// Returns `true` when this built-in palette uses a light canvas background.
    pub const fn is_light(self) -> bool {
        self.spec().is_light
    }

    /// Returns the full 16-color ANSI palette and default surface colors for this preset.
    pub const fn spec(self) -> TerminalPaletteSpec {
        match self {
            Self::ThemeDefault => TerminalPaletteSpec {
                slug: "theme_default",
                label: "Theme Default",
                is_light: false,
                background: 0x101113,
                foreground: 0xECEAE4,
                cursor: 0x8DB4FF,
                selection_bg: 0x264F78,
                selection_fg: None,
                ansi: [
                    0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6,
                    0x666666, 0xD54E53, 0xB9CA4A, 0xE7C547, 0x7AA6DA, 0xC397D8, 0x70C0B1, 0xEAEAEA,
                ],
            },
            Self::GhosttyDefault => TerminalPaletteSpec {
                slug: "ghostty_default",
                label: "Ghostty Default",
                is_light: false,
                background: 0x282C34,
                foreground: 0xFFFFFF,
                cursor: 0xFFFFFF,
                selection_bg: 0x3E4451,
                selection_fg: None,
                ansi: [
                    0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6,
                    0x666666, 0xD54E53, 0xB9CA4A, 0xE7C547, 0x7AA6DA, 0xC397D8, 0x70C0B1, 0xEAEAEA,
                ],
            },
            Self::CatppuccinMocha => TerminalPaletteSpec {
                slug: "catppuccin_mocha",
                label: "Catppuccin Mocha",
                is_light: false,
                background: 0x1E1E2E,
                foreground: 0xCDD6F4,
                cursor: 0xF5E0DC,
                selection_bg: 0x585B70,
                selection_fg: Some(0xCDD6F4),
                ansi: [
                    0x45475A, 0xF38BA8, 0xA6E3A1, 0xF9E2AF, 0x89B4FA, 0xF5C2E7, 0x94E2D5, 0xA6ADC8,
                    0x585B70, 0xF37799, 0x89D88B, 0xEBD391, 0x74A8FC, 0xF2AEDE, 0x6BD7CA, 0xBAC2DE,
                ],
            },
            Self::TokyoNight => TerminalPaletteSpec {
                slug: "tokyo_night",
                label: "Tokyo Night",
                is_light: false,
                background: 0x1A1B26,
                foreground: 0xC0CAF5,
                cursor: 0xC0CAF5,
                selection_bg: 0x283457,
                selection_fg: Some(0xC0CAF5),
                ansi: [
                    0x15161E, 0xF7768E, 0x9ECE6A, 0xE0AF68, 0x7AA2F7, 0xBB9AF7, 0x7DCFFF, 0xA9B1D6,
                    0x414868, 0xF7768E, 0x9ECE6A, 0xE0AF68, 0x7AA2F7, 0xBB9AF7, 0x7DCFFF, 0xC0CAF5,
                ],
            },
            Self::GruvboxDark => TerminalPaletteSpec {
                slug: "gruvbox_dark",
                label: "Gruvbox Dark",
                is_light: false,
                background: 0x282828,
                foreground: 0xEBDBB2,
                cursor: 0xEBDBB2,
                selection_bg: 0x665C54,
                selection_fg: Some(0xEBDBB2),
                ansi: [
                    0x282828, 0xCC241D, 0x98971A, 0xD79921, 0x458588, 0xB16286, 0x689D6A, 0xA89984,
                    0x928374, 0xFB4934, 0xB8BB26, 0xFABD2F, 0x83A598, 0xD3869B, 0x8EC07C, 0xEBDBB2,
                ],
            },
            Self::Nord => TerminalPaletteSpec {
                slug: "nord",
                label: "Nord",
                is_light: false,
                background: 0x2E3440,
                foreground: 0xD8DEE9,
                cursor: 0xD8DEE9,
                selection_bg: 0x4C566A,
                selection_fg: Some(0xECEFF4),
                ansi: [
                    0x3B4252, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x88C0D0, 0xE5E9F0,
                    0x4C566A, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x8FBCBB, 0xECEFF4,
                ],
            },
            Self::Dracula => TerminalPaletteSpec {
                slug: "dracula",
                label: "Dracula",
                is_light: false,
                background: 0x282A36,
                foreground: 0xF8F8F2,
                cursor: 0xF8F8F2,
                selection_bg: 0x44475A,
                selection_fg: Some(0xF8F8F2),
                ansi: [
                    0x21222C, 0xFF5555, 0x50FA7B, 0xF1FA8C, 0xBD93F9, 0xFF79C6, 0x8BE9FD, 0xF8F8F2,
                    0x6272A4, 0xFF6E6E, 0x69FF94, 0xFFFFA5, 0xD6ACFF, 0xFF92DF, 0xA4FFFF, 0xFFFFFF,
                ],
            },
            Self::OneDark => TerminalPaletteSpec {
                slug: "one_dark",
                label: "One Dark",
                is_light: false,
                background: 0x282C34,
                foreground: 0xABB2BF,
                cursor: 0x528BFF,
                selection_bg: 0x3E4451,
                selection_fg: Some(0xABB2BF),
                ansi: [
                    0x282C34, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xABB2BF,
                    0x5C6370, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xFFFFFF,
                ],
            },
            Self::RosePine => TerminalPaletteSpec {
                slug: "rose_pine",
                label: "Rosé Pine",
                is_light: false,
                background: 0x191724,
                foreground: 0xE0DEF4,
                cursor: 0x524F67,
                selection_bg: 0x403D52,
                selection_fg: Some(0xE0DEF4),
                ansi: [
                    0x26233A, 0xEB6F92, 0x31748F, 0xF6C177, 0x9CCFD8, 0xC4A7E7, 0xEBBCBA, 0xE0DEF4,
                    0x6E6A86, 0xEB6F92, 0x31748F, 0xF6C177, 0x9CCFD8, 0xC4A7E7, 0xEBBCBA, 0xE0DEF4,
                ],
            },
            Self::SolarizedDark => TerminalPaletteSpec {
                slug: "solarized_dark",
                label: "Solarized Dark",
                is_light: false,
                background: 0x002B36,
                foreground: 0x839496,
                cursor: 0x93A1A1,
                selection_bg: 0x073642,
                selection_fg: Some(0x93A1A1),
                ansi: [
                    0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
                    0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
                ],
            },
            Self::SolarizedLight => TerminalPaletteSpec {
                slug: "solarized_light",
                label: "Solarized Light",
                is_light: true,
                background: 0xFDF6E3,
                foreground: 0x657B83,
                cursor: 0x586E75,
                selection_bg: 0xEEE8D5,
                selection_fg: Some(0x586E75),
                ansi: [
                    0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
                    0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
                ],
            },
        }
    }

    /// Returns the 16-color ANSI palette array for this preset.
    pub const fn ansi_colors(self) -> [u32; ANSI_PALETTE_LEN] {
        self.spec().ansi
    }

    /// Parses a case-insensitive terminal palette preset name accepting Ghostty theme names and wire slugs.
    pub fn parse(raw: &str) -> Result<Self, SettingsPersistenceError> {
        let normalized = raw
            .trim()
            .to_lowercase()
            .replace('é', "e")
            .replace(['-', ' '], "_");
        match normalized.as_str() {
            "theme_default" | "default" | "theme" => Ok(Self::ThemeDefault),
            "ghostty_default" | "ghostty" => Ok(Self::GhosttyDefault),
            "catppuccin_mocha" | "catppuccin" => Ok(Self::CatppuccinMocha),
            "tokyo_night" | "tokyonight" | "tokyo_night_dark" => Ok(Self::TokyoNight),
            "gruvbox_dark" | "gruvbox" | "gruvboxdark" => Ok(Self::GruvboxDark),
            "nord" => Ok(Self::Nord),
            "dracula" => Ok(Self::Dracula),
            "one_dark" | "onedark" | "atom_one_dark" => Ok(Self::OneDark),
            "rose_pine" | "rosepine" => Ok(Self::RosePine),
            "solarized_dark" | "solarized_dark_higher_contrast" | "builtin_solarized_dark" => {
                Ok(Self::SolarizedDark)
            }
            "solarized_light" | "builtin_solarized_light" => Ok(Self::SolarizedLight),
            _ => Err(SettingsPersistenceError::Parse(format!(
                "unknown ansi_palette_preset `{raw}`"
            ))),
        }
    }
}

/// Clamps `percent` into `[MIN_TERMINAL_LINE_HEIGHT_PERCENT, MAX_TERMINAL_LINE_HEIGHT_PERCENT]`.
pub const fn clamp_line_height_percent(percent: u16) -> u16 {
    if percent < MIN_TERMINAL_LINE_HEIGHT_PERCENT {
        MIN_TERMINAL_LINE_HEIGHT_PERCENT
    } else if percent > MAX_TERMINAL_LINE_HEIGHT_PERCENT {
        MAX_TERMINAL_LINE_HEIGHT_PERCENT
    } else {
        percent
    }
}

/// Clamps `px` into `[MIN_CELL_HEIGHT_ADJUST_PX, MAX_CELL_HEIGHT_ADJUST_PX]`.
pub const fn clamp_cell_height_adjust_px(px: i16) -> i16 {
    if px < MIN_CELL_HEIGHT_ADJUST_PX {
        MIN_CELL_HEIGHT_ADJUST_PX
    } else if px > MAX_CELL_HEIGHT_ADJUST_PX {
        MAX_CELL_HEIGHT_ADJUST_PX
    } else {
        px
    }
}

/// Clamps `tenths` into `[MIN_MINIMUM_CONTRAST_TENTHS, MAX_MINIMUM_CONTRAST_TENTHS]` (`1.0..=21.0`).
pub const fn clamp_minimum_contrast_tenths(tenths: u16) -> u16 {
    if tenths < MIN_MINIMUM_CONTRAST_TENTHS {
        MIN_MINIMUM_CONTRAST_TENTHS
    } else if tenths > MAX_MINIMUM_CONTRAST_TENTHS {
        MAX_MINIMUM_CONTRAST_TENTHS
    } else {
        tenths
    }
}

/// Clamps `percent` into `[MIN_CURSOR_OPACITY_PERCENT, MAX_CURSOR_OPACITY_PERCENT]` (`10..=100`).
pub const fn clamp_cursor_opacity_percent(percent: u8) -> u8 {
    if percent < MIN_CURSOR_OPACITY_PERCENT {
        MIN_CURSOR_OPACITY_PERCENT
    } else if percent > MAX_CURSOR_OPACITY_PERCENT {
        MAX_CURSOR_OPACITY_PERCENT
    } else {
        percent
    }
}

/// Clamps horizontal or vertical terminal canvas padding into `0..=48` logical pixels.
pub const fn clamp_terminal_padding_px(px: u16) -> u16 {
    if px > MAX_TERMINAL_PADDING_PX {
        MAX_TERMINAL_PADDING_PX
    } else {
        px
    }
}

/// Clamps per-terminal scrollback memory cap into `0..=104_857_600` bytes.
pub const fn clamp_scrollback_limit_bytes(bytes: usize) -> usize {
    if bytes > MAX_SCROLLBACK_LIMIT_BYTES {
        MAX_SCROLLBACK_LIMIT_BYTES
    } else {
        bytes
    }
}

/// Clamps mouse wheel scroll multiplier into `1..=10`.
pub const fn clamp_mouse_scroll_multiplier(multiplier: u8) -> u8 {
    if multiplier < MIN_MOUSE_SCROLL_MULTIPLIER {
        MIN_MOUSE_SCROLL_MULTIPLIER
    } else if multiplier > MAX_MOUSE_SCROLL_MULTIPLIER {
        MAX_MOUSE_SCROLL_MULTIPLIER
    } else {
        multiplier
    }
}

/// Returns `true` when a 24-bit sRGB color (`0xRRGGBB`) has perceptual brightness above 50%.
pub const fn is_rgb_light(rgb: u32) -> bool {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (299 * r + 587 * g + 114 * b) > 127_500
}

/// Validates a terminal font family name (`1..=128` trimmed non-control characters).
pub fn validate_font_family(raw: &str) -> Result<String, SettingsPersistenceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SettingsPersistenceError::Parse(
            "`font_family` cannot be empty".into(),
        ));
    }
    if trimmed.chars().count() > MAX_TERMINAL_FONT_FAMILY_CHARS {
        return Err(SettingsPersistenceError::Parse(format!(
            "`font_family` exceeds {MAX_TERMINAL_FONT_FAMILY_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SettingsPersistenceError::Parse(
            "`font_family` cannot contain control characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Returns `true` when `tag` is a valid 4-byte printable ASCII OpenType feature tag (e.g. `"liga"`, `"ss01"`).
pub fn is_valid_opentype_feature_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    bytes.len() == 4 && bytes[0] != b' ' && bytes.iter().all(|byte| (0x20..=0x7E).contains(byte))
}

/// Parses a Ghostty/OpenType font feature specification (`+liga`, `-calt`, `ss01`, `cv02=3`).
pub fn parse_font_feature_spec(raw: &str) -> Result<(String, u32), SettingsPersistenceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SettingsPersistenceError::Parse(
            "font feature specification cannot be empty".into(),
        ));
    }
    if let Some((tag_raw, val_raw)) = trimmed.split_once('=') {
        let tag = tag_raw.trim();
        if !is_valid_opentype_feature_tag(tag) {
            return Err(SettingsPersistenceError::Parse(format!(
                "invalid OpenType feature tag `{tag}` (expected 4 printable ASCII bytes)"
            )));
        }
        let value = val_raw.trim().parse::<u32>().map_err(|_| {
            SettingsPersistenceError::Parse(format!(
                "invalid OpenType feature value `{val_raw}` for `{tag}`"
            ))
        })?;
        return Ok((tag.to_string(), value));
    }
    if let Some(tag_raw) = trimmed.strip_prefix('+') {
        let tag = tag_raw.trim();
        if !is_valid_opentype_feature_tag(tag) {
            return Err(SettingsPersistenceError::Parse(format!(
                "invalid OpenType feature tag `{tag}` (expected 4 printable ASCII bytes)"
            )));
        }
        return Ok((tag.to_string(), 1));
    }
    if let Some(tag_raw) = trimmed.strip_prefix('-') {
        let tag = tag_raw.trim();
        if !is_valid_opentype_feature_tag(tag) {
            return Err(SettingsPersistenceError::Parse(format!(
                "invalid OpenType feature tag `{tag}` (expected 4 printable ASCII bytes)"
            )));
        }
        return Ok((tag.to_string(), 0));
    }
    if !is_valid_opentype_feature_tag(trimmed) {
        return Err(SettingsPersistenceError::Parse(format!(
            "invalid OpenType feature tag `{trimmed}` (expected 4 printable ASCII bytes)"
        )));
    }
    Ok((trimmed.to_string(), 1))
}

/// Filters invalid tags, deduplicates (last entry wins), and caps `features` at `MAX_TERMINAL_FONT_FEATURES`.
pub fn sanitize_font_features(features: &[(String, u32)]) -> Vec<(String, u32)> {
    let mut result: Vec<(String, u32)> = Vec::new();
    for (tag, value) in features {
        if !is_valid_opentype_feature_tag(tag) {
            continue;
        }
        if let Some(existing) = result
            .iter_mut()
            .find(|(existing_tag, _)| existing_tag == tag)
        {
            existing.1 = *value;
        } else if result.len() < MAX_TERMINAL_FONT_FEATURES {
            result.push((tag.clone(), *value));
        }
    }
    result
}

/// Complete Ghostty-compatible terminal typography, color scheme, cursor, layout, and input settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSettings {
    /// Monospace font family name (`1..=128` non-control chars, default `"0xProto"`).
    pub font_family: String,
    /// Terminal font size in logical pixels (`9..=28`, default `13`).
    pub font_size_px: u8,
    /// Line height as a percentage of `font_size_px` (`100..=200`, default `146`).
    pub line_height_percent: u16,
    /// Additive pixel adjustment applied to cell height (`-32..=32`, default `0`, preserved across zoom).
    pub cell_height_adjust_px: i16,
    /// Enables programming font ligatures (`false` by default to keep the ASCII glyph fast-path active).
    pub font_ligatures: bool,
    /// Explicit OpenType feature overrides (`(4-char tag, value)`), bounded to `MAX_TERMINAL_FONT_FEATURES`.
    pub font_features: Vec<(String, u32)>,
    /// Selected built-in 16-color ANSI palette preset.
    pub ansi_palette_preset: TerminalPalettePreset,
    /// Optional per-index (`0..=15`) `#RRGGBB` overrides layered on top of `ansi_palette_preset`.
    pub ansi_palette_overrides: [Option<u32>; ANSI_PALETTE_LEN],
    /// Optional per-index (`16..=255`) `#RRGGBB` overrides layered on top of the 256-color palette.
    pub extended_palette_overrides: BTreeMap<u8, u32>,
    /// Optional `#RRGGBB` terminal canvas background override.
    pub background_color: Option<u32>,
    /// Optional `#RRGGBB` default terminal foreground override.
    pub foreground_color: Option<u32>,
    /// Optional `#RRGGBB` text selection highlight background override.
    pub selection_background: Option<u32>,
    /// Optional `#RRGGBB` text selection highlight foreground override.
    pub selection_foreground: Option<u32>,
    /// When `true`, bold cells using ANSI colors `0..=7` promote to bright colors `8..=15`.
    pub bold_is_bright: bool,
    /// Minimum foreground/background contrast ratio in tenths (`10..=210` for `1.0..=21.0`, `10` = off).
    pub minimum_contrast_tenths: u16,
    /// Default cursor shape (`Block`, `Bar`, `Underline`, or `BlockHollow`).
    pub cursor_style: TerminalCursorStyle,
    /// Optional default cursor blink override (`None` defers to VT DECSET/DECSCUSR state).
    pub cursor_blink: Option<bool>,
    /// Cursor fill opacity percentage (`10..=100`, default `65`).
    pub cursor_opacity_percent: u8,
    /// Optional `#RRGGBB` cursor fill color override.
    pub cursor_color: Option<u32>,
    /// Optional `#RRGGBB` text color rendered beneath an opaque block cursor.
    pub cursor_text_color: Option<u32>,
    /// Horizontal inner terminal canvas padding in logical pixels (`0..=48`, default `10`).
    pub padding_x_px: u16,
    /// Vertical inner terminal canvas padding in logical pixels (`0..=48`, default `10`).
    pub padding_y_px: u16,
    /// Per-terminal scrollback buffer memory cap in bytes (`0..=104_857_600`, default `10_485_760`).
    pub scrollback_limit_bytes: usize,
    /// Scroll wheel line multiplier (`1..=10`, default `3`).
    pub mouse_scroll_multiplier: u8,
    /// When `true`, completing a mouse text selection automatically copies it to the clipboard.
    pub copy_on_select: bool,
    /// When `true`, macOS Option sends Meta/ESC chords instead of composed layout characters.
    pub macos_option_as_alt: bool,
    /// When `true`, hides the mouse pointer over the terminal while typing until the mouse moves.
    pub mouse_hide_while_typing: bool,
    /// Policy controlling whether OSC 52 clipboard writes from terminal programs are allowed.
    pub clipboard_write_policy: TerminalClipboardWritePolicy,
    /// When `true`, asks before pasting multi-line text the program has not opted into bracketed paste for (Ghostty `clipboard-paste-protection`).
    pub clipboard_paste_protection: bool,
    /// When `true`, draws typed characters dimmed before a slow remote pane echoes them (off by default).
    pub predictive_echo: bool,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_TERMINAL_FONT_FAMILY.to_string(),
            font_size_px: DEFAULT_TERMINAL_FONT_SIZE_PX,
            line_height_percent: DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT,
            cell_height_adjust_px: DEFAULT_CELL_HEIGHT_ADJUST_PX,
            font_ligatures: false,
            font_features: Vec::new(),
            ansi_palette_preset: TerminalPalettePreset::ThemeDefault,
            ansi_palette_overrides: [None; ANSI_PALETTE_LEN],
            extended_palette_overrides: BTreeMap::new(),
            background_color: None,
            foreground_color: None,
            selection_background: None,
            selection_foreground: None,
            bold_is_bright: false,
            minimum_contrast_tenths: DEFAULT_MINIMUM_CONTRAST_TENTHS,
            cursor_style: TerminalCursorStyle::Block,
            cursor_blink: None,
            cursor_opacity_percent: DEFAULT_CURSOR_OPACITY_PERCENT,
            cursor_color: None,
            cursor_text_color: None,
            padding_x_px: DEFAULT_TERMINAL_PADDING_X_PX,
            padding_y_px: DEFAULT_TERMINAL_PADDING_Y_PX,
            scrollback_limit_bytes: DEFAULT_SCROLLBACK_LIMIT_BYTES,
            mouse_scroll_multiplier: DEFAULT_MOUSE_SCROLL_MULTIPLIER,
            copy_on_select: false,
            macos_option_as_alt: true,
            mouse_hide_while_typing: false,
            clipboard_write_policy: TerminalClipboardWritePolicy::Allow,
            clipboard_paste_protection: true,
            predictive_echo: false,
        }
    }
}

/// Partial patch applied atomically onto `TerminalSettings` by UI controls, MCP updates, or Ghostty import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSettingsUpdate {
    pub font_family: Option<String>,
    pub font_size_px: Option<u8>,
    pub line_height_percent: Option<u16>,
    pub cell_height_adjust_px: Option<i16>,
    pub font_ligatures: Option<bool>,
    pub font_features: Option<Vec<(String, u32)>>,
    pub ansi_palette_preset: Option<TerminalPalettePreset>,
    /// When `true`, clears all `0..=255` palette overrides before applying slot-level updates below.
    pub clear_ansi_palette_overrides: bool,
    /// Per-slot updates for `0..=15` (`None` = unchanged, `Some(None)` = clear slot, `Some(Some(rgb))` = set slot).
    pub ansi_palette_overrides: [Option<Option<u32>>; ANSI_PALETTE_LEN],
    /// Per-slot updates for `16..=255` (`None` = clear slot, `Some(rgb)` = set slot).
    pub extended_palette_overrides: BTreeMap<u8, Option<u32>>,
    pub background_color: Option<Option<u32>>,
    pub foreground_color: Option<Option<u32>>,
    pub selection_background: Option<Option<u32>>,
    pub selection_foreground: Option<Option<u32>>,
    pub bold_is_bright: Option<bool>,
    pub minimum_contrast_tenths: Option<u16>,
    pub cursor_style: Option<TerminalCursorStyle>,
    pub cursor_blink: Option<Option<bool>>,
    pub cursor_opacity_percent: Option<u8>,
    pub cursor_color: Option<Option<u32>>,
    pub cursor_text_color: Option<Option<u32>>,
    pub padding_x_px: Option<u16>,
    pub padding_y_px: Option<u16>,
    pub scrollback_limit_bytes: Option<usize>,
    pub mouse_scroll_multiplier: Option<u8>,
    pub copy_on_select: Option<bool>,
    pub macos_option_as_alt: Option<bool>,
    pub mouse_hide_while_typing: Option<bool>,
    pub clipboard_write_policy: Option<TerminalClipboardWritePolicy>,
    pub clipboard_paste_protection: Option<bool>,
    pub predictive_echo: Option<bool>,
}

impl TerminalSettingsUpdate {
    /// Returns `true` when no fields are scheduled to change.
    pub fn is_empty(&self) -> bool {
        self.font_family.is_none()
            && self.font_size_px.is_none()
            && self.line_height_percent.is_none()
            && self.cell_height_adjust_px.is_none()
            && self.font_ligatures.is_none()
            && self.font_features.is_none()
            && self.ansi_palette_preset.is_none()
            && !self.clear_ansi_palette_overrides
            && self.ansi_palette_overrides.iter().all(Option::is_none)
            && self.extended_palette_overrides.is_empty()
            && self.background_color.is_none()
            && self.foreground_color.is_none()
            && self.selection_background.is_none()
            && self.selection_foreground.is_none()
            && self.bold_is_bright.is_none()
            && self.minimum_contrast_tenths.is_none()
            && self.cursor_style.is_none()
            && self.cursor_blink.is_none()
            && self.cursor_opacity_percent.is_none()
            && self.cursor_color.is_none()
            && self.cursor_text_color.is_none()
            && self.padding_x_px.is_none()
            && self.padding_y_px.is_none()
            && self.scrollback_limit_bytes.is_none()
            && self.mouse_scroll_multiplier.is_none()
            && self.copy_on_select.is_none()
            && self.macos_option_as_alt.is_none()
            && self.mouse_hide_while_typing.is_none()
            && self.clipboard_write_policy.is_none()
            && self.clipboard_paste_protection.is_none()
            && self.predictive_echo.is_none()
    }
    /// Merges every present field of `higher` on top of `self` so explicit higher-priority overrides win.
    pub fn merge_from(&mut self, higher: &Self) {
        if let Some(ref family) = higher.font_family {
            self.font_family = Some(family.clone());
        }
        if let Some(size_px) = higher.font_size_px {
            self.font_size_px = Some(size_px);
        }
        if let Some(line_height) = higher.line_height_percent {
            self.line_height_percent = Some(line_height);
        }
        if let Some(adjust_px) = higher.cell_height_adjust_px {
            self.cell_height_adjust_px = Some(adjust_px);
        }
        if let Some(ligatures) = higher.font_ligatures {
            self.font_ligatures = Some(ligatures);
        }
        if let Some(ref features) = higher.font_features {
            self.font_features = Some(features.clone());
        }
        if let Some(preset) = higher.ansi_palette_preset {
            self.ansi_palette_preset = Some(preset);
        }
        if higher.clear_ansi_palette_overrides {
            self.clear_ansi_palette_overrides = true;
            self.ansi_palette_overrides = [None; ANSI_PALETTE_LEN];
            self.extended_palette_overrides.clear();
        }
        for (dst, src) in self
            .ansi_palette_overrides
            .iter_mut()
            .zip(higher.ansi_palette_overrides.iter())
        {
            if let Some(patch) = src {
                *dst = Some(*patch);
            }
        }
        for (&idx, &patch) in &higher.extended_palette_overrides {
            if usize::from(idx) >= ANSI_PALETTE_LEN {
                self.extended_palette_overrides.insert(idx, patch);
            }
        }
        if let Some(bg) = higher.background_color {
            self.background_color = Some(bg);
        }
        if let Some(fg) = higher.foreground_color {
            self.foreground_color = Some(fg);
        }
        if let Some(sel_bg) = higher.selection_background {
            self.selection_background = Some(sel_bg);
        }
        if let Some(sel_fg) = higher.selection_foreground {
            self.selection_foreground = Some(sel_fg);
        }
        if let Some(bold_is_bright) = higher.bold_is_bright {
            self.bold_is_bright = Some(bold_is_bright);
        }
        if let Some(contrast) = higher.minimum_contrast_tenths {
            self.minimum_contrast_tenths = Some(contrast);
        }
        if let Some(style) = higher.cursor_style {
            self.cursor_style = Some(style);
        }
        if let Some(blink) = higher.cursor_blink {
            self.cursor_blink = Some(blink);
        }
        if let Some(opacity) = higher.cursor_opacity_percent {
            self.cursor_opacity_percent = Some(opacity);
        }
        if let Some(color) = higher.cursor_color {
            self.cursor_color = Some(color);
        }
        if let Some(text_color) = higher.cursor_text_color {
            self.cursor_text_color = Some(text_color);
        }
        if let Some(px) = higher.padding_x_px {
            self.padding_x_px = Some(px);
        }
        if let Some(py) = higher.padding_y_px {
            self.padding_y_px = Some(py);
        }
        if let Some(scrollback) = higher.scrollback_limit_bytes {
            self.scrollback_limit_bytes = Some(scrollback);
        }
        if let Some(mult) = higher.mouse_scroll_multiplier {
            self.mouse_scroll_multiplier = Some(mult);
        }
        if let Some(copy_on_select) = higher.copy_on_select {
            self.copy_on_select = Some(copy_on_select);
        }
        if let Some(option_as_alt) = higher.macos_option_as_alt {
            self.macos_option_as_alt = Some(option_as_alt);
        }
        if let Some(hide_mouse) = higher.mouse_hide_while_typing {
            self.mouse_hide_while_typing = Some(hide_mouse);
        }
        if let Some(policy) = higher.clipboard_write_policy {
            self.clipboard_write_policy = Some(policy);
        }
        if let Some(protect) = higher.clipboard_paste_protection {
            self.clipboard_paste_protection = Some(protect);
        }
        if let Some(predict) = higher.predictive_echo {
            self.predictive_echo = Some(predict);
        }
    }
}

/// Composes the effective `TerminalSettings` across `Defaults < Ghostty overlay < sparse user overrides`.
///
/// OwO Theme (`ThemeColors`) applies underneath color overrides in `to_vt_config`, and runtime
/// TUI OSC 10/11/12 overrides sit above in the live `TerminalBackend`.
pub fn resolve_effective_terminal_settings(
    ghostty_overlay: Option<&TerminalSettingsUpdate>,
    user_overrides: &TerminalSettingsUpdate,
) -> TerminalSettings {
    let mut effective = TerminalSettings::default();
    if let Some(ghostty) = ghostty_overlay {
        effective.apply_update(ghostty);
    }
    effective.apply_update(user_overrides);
    effective.sanitized()
}

/// Resolved VT-level terminal configuration pushed live to every `TerminalBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalVtConfig {
    /// Resolved 16-color ANSI palette (`preset` overlaid with `ansi_palette_overrides`).
    pub ansi_palette: [u32; ANSI_PALETTE_LEN],
    /// Sparse per-index (`16..=255`) `#RRGGBB` overrides layered onto the 256-color palette.
    pub extended_palette_overrides: BTreeMap<u8, u32>,
    /// Resolved default foreground color (`0xRRGGBB`).
    pub default_fg: u32,
    /// Resolved default background color (`0xRRGGBB`).
    pub default_bg: u32,
    /// Resolved default cursor color (`Some(0xRRGGBB)`).
    pub cursor_color: Option<u32>,
    /// Optional override for text rendered underneath an opaque block cursor.
    pub cursor_text_color: Option<u32>,
    /// Resolved selection highlight background color (`0xRRGGBB`).
    pub selection_background: u32,
    /// Optional selection highlight foreground color (`0xRRGGBB`).
    pub selection_foreground: Option<u32>,
    /// Default cursor shape pushed to the VT engine.
    pub cursor_style: TerminalCursorStyle,
    /// Default cursor blink preference pushed to the VT engine (`None` defers to VT defaults).
    pub cursor_blink: Option<bool>,
    /// Per-terminal scrollback memory cap in bytes.
    pub scrollback_limit_bytes: usize,
    /// Policy controlling whether OSC 52 clipboard writes are honored.
    pub clipboard_write_policy: TerminalClipboardWritePolicy,
    /// `true` when the resolved default background is light (used for VT color-scheme reporting).
    pub is_light: bool,
    /// When `true`, bold cells using ANSI indices `0..=7` promote to bright indices `8..=15`.
    pub bold_is_bright: bool,
    /// Minimum foreground/background contrast ratio in tenths (`10..=210`).
    pub minimum_contrast_tenths: u16,
}

impl Default for TerminalVtConfig {
    fn default() -> Self {
        TerminalSettings::default().to_vt_config(&ThemeColors::default())
    }
}

impl TerminalSettings {
    /// Returns a copy with all numeric bounds clamped, RGB values masked to 24 bits, and text fields sanitized.
    pub fn sanitized(&self) -> Self {
        let mut overrides = [None; ANSI_PALETTE_LEN];
        for (dst, src) in overrides.iter_mut().zip(self.ansi_palette_overrides.iter()) {
            *dst = src.map(|rgb| rgb & 0x00FF_FFFF);
        }
        let extended_palette_overrides = self
            .extended_palette_overrides
            .iter()
            .filter(|&(&idx, _)| usize::from(idx) >= ANSI_PALETTE_LEN)
            .map(|(&idx, &rgb)| (idx, rgb & 0x00FF_FFFF))
            .collect();
        Self {
            font_family: validate_font_family(&self.font_family)
                .unwrap_or_else(|_| DEFAULT_TERMINAL_FONT_FAMILY.to_string()),
            font_size_px: clamp_terminal_font_size_px(self.font_size_px),
            line_height_percent: clamp_line_height_percent(self.line_height_percent),
            cell_height_adjust_px: clamp_cell_height_adjust_px(self.cell_height_adjust_px),
            font_ligatures: self.font_ligatures,
            font_features: sanitize_font_features(&self.font_features),
            ansi_palette_preset: self.ansi_palette_preset,
            ansi_palette_overrides: overrides,
            extended_palette_overrides,
            background_color: self.background_color.map(|rgb| rgb & 0x00FF_FFFF),
            foreground_color: self.foreground_color.map(|rgb| rgb & 0x00FF_FFFF),
            selection_background: self.selection_background.map(|rgb| rgb & 0x00FF_FFFF),
            selection_foreground: self.selection_foreground.map(|rgb| rgb & 0x00FF_FFFF),
            bold_is_bright: self.bold_is_bright,
            minimum_contrast_tenths: clamp_minimum_contrast_tenths(self.minimum_contrast_tenths),
            cursor_style: self.cursor_style,
            cursor_blink: self.cursor_blink,
            cursor_opacity_percent: clamp_cursor_opacity_percent(self.cursor_opacity_percent),
            cursor_color: self.cursor_color.map(|rgb| rgb & 0x00FF_FFFF),
            cursor_text_color: self.cursor_text_color.map(|rgb| rgb & 0x00FF_FFFF),
            padding_x_px: clamp_terminal_padding_px(self.padding_x_px),
            padding_y_px: clamp_terminal_padding_px(self.padding_y_px),
            scrollback_limit_bytes: clamp_scrollback_limit_bytes(self.scrollback_limit_bytes),
            mouse_scroll_multiplier: clamp_mouse_scroll_multiplier(self.mouse_scroll_multiplier),
            copy_on_select: self.copy_on_select,
            macos_option_as_alt: self.macos_option_as_alt,
            mouse_hide_while_typing: self.mouse_hide_while_typing,
            clipboard_write_policy: self.clipboard_write_policy,
            clipboard_paste_protection: self.clipboard_paste_protection,
            predictive_echo: self.predictive_echo,
        }
    }

    /// Computes the rendered terminal row height in logical pixels from `font_size_px`, `line_height_percent`, and `cell_height_adjust_px`.
    pub fn effective_line_height_px(&self) -> f32 {
        let font = f32::from(clamp_terminal_font_size_px(self.font_size_px));
        let pct = f32::from(clamp_line_height_percent(self.line_height_percent)) / 100.0;
        let adjust_px = f32::from(clamp_cell_height_adjust_px(self.cell_height_adjust_px));
        ((font * pct).round() + adjust_px).max(font + MIN_TERMINAL_LINE_LEAD_PX)
    }

    /// Returns a sparse `TerminalSettingsUpdate` containing only fields that differ from `TerminalSettings::default()`.
    pub fn diff_from_defaults(&self) -> TerminalSettingsUpdate {
        let clean = self.sanitized();
        let def = Self::default();
        let mut diff = TerminalSettingsUpdate::default();
        if clean.font_family != def.font_family {
            diff.font_family = Some(clean.font_family);
        }
        if clean.font_size_px != def.font_size_px {
            diff.font_size_px = Some(clean.font_size_px);
        }
        if clean.line_height_percent != def.line_height_percent {
            diff.line_height_percent = Some(clean.line_height_percent);
        }
        if clean.cell_height_adjust_px != def.cell_height_adjust_px {
            diff.cell_height_adjust_px = Some(clean.cell_height_adjust_px);
        }
        if clean.font_ligatures != def.font_ligatures {
            diff.font_ligatures = Some(clean.font_ligatures);
        }
        if clean.font_features != def.font_features {
            diff.font_features = Some(clean.font_features);
        }
        if clean.ansi_palette_preset != def.ansi_palette_preset {
            diff.ansi_palette_preset = Some(clean.ansi_palette_preset);
        }
        for (idx, color) in clean.ansi_palette_overrides.into_iter().enumerate() {
            if color != def.ansi_palette_overrides[idx] {
                diff.ansi_palette_overrides[idx] = Some(color);
            }
        }
        for (idx, rgb) in clean.extended_palette_overrides {
            diff.extended_palette_overrides.insert(idx, Some(rgb));
        }
        if clean.background_color != def.background_color {
            diff.background_color = Some(clean.background_color);
        }
        if clean.foreground_color != def.foreground_color {
            diff.foreground_color = Some(clean.foreground_color);
        }
        if clean.selection_background != def.selection_background {
            diff.selection_background = Some(clean.selection_background);
        }
        if clean.selection_foreground != def.selection_foreground {
            diff.selection_foreground = Some(clean.selection_foreground);
        }
        if clean.bold_is_bright != def.bold_is_bright {
            diff.bold_is_bright = Some(clean.bold_is_bright);
        }
        if clean.minimum_contrast_tenths != def.minimum_contrast_tenths {
            diff.minimum_contrast_tenths = Some(clean.minimum_contrast_tenths);
        }
        if clean.cursor_style != def.cursor_style {
            diff.cursor_style = Some(clean.cursor_style);
        }
        if clean.cursor_blink != def.cursor_blink {
            diff.cursor_blink = Some(clean.cursor_blink);
        }
        if clean.cursor_opacity_percent != def.cursor_opacity_percent {
            diff.cursor_opacity_percent = Some(clean.cursor_opacity_percent);
        }
        if clean.cursor_color != def.cursor_color {
            diff.cursor_color = Some(clean.cursor_color);
        }
        if clean.cursor_text_color != def.cursor_text_color {
            diff.cursor_text_color = Some(clean.cursor_text_color);
        }
        if clean.padding_x_px != def.padding_x_px {
            diff.padding_x_px = Some(clean.padding_x_px);
        }
        if clean.padding_y_px != def.padding_y_px {
            diff.padding_y_px = Some(clean.padding_y_px);
        }
        if clean.scrollback_limit_bytes != def.scrollback_limit_bytes {
            diff.scrollback_limit_bytes = Some(clean.scrollback_limit_bytes);
        }
        if clean.mouse_scroll_multiplier != def.mouse_scroll_multiplier {
            diff.mouse_scroll_multiplier = Some(clean.mouse_scroll_multiplier);
        }
        if clean.copy_on_select != def.copy_on_select {
            diff.copy_on_select = Some(clean.copy_on_select);
        }
        if clean.macos_option_as_alt != def.macos_option_as_alt {
            diff.macos_option_as_alt = Some(clean.macos_option_as_alt);
        }
        if clean.mouse_hide_while_typing != def.mouse_hide_while_typing {
            diff.mouse_hide_while_typing = Some(clean.mouse_hide_while_typing);
        }
        if clean.clipboard_write_policy != def.clipboard_write_policy {
            diff.clipboard_write_policy = Some(clean.clipboard_write_policy);
        }
        if clean.clipboard_paste_protection != def.clipboard_paste_protection {
            diff.clipboard_paste_protection = Some(clean.clipboard_paste_protection);
        }
        if clean.predictive_echo != def.predictive_echo {
            diff.predictive_echo = Some(clean.predictive_echo);
        }
        diff
    }

    /// Applies every present field of `update` in place with strict range clamping and sanitization (`PROG-064`).
    pub fn apply_update(&mut self, update: &TerminalSettingsUpdate) {
        if let Some(family) = &update.font_family
            && let Ok(valid) = validate_font_family(family)
        {
            self.font_family = valid;
        }
        if let Some(size_px) = update.font_size_px {
            self.font_size_px = clamp_terminal_font_size_px(size_px);
        }
        if let Some(line_height) = update.line_height_percent {
            self.line_height_percent = clamp_line_height_percent(line_height);
        }
        if let Some(adjust_px) = update.cell_height_adjust_px {
            self.cell_height_adjust_px = clamp_cell_height_adjust_px(adjust_px);
        }
        if let Some(ligatures) = update.font_ligatures {
            self.font_ligatures = ligatures;
        }
        if let Some(features) = &update.font_features {
            self.font_features = sanitize_font_features(features);
        }
        if let Some(preset) = update.ansi_palette_preset {
            self.ansi_palette_preset = preset;
        }
        if update.clear_ansi_palette_overrides {
            self.ansi_palette_overrides = [None; ANSI_PALETTE_LEN];
            self.extended_palette_overrides.clear();
        }
        for (slot, patch) in self
            .ansi_palette_overrides
            .iter_mut()
            .zip(update.ansi_palette_overrides.iter())
        {
            if let Some(next_value) = patch {
                *slot = next_value.map(|rgb| rgb & 0x00FF_FFFF);
            }
        }
        for (&idx, &patch) in &update.extended_palette_overrides {
            if usize::from(idx) >= ANSI_PALETTE_LEN {
                match patch {
                    Some(rgb) => {
                        self.extended_palette_overrides
                            .insert(idx, rgb & 0x00FF_FFFF);
                    }
                    None => {
                        self.extended_palette_overrides.remove(&idx);
                    }
                }
            }
        }
        if let Some(bg) = update.background_color {
            self.background_color = bg.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(fg) = update.foreground_color {
            self.foreground_color = fg.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(sel_bg) = update.selection_background {
            self.selection_background = sel_bg.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(sel_fg) = update.selection_foreground {
            self.selection_foreground = sel_fg.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(bold_is_bright) = update.bold_is_bright {
            self.bold_is_bright = bold_is_bright;
        }
        if let Some(contrast) = update.minimum_contrast_tenths {
            self.minimum_contrast_tenths = clamp_minimum_contrast_tenths(contrast);
        }
        if let Some(style) = update.cursor_style {
            self.cursor_style = style;
        }
        if let Some(blink) = update.cursor_blink {
            self.cursor_blink = blink;
        }
        if let Some(opacity) = update.cursor_opacity_percent {
            self.cursor_opacity_percent = clamp_cursor_opacity_percent(opacity);
        }
        if let Some(color) = update.cursor_color {
            self.cursor_color = color.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(text_color) = update.cursor_text_color {
            self.cursor_text_color = text_color.map(|rgb| rgb & 0x00FF_FFFF);
        }
        if let Some(px) = update.padding_x_px {
            self.padding_x_px = clamp_terminal_padding_px(px);
        }
        if let Some(py) = update.padding_y_px {
            self.padding_y_px = clamp_terminal_padding_px(py);
        }
        if let Some(scrollback) = update.scrollback_limit_bytes {
            self.scrollback_limit_bytes = clamp_scrollback_limit_bytes(scrollback);
        }
        if let Some(mult) = update.mouse_scroll_multiplier {
            self.mouse_scroll_multiplier = clamp_mouse_scroll_multiplier(mult);
        }
        if let Some(copy_on_select) = update.copy_on_select {
            self.copy_on_select = copy_on_select;
        }
        if let Some(option_as_alt) = update.macos_option_as_alt {
            self.macos_option_as_alt = option_as_alt;
        }
        if let Some(hide_mouse) = update.mouse_hide_while_typing {
            self.mouse_hide_while_typing = hide_mouse;
        }
        if let Some(policy) = update.clipboard_write_policy {
            self.clipboard_write_policy = policy;
        }
        if let Some(protect) = update.clipboard_paste_protection {
            self.clipboard_paste_protection = protect;
        }
        if let Some(predict) = update.predictive_echo {
            self.predictive_echo = predict;
        }
    }

    /// Resolves this settings model against the active cockpit `theme_colors` into a `TerminalVtConfig`.
    pub fn to_vt_config(&self, theme_colors: &ThemeColors) -> TerminalVtConfig {
        let spec = self.ansi_palette_preset.spec();
        let mut ansi_palette = spec.ansi;
        for (slot, override_rgb) in ansi_palette
            .iter_mut()
            .zip(self.ansi_palette_overrides.iter())
        {
            if let Some(rgb) = override_rgb {
                *slot = *rgb & 0x00FF_FFFF;
            }
        }

        let (base_bg, base_fg, base_cursor, base_sel_bg, base_sel_fg) =
            if self.ansi_palette_preset == TerminalPalettePreset::ThemeDefault {
                (
                    theme_colors.terminal_bg & 0x00FF_FFFF,
                    theme_colors.terminal_fg & 0x00FF_FFFF,
                    theme_colors.terminal_cursor & 0x00FF_FFFF,
                    theme_colors.bg_surface_active & 0x00FF_FFFF,
                    None,
                )
            } else {
                (
                    spec.background,
                    spec.foreground,
                    spec.cursor,
                    spec.selection_bg,
                    spec.selection_fg,
                )
            };

        let default_bg = self
            .background_color
            .map_or(base_bg, |rgb| rgb & 0x00FF_FFFF);
        let default_fg = self
            .foreground_color
            .map_or(base_fg, |rgb| rgb & 0x00FF_FFFF);
        let cursor_color = Some(
            self.cursor_color
                .map_or(base_cursor, |rgb| rgb & 0x00FF_FFFF),
        );
        let cursor_text_color = self.cursor_text_color.map(|rgb| rgb & 0x00FF_FFFF);
        let selection_background = self
            .selection_background
            .map_or(base_sel_bg, |rgb| rgb & 0x00FF_FFFF);
        let selection_foreground = self
            .selection_foreground
            .map(|rgb| rgb & 0x00FF_FFFF)
            .or(base_sel_fg);
        let is_light = is_rgb_light(default_bg);

        let extended_palette_overrides = self
            .extended_palette_overrides
            .iter()
            .filter(|&(&idx, _)| usize::from(idx) >= ANSI_PALETTE_LEN)
            .map(|(&idx, &rgb)| (idx, rgb & 0x00FF_FFFF))
            .collect();

        TerminalVtConfig {
            ansi_palette,
            extended_palette_overrides,
            default_fg,
            default_bg,
            cursor_color,
            cursor_text_color,
            selection_background,
            selection_foreground,
            cursor_style: self.cursor_style,
            cursor_blink: self.cursor_blink,
            scrollback_limit_bytes: clamp_scrollback_limit_bytes(self.scrollback_limit_bytes),
            clipboard_write_policy: self.clipboard_write_policy,
            is_light,
            bold_is_bright: self.bold_is_bright,
            minimum_contrast_tenths: clamp_minimum_contrast_tenths(self.minimum_contrast_tenths),
        }
    }
}

/// Serializes `TerminalSettings` into a JSON field map shared by `settings.json` and MCP/CLI snapshots (`RULE-027`).
pub fn terminal_settings_to_json_map(settings: &TerminalSettings) -> BTreeMap<String, JsonValue> {
    let clean = settings.sanitized();
    let mut obj = BTreeMap::new();
    obj.insert("font_family".into(), JsonValue::String(clean.font_family));
    obj.insert(
        "font_size_px".into(),
        JsonValue::Integer(i64::from(clean.font_size_px)),
    );
    obj.insert(
        "line_height_percent".into(),
        JsonValue::Integer(i64::from(clean.line_height_percent)),
    );
    obj.insert(
        "cell_height_adjust_px".into(),
        JsonValue::Integer(i64::from(clean.cell_height_adjust_px)),
    );
    obj.insert(
        "font_ligatures".into(),
        JsonValue::Bool(clean.font_ligatures),
    );
    obj.insert(
        "font_features".into(),
        JsonValue::Array(
            clean
                .font_features
                .iter()
                .map(|(tag, value)| JsonValue::String(format!("{tag}={value}")))
                .collect(),
        ),
    );
    obj.insert(
        "ansi_palette_preset".into(),
        JsonValue::String(clean.ansi_palette_preset.slug().to_string()),
    );
    let mut overrides_map = BTreeMap::new();
    for (idx, rgb_opt) in clean.ansi_palette_overrides.iter().enumerate() {
        if let Some(rgb) = rgb_opt {
            overrides_map.insert(
                idx.to_string(),
                JsonValue::String(format_hex_rgb_color(*rgb)),
            );
        }
    }
    for (&idx, &rgb) in &clean.extended_palette_overrides {
        overrides_map.insert(
            idx.to_string(),
            JsonValue::String(format_hex_rgb_color(rgb)),
        );
    }
    obj.insert(
        "ansi_palette_overrides".into(),
        JsonValue::Object(overrides_map),
    );
    obj.insert(
        "background_color".into(),
        optional_hex_json(clean.background_color),
    );
    obj.insert(
        "foreground_color".into(),
        optional_hex_json(clean.foreground_color),
    );
    obj.insert(
        "selection_background".into(),
        optional_hex_json(clean.selection_background),
    );
    obj.insert(
        "selection_foreground".into(),
        optional_hex_json(clean.selection_foreground),
    );
    obj.insert(
        "bold_is_bright".into(),
        JsonValue::Bool(clean.bold_is_bright),
    );
    obj.insert(
        "minimum_contrast_tenths".into(),
        JsonValue::Integer(i64::from(clean.minimum_contrast_tenths)),
    );
    obj.insert(
        "cursor_style".into(),
        JsonValue::String(clean.cursor_style.slug().to_string()),
    );
    obj.insert(
        "cursor_blink".into(),
        match clean.cursor_blink {
            Some(flag) => JsonValue::Bool(flag),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "cursor_opacity_percent".into(),
        JsonValue::Integer(i64::from(clean.cursor_opacity_percent)),
    );
    obj.insert("cursor_color".into(), optional_hex_json(clean.cursor_color));
    obj.insert(
        "cursor_text_color".into(),
        optional_hex_json(clean.cursor_text_color),
    );
    obj.insert(
        "padding_x_px".into(),
        JsonValue::Integer(i64::from(clean.padding_x_px)),
    );
    obj.insert(
        "padding_y_px".into(),
        JsonValue::Integer(i64::from(clean.padding_y_px)),
    );
    obj.insert(
        "scrollback_limit_bytes".into(),
        JsonValue::Integer(i64::try_from(clean.scrollback_limit_bytes).unwrap_or(i64::MAX)),
    );
    obj.insert(
        "mouse_scroll_multiplier".into(),
        JsonValue::Integer(i64::from(clean.mouse_scroll_multiplier)),
    );
    obj.insert(
        "copy_on_select".into(),
        JsonValue::Bool(clean.copy_on_select),
    );
    obj.insert(
        "macos_option_as_alt".into(),
        JsonValue::Bool(clean.macos_option_as_alt),
    );
    obj.insert(
        "mouse_hide_while_typing".into(),
        JsonValue::Bool(clean.mouse_hide_while_typing),
    );
    obj.insert(
        "clipboard_write_policy".into(),
        JsonValue::String(clean.clipboard_write_policy.slug().to_string()),
    );
    obj.insert(
        "clipboard_paste_protection".into(),
        JsonValue::Bool(clean.clipboard_paste_protection),
    );
    obj.insert(
        "predictive_echo".into(),
        JsonValue::Bool(clean.predictive_echo),
    );
    obj
}

/// Serializes a built-in `TerminalPalettePreset` to JSON for `list_terminal_themes` and UI inspection (`RULE-027`).
pub fn terminal_palette_preset_to_json(preset: TerminalPalettePreset) -> JsonValue {
    let spec = preset.spec();
    let mut obj = BTreeMap::new();
    obj.insert("slug".into(), JsonValue::String(spec.slug.to_string()));
    obj.insert("label".into(), JsonValue::String(spec.label.to_string()));
    obj.insert("is_light".into(), JsonValue::Bool(spec.is_light));
    obj.insert(
        "background".into(),
        JsonValue::String(format_hex_rgb_color(spec.background)),
    );
    obj.insert(
        "foreground".into(),
        JsonValue::String(format_hex_rgb_color(spec.foreground)),
    );
    obj.insert(
        "cursor".into(),
        JsonValue::String(format_hex_rgb_color(spec.cursor)),
    );
    obj.insert(
        "selection_background".into(),
        JsonValue::String(format_hex_rgb_color(spec.selection_bg)),
    );
    obj.insert(
        "selection_foreground".into(),
        optional_hex_json(spec.selection_fg),
    );
    obj.insert(
        "ansi".into(),
        JsonValue::Array(
            spec.ansi
                .iter()
                .map(|&rgb| JsonValue::String(format_hex_rgb_color(rgb)))
                .collect(),
        ),
    );
    JsonValue::Object(obj)
}

/// Parses a `TerminalSettings` JSON object (ignoring unknown keys for forward compatibility in `settings.json`).
pub fn parse_terminal_settings_json_map(
    obj: &BTreeMap<String, JsonValue>,
) -> Result<TerminalSettings, SettingsPersistenceError> {
    let update = parse_terminal_settings_update_json_map(obj, false)?;
    let mut settings = TerminalSettings::default();
    settings.apply_update(&update);
    Ok(settings)
}

/// Parses a partial `TerminalSettingsUpdate` JSON object, optionally rejecting unknown keys for strict MCP validation (`RULE-027`).
pub fn parse_terminal_settings_update_json_map(
    obj: &BTreeMap<String, JsonValue>,
    reject_unknown_keys: bool,
) -> Result<TerminalSettingsUpdate, SettingsPersistenceError> {
    if reject_unknown_keys {
        for key in obj.keys() {
            if !KNOWN_TERMINAL_SETTINGS_KEYS.contains(&key.as_str()) {
                return Err(SettingsPersistenceError::Parse(format!(
                    "unknown terminal settings key `{key}`"
                )));
            }
        }
    }

    let mut update = TerminalSettingsUpdate::default();

    if let Some(val) = obj.get("font_family") {
        match val {
            JsonValue::Null => update.font_family = Some(DEFAULT_TERMINAL_FONT_FAMILY.to_string()),
            JsonValue::String(raw) => update.font_family = Some(validate_font_family(raw)?),
            _ => {
                return Err(SettingsPersistenceError::Parse(
                    "`terminal.font_family` must be a string or null".into(),
                ));
            }
        }
    }
    if let Some(val) = obj.get("font_size_px") {
        match val {
            JsonValue::Null => update.font_size_px = Some(DEFAULT_TERMINAL_FONT_SIZE_PX),
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.font_size_px",
                    i64::from(MIN_TERMINAL_FONT_SIZE_PX),
                    i64::from(MAX_TERMINAL_FONT_SIZE_PX),
                )?;
                update.font_size_px = Some(raw as u8);
            }
        }
    }
    if let Some(val) = obj.get("line_height_percent") {
        match val {
            JsonValue::Null => {
                update.line_height_percent = Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT);
            }
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.line_height_percent",
                    i64::from(MIN_TERMINAL_LINE_HEIGHT_PERCENT),
                    i64::from(MAX_TERMINAL_LINE_HEIGHT_PERCENT),
                )?;
                update.line_height_percent = Some(raw as u16);
            }
        }
    }
    if let Some(val) = obj.get("cell_height_adjust_px") {
        match val {
            JsonValue::Null => {
                update.cell_height_adjust_px = Some(DEFAULT_CELL_HEIGHT_ADJUST_PX);
            }
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.cell_height_adjust_px",
                    i64::from(MIN_CELL_HEIGHT_ADJUST_PX),
                    i64::from(MAX_CELL_HEIGHT_ADJUST_PX),
                )?;
                update.cell_height_adjust_px = Some(raw as i16);
            }
        }
    }
    if let Some(val) = obj.get("font_ligatures") {
        update.font_ligatures = Some(parse_bool_or_default(
            val,
            "terminal.font_ligatures",
            false,
        )?);
    }
    if let Some(val) = obj.get("font_features") {
        update.font_features = Some(parse_font_features_json(val)?);
    }
    if let Some(val) = obj.get("ansi_palette_preset") {
        match val {
            JsonValue::Null => {
                update.ansi_palette_preset = Some(TerminalPalettePreset::ThemeDefault);
            }
            JsonValue::String(raw) => {
                update.ansi_palette_preset = Some(TerminalPalettePreset::parse(raw)?);
            }
            _ => {
                return Err(SettingsPersistenceError::Parse(
                    "`terminal.ansi_palette_preset` must be a string or null".into(),
                ));
            }
        }
    }
    if let Some(val) = obj.get("ansi_palette_overrides") {
        parse_ansi_palette_overrides_json(val, &mut update)?;
    }
    if let Some(val) = obj.get("background_color") {
        update.background_color = Some(parse_nullable_hex_json(val, "terminal.background_color")?);
    }
    if let Some(val) = obj.get("foreground_color") {
        update.foreground_color = Some(parse_nullable_hex_json(val, "terminal.foreground_color")?);
    }
    if let Some(val) = obj.get("selection_background") {
        update.selection_background = Some(parse_nullable_hex_json(
            val,
            "terminal.selection_background",
        )?);
    }
    if let Some(val) = obj.get("selection_foreground") {
        update.selection_foreground = Some(parse_nullable_hex_json(
            val,
            "terminal.selection_foreground",
        )?);
    }
    if let Some(val) = obj.get("bold_is_bright") {
        update.bold_is_bright = Some(parse_bool_or_default(
            val,
            "terminal.bold_is_bright",
            false,
        )?);
    }
    if let Some(val) = obj.get("minimum_contrast_tenths") {
        match val {
            JsonValue::Null => {
                update.minimum_contrast_tenths = Some(DEFAULT_MINIMUM_CONTRAST_TENTHS);
            }
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.minimum_contrast_tenths",
                    i64::from(MIN_MINIMUM_CONTRAST_TENTHS),
                    i64::from(MAX_MINIMUM_CONTRAST_TENTHS),
                )?;
                update.minimum_contrast_tenths = Some(raw as u16);
            }
        }
    }
    if let Some(val) = obj.get("cursor_style") {
        match val {
            JsonValue::Null => update.cursor_style = Some(TerminalCursorStyle::Block),
            JsonValue::String(raw) => update.cursor_style = Some(TerminalCursorStyle::parse(raw)?),
            _ => {
                return Err(SettingsPersistenceError::Parse(
                    "`terminal.cursor_style` must be a string or null".into(),
                ));
            }
        }
    }
    if let Some(val) = obj.get("cursor_blink") {
        match val {
            JsonValue::Null => update.cursor_blink = Some(None),
            JsonValue::Bool(flag) => update.cursor_blink = Some(Some(*flag)),
            _ => {
                return Err(SettingsPersistenceError::Parse(
                    "`terminal.cursor_blink` must be a boolean or null".into(),
                ));
            }
        }
    }
    if let Some(val) = obj.get("cursor_opacity_percent") {
        match val {
            JsonValue::Null => {
                update.cursor_opacity_percent = Some(DEFAULT_CURSOR_OPACITY_PERCENT);
            }
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.cursor_opacity_percent",
                    i64::from(MIN_CURSOR_OPACITY_PERCENT),
                    i64::from(MAX_CURSOR_OPACITY_PERCENT),
                )?;
                update.cursor_opacity_percent = Some(raw as u8);
            }
        }
    }
    if let Some(val) = obj.get("cursor_color") {
        update.cursor_color = Some(parse_nullable_hex_json(val, "terminal.cursor_color")?);
    }
    if let Some(val) = obj.get("cursor_text_color") {
        update.cursor_text_color =
            Some(parse_nullable_hex_json(val, "terminal.cursor_text_color")?);
    }
    if let Some(val) = obj.get("padding_x_px") {
        match val {
            JsonValue::Null => update.padding_x_px = Some(DEFAULT_TERMINAL_PADDING_X_PX),
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.padding_x_px",
                    i64::from(MIN_TERMINAL_PADDING_PX),
                    i64::from(MAX_TERMINAL_PADDING_PX),
                )?;
                update.padding_x_px = Some(raw as u16);
            }
        }
    }
    if let Some(val) = obj.get("padding_y_px") {
        match val {
            JsonValue::Null => update.padding_y_px = Some(DEFAULT_TERMINAL_PADDING_Y_PX),
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.padding_y_px",
                    i64::from(MIN_TERMINAL_PADDING_PX),
                    i64::from(MAX_TERMINAL_PADDING_PX),
                )?;
                update.padding_y_px = Some(raw as u16);
            }
        }
    }
    if let Some(val) = obj.get("scrollback_limit_bytes") {
        match val {
            JsonValue::Null => update.scrollback_limit_bytes = Some(DEFAULT_SCROLLBACK_LIMIT_BYTES),
            _ => {
                let max_i64 = i64::try_from(MAX_SCROLLBACK_LIMIT_BYTES).unwrap_or(i64::MAX);
                let raw = parse_clamped_i64(val, "terminal.scrollback_limit_bytes", 0, max_i64)?;
                update.scrollback_limit_bytes = Some(raw as usize);
            }
        }
    }
    if let Some(val) = obj.get("mouse_scroll_multiplier") {
        match val {
            JsonValue::Null => {
                update.mouse_scroll_multiplier = Some(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
            }
            _ => {
                let raw = parse_clamped_i64(
                    val,
                    "terminal.mouse_scroll_multiplier",
                    i64::from(MIN_MOUSE_SCROLL_MULTIPLIER),
                    i64::from(MAX_MOUSE_SCROLL_MULTIPLIER),
                )?;
                update.mouse_scroll_multiplier = Some(raw as u8);
            }
        }
    }
    if let Some(val) = obj.get("copy_on_select") {
        update.copy_on_select = Some(parse_bool_or_default(
            val,
            "terminal.copy_on_select",
            false,
        )?);
    }
    if let Some(val) = obj.get("macos_option_as_alt") {
        update.macos_option_as_alt = Some(parse_bool_or_default(
            val,
            "terminal.macos_option_as_alt",
            true,
        )?);
    }
    if let Some(val) = obj.get("mouse_hide_while_typing") {
        update.mouse_hide_while_typing = Some(parse_bool_or_default(
            val,
            "terminal.mouse_hide_while_typing",
            false,
        )?);
    }
    if let Some(val) = obj.get("clipboard_write_policy") {
        match val {
            JsonValue::Null => {
                update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::Allow);
            }
            JsonValue::String(raw) => {
                update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::parse(raw)?);
            }
            _ => {
                return Err(SettingsPersistenceError::Parse(
                    "`terminal.clipboard_write_policy` must be a string or null".into(),
                ));
            }
        }
    }
    if let Some(val) = obj.get("clipboard_paste_protection") {
        update.clipboard_paste_protection = Some(parse_bool_or_default(
            val,
            "terminal.clipboard_paste_protection",
            true,
        )?);
    }
    if let Some(val) = obj.get("predictive_echo") {
        update.predictive_echo = Some(parse_bool_or_default(
            val,
            "terminal.predictive_echo",
            false,
        )?);
    }

    Ok(update)
}

/// Encodes an optional 24-bit RGB color as `#RRGGBB` or JSON `null`.
fn optional_hex_json(color: Option<u32>) -> JsonValue {
    match color {
        Some(rgb) => JsonValue::String(format_hex_rgb_color(rgb)),
        None => JsonValue::Null,
    }
}

/// Parses a JSON boolean or `null` (falling back to `default`), returning a typed error for other types.
fn parse_bool_or_default(
    val: &JsonValue,
    field: &str,
    default: bool,
) -> Result<bool, SettingsPersistenceError> {
    match val {
        JsonValue::Null => Ok(default),
        JsonValue::Bool(flag) => Ok(*flag),
        _ => Err(SettingsPersistenceError::Parse(format!(
            "`{field}` must be a boolean or null"
        ))),
    }
}

/// Parses a finite JSON integer or float rounded and clamped into `[min, max]`.
fn parse_clamped_i64(
    val: &JsonValue,
    field: &str,
    min: i64,
    max: i64,
) -> Result<i64, SettingsPersistenceError> {
    match val {
        JsonValue::Integer(raw) => Ok((*raw).clamp(min, max)),
        JsonValue::Float(raw) if raw.is_finite() => {
            let rounded = raw.round().clamp(min as f64, max as f64);
            Ok(rounded as i64)
        }
        _ => Err(SettingsPersistenceError::Parse(format!(
            "`{field}` must be a number or null"
        ))),
    }
}

/// Parses a nullable `#RRGGBB` string JSON field.
fn parse_nullable_hex_json(
    val: &JsonValue,
    field: &str,
) -> Result<Option<u32>, SettingsPersistenceError> {
    match val {
        JsonValue::Null => Ok(None),
        JsonValue::String(raw) => Ok(Some(parse_hex_rgb_color(raw).ok_or_else(|| {
            SettingsPersistenceError::Parse(format!("invalid `{field}` `{raw}` (expected #RRGGBB)"))
        })?)),
        _ => Err(SettingsPersistenceError::Parse(format!(
            "`{field}` must be a #RRGGBB string or null"
        ))),
    }
}

/// Parses `terminal.font_features` from a JSON array of `"tag=val"`/`"+tag"`/`"-tag"` strings,
/// array of `{"tag", "value"}` objects, or a `{"tag": value}` object.
fn parse_font_features_json(
    val: &JsonValue,
) -> Result<Vec<(String, u32)>, SettingsPersistenceError> {
    let mut parsed = Vec::new();
    match val {
        JsonValue::Null => return Ok(Vec::new()),
        JsonValue::Array(items) => {
            if items.len() > MAX_TERMINAL_FONT_FEATURES {
                return Err(SettingsPersistenceError::Parse(format!(
                    "`terminal.font_features` exceeds maximum of {MAX_TERMINAL_FONT_FEATURES} entries"
                )));
            }
            for item in items {
                match item {
                    JsonValue::String(spec) => parsed.push(parse_font_feature_spec(spec)?),
                    JsonValue::Object(map) => {
                        let Some(tag) = map.get("tag").and_then(JsonValue::as_str) else {
                            return Err(SettingsPersistenceError::Parse(
                                "`terminal.font_features` object entry requires string `tag`"
                                    .into(),
                            ));
                        };
                        if !is_valid_opentype_feature_tag(tag) {
                            return Err(SettingsPersistenceError::Parse(format!(
                                "invalid OpenType feature tag `{tag}`"
                            )));
                        }
                        let raw_val =
                            map.get("value")
                                .and_then(JsonValue::as_u64)
                                .ok_or_else(|| {
                                    SettingsPersistenceError::Parse(
                                        "`terminal.font_features` object entry requires unsigned integer `value`".into(),
                                    )
                                })?;
                        let value = u32::try_from(raw_val).map_err(|_| {
                            SettingsPersistenceError::Parse(format!(
                                "OpenType feature value `{raw_val}` overflows u32"
                            ))
                        })?;
                        parsed.push((tag.to_string(), value));
                    }
                    _ => {
                        return Err(SettingsPersistenceError::Parse(
                            "`terminal.font_features` entries must be strings or objects".into(),
                        ));
                    }
                }
            }
        }
        JsonValue::Object(map) => {
            if map.len() > MAX_TERMINAL_FONT_FEATURES {
                return Err(SettingsPersistenceError::Parse(format!(
                    "`terminal.font_features` exceeds maximum of {MAX_TERMINAL_FONT_FEATURES} entries"
                )));
            }
            for (tag, entry_val) in map {
                if !is_valid_opentype_feature_tag(tag) {
                    return Err(SettingsPersistenceError::Parse(format!(
                        "invalid OpenType feature tag `{tag}`"
                    )));
                }
                let raw_val = entry_val.as_u64().ok_or_else(|| {
                    SettingsPersistenceError::Parse(format!(
                        "`terminal.font_features.{tag}` must be a non-negative integer"
                    ))
                })?;
                let value = u32::try_from(raw_val).map_err(|_| {
                    SettingsPersistenceError::Parse(format!(
                        "`terminal.font_features.{tag}` overflows u32"
                    ))
                })?;
                parsed.push((tag.clone(), value));
            }
        }
        _ => {
            return Err(SettingsPersistenceError::Parse(
                "`terminal.font_features` must be an array, object, or null".into(),
            ));
        }
    }
    Ok(sanitize_font_features(&parsed))
}

/// Parses `terminal.ansi_palette_overrides` from `null`, a sparse `"0".."255"` object, or a 16-element array.
fn parse_ansi_palette_overrides_json(
    val: &JsonValue,
    update: &mut TerminalSettingsUpdate,
) -> Result<(), SettingsPersistenceError> {
    match val {
        JsonValue::Null => {
            update.clear_ansi_palette_overrides = true;
            update.ansi_palette_overrides = [None; ANSI_PALETTE_LEN];
            update.extended_palette_overrides.clear();
            Ok(())
        }
        JsonValue::Object(map) => {
            for (raw_idx, entry_val) in map {
                let idx = raw_idx.parse::<usize>().map_err(|_| {
                    SettingsPersistenceError::Parse(format!(
                        "invalid palette index `{raw_idx}` (expected 0..=255)"
                    ))
                })?;
                if idx >= FULL_PALETTE_LEN {
                    return Err(SettingsPersistenceError::Parse(format!(
                        "palette index `{idx}` out of range (expected 0..=255)"
                    )));
                }
                let color = parse_nullable_hex_json(
                    entry_val,
                    &format!("terminal.ansi_palette_overrides.{idx}"),
                )?;
                if idx < ANSI_PALETTE_LEN {
                    update.ansi_palette_overrides[idx] = Some(color);
                } else {
                    update.extended_palette_overrides.insert(idx as u8, color);
                }
            }
            Ok(())
        }
        JsonValue::Array(items) => {
            if items.len() != ANSI_PALETTE_LEN {
                return Err(SettingsPersistenceError::Parse(format!(
                    "`terminal.ansi_palette_overrides` array must have exactly {ANSI_PALETTE_LEN} entries"
                )));
            }
            update.clear_ansi_palette_overrides = true;
            update.extended_palette_overrides.clear();
            for (idx, entry_val) in items.iter().enumerate() {
                let color = parse_nullable_hex_json(
                    entry_val,
                    &format!("terminal.ansi_palette_overrides[{idx}]"),
                )?;
                update.ansi_palette_overrides[idx] = Some(color);
            }
            Ok(())
        }
        _ => Err(SettingsPersistenceError::Parse(
            "`terminal.ansi_palette_overrides` must be an object, 16-element array, or null".into(),
        )),
    }
}
