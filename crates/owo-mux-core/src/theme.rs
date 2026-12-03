use std::collections::BTreeMap;

use crate::control::ControlError;
use crate::json::JsonValue;

/// Curated color presets selectable via Settings, Command Palette, and `set_theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    OwoBrass,
    Midnight,
    Nord,
    Gruvbox,
    Catppuccin,
    TokyoNight,
    MonochromeDark,
    SlateLight,
    MonochromeLight,
}

impl ThemePreset {
    /// Canonical ordered list of all curated theme presets rendered in Settings and Command Palette.
    pub const ALL: [Self; 9] = [
        Self::OwoBrass,
        Self::Midnight,
        Self::Nord,
        Self::Gruvbox,
        Self::Catppuccin,
        Self::TokyoNight,
        Self::MonochromeDark,
        Self::SlateLight,
        Self::MonochromeLight,
    ];

    /// Human-readable display label rendered on Theme preset swatches and Command Palette entries.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OwoBrass => "OwO Brass",
            Self::Midnight => "Midnight",
            Self::Nord => "Nord",
            Self::Gruvbox => "Gruvbox",
            Self::Catppuccin => "Catppuccin",
            Self::TokyoNight => "Tokyo Night",
            Self::MonochromeDark => "Monochrome Dark",
            Self::SlateLight => "Slate Light",
            Self::MonochromeLight => "Monochrome Light",
        }
    }

    /// Parses a case-insensitive preset identifier accepting hyphen, underscore, or space separators.
    pub fn parse(raw: &str) -> Result<Self, ControlError> {
        let normalized = raw.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        match normalized.as_str() {
            "owo-brass" | "owobrass" | "default" => Ok(Self::OwoBrass),
            "midnight" => Ok(Self::Midnight),
            "nord" => Ok(Self::Nord),
            "gruvbox" => Ok(Self::Gruvbox),
            "catppuccin" | "catppuccin-mocha" => Ok(Self::Catppuccin),
            "tokyo-night" => Ok(Self::TokyoNight),
            "monochrome-dark" | "mono-dark" => Ok(Self::MonochromeDark),
            "slate-light" | "light" => Ok(Self::SlateLight),
            "monochrome-light" | "mono-light" => Ok(Self::MonochromeLight),
            _ => Err(ControlError::InvalidParams {
                tool: "set_theme".into(),
                message: format!(
                    "unknown theme preset `{raw}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, or monochrome_light)"
                ),
            }),
        }
    }

    /// Canonical lowercase wire name for this preset.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwoBrass => "owo-brass",
            Self::Midnight => "midnight",
            Self::Nord => "nord",
            Self::Gruvbox => "gruvbox",
            Self::Catppuccin => "catppuccin",
            Self::TokyoNight => "tokyo_night",
            Self::MonochromeDark => "monochrome_dark",
            Self::SlateLight => "slate-light",
            Self::MonochromeLight => "monochrome_light",
        }
    }
}

/// Complete live RGB color palette applied across every OwO Mux GPUI Panel and terminal canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub bg_window: u32,
    pub bg_panel: u32,
    pub bg_surface: u32,
    pub bg_surface_active: u32,
    pub bg_surface_hover: u32,
    pub border_subtle: u32,
    pub border_accent: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub status_running: u32,
    pub status_attention: u32,
    pub status_stopped: u32,
    pub status_error: u32,
    pub context_warn: u32,
    pub accent_primary: u32,
    pub accent_primary_hover: u32,
    /// Default terminal canvas background RGB hex color for this palette.
    pub terminal_bg: u32,
    /// Default terminal canvas foreground RGB hex color for unstyled cells in this palette.
    pub terminal_fg: u32,
    /// Default terminal cursor RGB hex color for this palette.
    pub terminal_cursor: u32,
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self::from_preset(ThemePreset::OwoBrass)
    }
}

impl ThemeColors {
    /// Returns the curated `ThemeColors` for `preset`.
    pub const fn from_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::OwoBrass => Self {
                bg_window: 0x101113,
                bg_panel: 0x17191D,
                bg_surface: 0x121417,
                bg_surface_active: 0x1F2228,
                bg_surface_hover: 0x1F2228,
                border_subtle: 0x262930,
                border_accent: 0x8DB4FF,
                text_primary: 0xECEAE4,
                text_secondary: 0xB8B6B0,
                text_muted: 0x8C8F96,
                status_running: 0x56D364,
                status_attention: 0xE3B341,
                status_stopped: 0x7C5CFF,
                status_error: 0xFF6A5C,
                context_warn: 0xE3B341,
                accent_primary: 0xC8A86B,
                accent_primary_hover: 0xDEC084,
                terminal_bg: 0x101113,
                terminal_fg: 0xECEAE4,
                terminal_cursor: 0x8DB4FF,
            },
            ThemePreset::Midnight => Self {
                bg_window: 0x0B0E14,
                bg_panel: 0x11151F,
                bg_surface: 0x181E2C,
                bg_surface_active: 0x222C42,
                bg_surface_hover: 0x1D2537,
                border_subtle: 0x242D40,
                border_accent: 0x4C8DFF,
                text_primary: 0xE6EBF5,
                text_secondary: 0x94A3B8,
                text_muted: 0x64748B,
                status_running: 0x34D399,
                status_attention: 0xFBBF24,
                status_stopped: 0x64748B,
                status_error: 0xF87171,
                context_warn: 0xFB923C,
                accent_primary: 0x3B82F6,
                accent_primary_hover: 0x2563EB,
                terminal_bg: 0x10131A,
                terminal_fg: 0xE6EBF5,
                terminal_cursor: 0x7AB8FF,
            },
            ThemePreset::Nord => Self {
                bg_window: 0x242933,
                bg_panel: 0x2E3440,
                bg_surface: 0x3B4252,
                bg_surface_active: 0x434C5E,
                bg_surface_hover: 0x4C566A,
                border_subtle: 0x434C5E,
                border_accent: 0x88C0D0,
                text_primary: 0xECEFF4,
                text_secondary: 0xD8DEE9,
                text_muted: 0x8F9BB3,
                status_running: 0xA3BE8C,
                status_attention: 0xEBCB8B,
                status_stopped: 0x8F9BB3,
                status_error: 0xBF616A,
                context_warn: 0xE09472,
                accent_primary: 0x5E81AC,
                accent_primary_hover: 0x81A1C1,
                terminal_bg: 0x242933,
                terminal_fg: 0xECEFF4,
                terminal_cursor: 0x88C0D0,
            },
            ThemePreset::Gruvbox => Self {
                bg_window: 0x1D2021,
                bg_panel: 0x282828,
                bg_surface: 0x32302F,
                bg_surface_active: 0x3C3836,
                bg_surface_hover: 0x504945,
                border_subtle: 0x504945,
                border_accent: 0xFABD2F,
                text_primary: 0xEBDBB2,
                text_secondary: 0xD5C4A1,
                text_muted: 0x928374,
                status_running: 0xB8BB26,
                status_attention: 0xFABD2F,
                status_stopped: 0x928374,
                status_error: 0xFB4934,
                context_warn: 0xFE8019,
                accent_primary: 0xAF3A03,
                accent_primary_hover: 0xD65D0E,
                terminal_bg: 0x1D2021,
                terminal_fg: 0xEBDBB2,
                terminal_cursor: 0xFABD2F,
            },
            ThemePreset::Catppuccin => Self {
                bg_window: 0x11111B,
                bg_panel: 0x181825,
                bg_surface: 0x1E1E2E,
                bg_surface_active: 0x313244,
                bg_surface_hover: 0x45475A,
                border_subtle: 0x313244,
                border_accent: 0x89B4FA,
                text_primary: 0xCDD6F4,
                text_secondary: 0xBAC2DE,
                text_muted: 0x7F849C,
                status_running: 0xA6E3A1,
                status_attention: 0xF9E2AF,
                status_stopped: 0x7F849C,
                status_error: 0xF38BA8,
                context_warn: 0xFAB387,
                accent_primary: 0x3B5998,
                accent_primary_hover: 0x4B6CB7,
                terminal_bg: 0x11111B,
                terminal_fg: 0xCDD6F4,
                terminal_cursor: 0x89B4FA,
            },
            ThemePreset::TokyoNight => Self {
                bg_window: 0x16161E,
                bg_panel: 0x1A1B26,
                bg_surface: 0x24283B,
                bg_surface_active: 0x2F3549,
                bg_surface_hover: 0x292E42,
                border_subtle: 0x333A52,
                border_accent: 0x7AA2F7,
                text_primary: 0xC0CAF5,
                text_secondary: 0x9AA5CE,
                text_muted: 0x6B7499,
                status_running: 0x9ECE6A,
                status_attention: 0xE0AF68,
                status_stopped: 0x6B7499,
                status_error: 0xF7768E,
                context_warn: 0xFF9E64,
                accent_primary: 0x3D59A1,
                accent_primary_hover: 0x4E6EC2,
                terminal_bg: 0x16161E,
                terminal_fg: 0xC0CAF5,
                terminal_cursor: 0x7AA2F7,
            },
            ThemePreset::MonochromeDark => Self {
                bg_window: 0x0A0A0A,
                bg_panel: 0x121212,
                bg_surface: 0x1C1C1C,
                bg_surface_active: 0x2A2A2A,
                bg_surface_hover: 0x242424,
                border_subtle: 0x2E2E2E,
                border_accent: 0xE5E5E5,
                text_primary: 0xF5F5F5,
                text_secondary: 0xB3B3B3,
                text_muted: 0x787878,
                status_running: 0xD4D4D4,
                status_attention: 0xFBBF24,
                status_stopped: 0x737373,
                status_error: 0xEF4444,
                context_warn: 0xFB923C,
                accent_primary: 0x404040,
                accent_primary_hover: 0x525252,
                terminal_bg: 0x0A0A0A,
                terminal_fg: 0xF2F2F2,
                terminal_cursor: 0xFFFFFF,
            },
            ThemePreset::SlateLight => Self {
                bg_window: 0xF8FAFC,
                bg_panel: 0xF1F5F9,
                bg_surface: 0xFFFFFF,
                bg_surface_active: 0xE2E8F0,
                bg_surface_hover: 0xE2E8F0,
                border_subtle: 0xCBD5E1,
                border_accent: 0x2563EB,
                text_primary: 0x0F172A,
                text_secondary: 0x334155,
                text_muted: 0x64748B,
                status_running: 0x059669,
                status_attention: 0xD97706,
                status_stopped: 0x64748B,
                status_error: 0xDC2626,
                context_warn: 0xC2410C,
                // Soft sky-blue primary button surface keeps high contrast (>= 9:1) under dark `text_primary`.
                accent_primary: 0x93C5FD,
                accent_primary_hover: 0x60A5FA,
                terminal_bg: 0xFFFFFF,
                terminal_fg: 0x0F172A,
                terminal_cursor: 0x2563EB,
            },
            ThemePreset::MonochromeLight => Self {
                bg_window: 0xFAFAFA,
                bg_panel: 0xF2F2F2,
                bg_surface: 0xFFFFFF,
                bg_surface_active: 0xE5E5E5,
                bg_surface_hover: 0xEBEBEB,
                border_subtle: 0xD4D4D4,
                border_accent: 0x171717,
                text_primary: 0x111111,
                text_secondary: 0x404040,
                text_muted: 0x6E6E6E,
                status_running: 0x262626,
                status_attention: 0xD97706,
                status_stopped: 0x737373,
                status_error: 0xDC2626,
                context_warn: 0xC2410C,
                accent_primary: 0xD4D4D4,
                accent_primary_hover: 0xBFBFBF,
                terminal_bg: 0xFAFAFA,
                terminal_fg: 0x111111,
                terminal_cursor: 0x171717,
            },
        }
    }

    /// Resolves `preset` with an optional custom `attention_color` applied onto `status_attention` (`RULE-027`).
    ///
    /// Leaves `status_error` untouched so error cues always highlight in red.
    pub const fn resolve(preset: ThemePreset, attention_color: Option<u32>) -> Self {
        Self::from_preset(preset).with_attention_color(attention_color)
    }

    /// Returns a copy of this palette with `status_attention` replaced when `attention_color` is `Some`.
    pub const fn with_attention_color(mut self, attention_color: Option<u32>) -> Self {
        if let Some(color) = attention_color {
            self.status_attention = color & 0x00FF_FFFF;
        }
        self
    }

    /// Updates a single named color token, returning `false` if `token` is unrecognized.
    pub(crate) fn set_token(&mut self, token: &str, color: u32) -> bool {
        match token {
            "bg_window" => self.bg_window = color,
            "bg_panel" => self.bg_panel = color,
            "bg_surface" => self.bg_surface = color,
            "bg_surface_active" => self.bg_surface_active = color,
            "bg_surface_hover" => self.bg_surface_hover = color,
            "border_subtle" => self.border_subtle = color,
            "border_accent" => self.border_accent = color,
            "text_primary" => self.text_primary = color,
            "text_secondary" => self.text_secondary = color,
            "text_muted" => self.text_muted = color,
            "status_running" => self.status_running = color,
            "status_attention" => self.status_attention = color,
            "status_stopped" => self.status_stopped = color,
            "status_error" => self.status_error = color,
            "context_warn" => self.context_warn = color,
            "accent_primary" => self.accent_primary = color,
            "accent_primary_hover" => self.accent_primary_hover = color,
            "terminal_bg" => self.terminal_bg = color,
            "terminal_fg" => self.terminal_fg = color,
            "terminal_cursor" => self.terminal_cursor = color,
            _ => return false,
        }
        true
    }

    /// Returns a copy of this palette with every validated token in `overrides` applied.
    pub fn with_overrides(mut self, overrides: &ThemeOverrides) -> Self {
        for (token, &color) in &overrides.tokens {
            let _ = self.set_token(token, color);
        }
        self
    }

    /// Serializes the active palette tokens to `#RRGGBB` strings for MCP tool responses.
    pub fn to_json(&self) -> JsonValue {
        let pairs: [(&str, u32); 20] = [
            ("bg_window", self.bg_window),
            ("bg_panel", self.bg_panel),
            ("bg_surface", self.bg_surface),
            ("bg_surface_active", self.bg_surface_active),
            ("bg_surface_hover", self.bg_surface_hover),
            ("border_subtle", self.border_subtle),
            ("border_accent", self.border_accent),
            ("text_primary", self.text_primary),
            ("text_secondary", self.text_secondary),
            ("text_muted", self.text_muted),
            ("status_running", self.status_running),
            ("status_attention", self.status_attention),
            ("status_stopped", self.status_stopped),
            ("status_error", self.status_error),
            ("context_warn", self.context_warn),
            ("accent_primary", self.accent_primary),
            ("accent_primary_hover", self.accent_primary_hover),
            ("terminal_bg", self.terminal_bg),
            ("terminal_fg", self.terminal_fg),
            ("terminal_cursor", self.terminal_cursor),
        ];
        let map = pairs
            .into_iter()
            .map(|(name, color)| {
                (
                    name.to_string(),
                    JsonValue::String(format_hex_rgb_color(color)),
                )
            })
            .collect();
        JsonValue::Object(map)
    }
}

/// Validated per-token `#RRGGBB` color overrides supplied to `set_theme`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeOverrides {
    tokens: BTreeMap<String, u32>,
}

impl ThemeOverrides {
    /// Returns `true` when no color overrides are specified.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Parses and validates a JSON object mapping known color token names to `#RRGGBB` hex strings.
    pub(crate) fn from_json_object(
        map: &BTreeMap<String, JsonValue>,
    ) -> Result<Self, ControlError> {
        let mut probe = ThemeColors::default();
        let mut tokens = BTreeMap::new();
        for (key, value) in map {
            let Some(hex_str) = value.as_str() else {
                return Err(ControlError::InvalidParams {
                    tool: "set_theme".into(),
                    message: format!("override `{key}` must be a #RRGGBB hex string"),
                });
            };
            let color = parse_hex_rgb(hex_str)?;
            if !probe.set_token(key, color) {
                return Err(ControlError::InvalidParams {
                    tool: "set_theme".into(),
                    message: format!("unknown theme color token `{key}`"),
                });
            }
            tokens.insert(key.clone(), color);
        }
        Ok(Self { tokens })
    }

    /// Serializes validated overrides back to a JSON object for control socket proxying.
    pub(crate) fn to_json_object(&self) -> BTreeMap<String, JsonValue> {
        self.tokens
            .iter()
            .map(|(name, &color)| (name.clone(), JsonValue::String(format_hex_rgb_color(color))))
            .collect()
    }
}

/// Parses a strict 6-digit `#RRGGBB` (or `RRGGBB`) ASCII hex color into a 24-bit `u32` (`RULE-027`).
pub fn parse_hex_rgb_color(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Formats a 24-bit RGB integer as an uppercase `#RRGGBB` string (`RULE-027`).
pub fn format_hex_rgb_color(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00FF_FFFF)
}

/// Parses a `#RRGGBB` hex string for `set_theme`, returning a typed `ControlError::InvalidParams` on invalid input.
fn parse_hex_rgb(raw: &str) -> Result<u32, ControlError> {
    parse_hex_rgb_color(raw).ok_or_else(|| ControlError::InvalidParams {
        tool: "set_theme".into(),
        message: format!("invalid RGB hex color `{raw}` (expected #RRGGBB)"),
    })
}
