use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::control::ControlError;
use crate::json::{JsonValue, parse_json};

/// Canonical shared OwO Line themes catalog embedded directly from `.owo-spec/themes/themes.json`.
const EMBEDDED_SHARED_THEMES_JSON: &str = include_str!("../../../.owo-spec/themes/themes.json");

/// Emergency all-zero fallback palette used only if embedded `themes.json` fails to parse (prevented by unit tests).
const FALLBACK_EMPTY_PALETTE: ThemeColors = ThemeColors {
    canvas_bg: 0,
    bg_window: 0,
    bg_panel: 0,
    bg_surface: 0,
    bg_surface_active: 0,
    bg_surface_hover: 0,
    border_subtle: 0,
    border_accent: 0,
    text_primary: 0,
    text_secondary: 0,
    text_muted: 0,
    status_running: 0,
    status_attention: 0,
    status_stopped: 0,
    status_error: 0,
    context_warn: 0,
    accent_primary: 0,
    accent_primary_hover: 0,
    helper_accent: 0,
    helper_text: 0,
    terminal_bg: 0,
    terminal_fg: 0,
    terminal_cursor: 0,
};

/// Process-wide cache of all 9 curated `ThemeColors` parsed once from `.owo-spec/themes/themes.json`.
static EMBEDDED_THEME_PALETTES: OnceLock<[ThemeColors; ThemePreset::ALL.len()]> = OnceLock::new();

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
            "gruvbox" | "gruvbox-dark" => Ok(Self::Gruvbox),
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

    /// Canonical snake_case preset ID matching `.owo-spec/themes/themes.json` and `owo.toml` `[theme].preset`.
    pub const fn spec_id(self) -> &'static str {
        match self {
            Self::OwoBrass => "owo_brass",
            Self::Midnight => "midnight",
            Self::Nord => "nord",
            Self::Gruvbox => "gruvbox",
            Self::Catppuccin => "catppuccin",
            Self::TokyoNight => "tokyo_night",
            Self::MonochromeDark => "monochrome_dark",
            Self::SlateLight => "slate_light",
            Self::MonochromeLight => "monochrome_light",
        }
    }

    /// Parses a strict canonical snake_case preset ID from `.owo-spec/themes/themes.json`.
    fn from_spec_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.spec_id() == id)
    }

    /// Stable array index into `ThemePreset::ALL` and the cached palette table.
    const fn index(self) -> usize {
        self as usize
    }
}

/// Complete live RGB color palette applied across every OwO Mux GPUI Panel and terminal canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    /// Recessed outer canvas backdrop behind the 3×3 Inset Canvas Grid cards.
    pub canvas_bg: u32,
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
    /// OwO Helper role accent hue (glyph, active tile, and Row 2 Col 3 `--purple-border` base).
    pub helper_accent: u32,
    /// OwO Helper accent foreground text meeting WCAG AA contrast across dark and light surfaces.
    pub helper_text: u32,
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
    /// Returns the curated `ThemeColors` for `preset`, parsed once and cached from `.owo-spec/themes/themes.json`.
    pub fn from_preset(preset: ThemePreset) -> Self {
        embedded_theme_palettes()[preset.index()]
    }

    /// Resolves `preset` with an optional custom `attention_color` applied onto `status_attention` (`RULE-027`).
    ///
    /// Leaves `status_error` untouched so error cues always highlight in red.
    pub fn resolve(preset: ThemePreset, attention_color: Option<u32>) -> Self {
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
            "canvas_bg" => self.canvas_bg = color,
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
            "helper_accent" => self.helper_accent = color,
            "helper_text" => self.helper_text = color,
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
        let pairs: [(&str, u32); 23] = [
            ("canvas_bg", self.canvas_bg),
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
            ("helper_accent", self.helper_accent),
            ("helper_text", self.helper_text),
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

/// Parses and validates all 9 built-in `ThemeColors` palettes from an OwO Spec `themes.json` document.
pub fn parse_shared_themes_json(
    input: &str,
) -> Result<[ThemeColors; ThemePreset::ALL.len()], ControlError> {
    let root = parse_json(input)?;
    let Some(presets) = root.get("presets").and_then(JsonValue::as_array) else {
        return Err(ControlError::ParseError(
            "themes.json must contain a top-level `presets` array".into(),
        ));
    };

    let mut slots: [Option<ThemeColors>; ThemePreset::ALL.len()] = [None; ThemePreset::ALL.len()];
    for entry in presets {
        let Some(entry_obj) = entry.as_object() else {
            return Err(ControlError::ParseError(
                "each entry in themes.json `presets` must be an object".into(),
            ));
        };
        let Some(id) = entry_obj.get("id").and_then(JsonValue::as_str) else {
            return Err(ControlError::ParseError(
                "each preset in themes.json must specify a string `id`".into(),
            ));
        };
        let Some(preset) = ThemePreset::from_spec_id(id) else {
            return Err(ControlError::ParseError(format!(
                "unrecognized preset id `{id}` in themes.json"
            )));
        };
        let slot_idx = preset.index();
        if slots[slot_idx].is_some() {
            return Err(ControlError::ParseError(format!(
                "duplicate preset id `{id}` in themes.json"
            )));
        }

        let Some(colors_obj) = entry_obj.get("colors").and_then(JsonValue::as_object) else {
            return Err(ControlError::ParseError(format!(
                "preset `{id}` is missing a `colors` object in themes.json"
            )));
        };

        let bg_window = parse_required_hex_token(colors_obj, id, "bg_window")?;
        slots[slot_idx] = Some(ThemeColors {
            canvas_bg: parse_required_hex_token(colors_obj, id, "canvas_bg")?,
            bg_window,
            bg_panel: parse_required_hex_token(colors_obj, id, "bg_panel")?,
            bg_surface: parse_required_hex_token(colors_obj, id, "bg_surface")?,
            bg_surface_active: parse_required_hex_token(colors_obj, id, "bg_surface_active")?,
            bg_surface_hover: parse_required_hex_token(colors_obj, id, "bg_surface_hover")?,
            border_subtle: parse_required_hex_token(colors_obj, id, "border_subtle")?,
            border_accent: parse_required_hex_token(colors_obj, id, "border_accent")?,
            text_primary: parse_required_hex_token(colors_obj, id, "text_primary")?,
            text_secondary: parse_required_hex_token(colors_obj, id, "text_secondary")?,
            text_muted: parse_required_hex_token(colors_obj, id, "text_muted")?,
            status_running: parse_required_hex_token(colors_obj, id, "status_running")?,
            status_attention: parse_required_hex_token(colors_obj, id, "status_attention")?,
            status_stopped: parse_required_hex_token(colors_obj, id, "status_stopped")?,
            status_error: parse_required_hex_token(colors_obj, id, "status_error")?,
            context_warn: parse_required_hex_token(colors_obj, id, "context_warn")?,
            accent_primary: parse_required_hex_token(colors_obj, id, "accent_primary")?,
            accent_primary_hover: parse_required_hex_token(colors_obj, id, "accent_primary_hover")?,
            helper_accent: parse_required_hex_token(colors_obj, id, "helper_accent")?,
            helper_text: parse_required_hex_token(colors_obj, id, "helper_text")?,
            terminal_bg: parse_required_hex_token(colors_obj, id, "terminal_bg")?,
            terminal_fg: parse_required_hex_token(colors_obj, id, "terminal_fg")?,
            terminal_cursor: parse_required_hex_token(colors_obj, id, "terminal_cursor")?,
        });
    }

    let mut out = [FALLBACK_EMPTY_PALETTE; ThemePreset::ALL.len()];
    for (idx, preset) in ThemePreset::ALL.into_iter().enumerate() {
        let Some(palette) = slots[idx] else {
            return Err(ControlError::ParseError(format!(
                "themes.json is missing required preset `{}`",
                preset.spec_id()
            )));
        };
        out[idx] = palette;
    }
    Ok(out)
}

/// Parses and validates all 9 built-in `ThemeColors` palettes from the embedded `.owo-spec/themes/themes.json`.
pub fn load_embedded_shared_themes() -> Result<[ThemeColors; ThemePreset::ALL.len()], ControlError>
{
    parse_shared_themes_json(EMBEDDED_SHARED_THEMES_JSON)
}

/// Extracts and validates one strict `#RRGGBB` color token from a preset's `colors` object.
fn parse_required_hex_token(
    colors: &BTreeMap<String, JsonValue>,
    preset_id: &str,
    token: &str,
) -> Result<u32, ControlError> {
    let Some(raw) = colors.get(token).and_then(JsonValue::as_str) else {
        return Err(ControlError::ParseError(format!(
            "preset `{preset_id}` is missing string token `colors.{token}` in themes.json"
        )));
    };
    if !raw.starts_with('#') || raw.len() != 7 {
        return Err(ControlError::ParseError(format!(
            "preset `{preset_id}` has invalid hex color `{raw}` for `colors.{token}` (expected #RRGGBB)"
        )));
    }
    parse_hex_rgb_color(raw).ok_or_else(|| {
        ControlError::ParseError(format!(
            "preset `{preset_id}` has invalid hex color `{raw}` for `colors.{token}` (expected #RRGGBB)"
        ))
    })
}

/// Returns the lazily initialized palette table parsed from `EMBEDDED_SHARED_THEMES_JSON`.
fn embedded_theme_palettes() -> &'static [ThemeColors; ThemePreset::ALL.len()] {
    EMBEDDED_THEME_PALETTES.get_or_init(|| match load_embedded_shared_themes() {
        Ok(palettes) => palettes,
        Err(err) => {
            eprintln!("owo-mux: failed to parse embedded .owo-spec/themes/themes.json: {err}");
            [FALLBACK_EMPTY_PALETTE; ThemePreset::ALL.len()]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb_channel_luminance(byte: u8) -> f64 {
        let s = f64::from(byte) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(hex: u32) -> f64 {
        let r = ((hex >> 16) & 0xFF) as u8;
        let g = ((hex >> 8) & 0xFF) as u8;
        let b = (hex & 0xFF) as u8;
        0.2126 * srgb_channel_luminance(r)
            + 0.7152 * srgb_channel_luminance(g)
            + 0.0722 * srgb_channel_luminance(b)
    }

    fn contrast_ratio(fg: u32, bg: u32) -> f64 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_nine_presets_satisfy_wcag_aa_text_and_accent_contrast() {
        for preset in ThemePreset::ALL {
            let c = ThemeColors::from_preset(preset);
            for (bg_name, bg) in [
                ("bg_window", c.bg_window),
                ("bg_panel", c.bg_panel),
                ("bg_surface", c.bg_surface),
                ("bg_surface_active", c.bg_surface_active),
            ] {
                let primary = contrast_ratio(c.text_primary, bg);
                assert!(
                    primary >= 4.5,
                    "{preset:?} text_primary on {bg_name} contrast {primary:.2}:1 < 4.5:1"
                );
                let secondary = contrast_ratio(c.text_secondary, bg);
                assert!(
                    secondary >= 4.5,
                    "{preset:?} text_secondary on {bg_name} contrast {secondary:.2}:1 < 4.5:1"
                );
                let border_accent = contrast_ratio(c.border_accent, bg);
                assert!(
                    border_accent >= 3.0,
                    "{preset:?} border_accent on {bg_name} contrast {border_accent:.2}:1 < 3.0:1"
                );
                let accent = contrast_ratio(c.accent_primary, bg);
                assert!(
                    accent >= 3.0,
                    "{preset:?} accent_primary on {bg_name} contrast {accent:.2}:1 < 3.0:1"
                );
            }
            for (bg_name, bg) in [("bg_window", c.bg_window), ("bg_panel", c.bg_panel)] {
                let muted = contrast_ratio(c.text_muted, bg);
                assert!(
                    muted >= 4.5,
                    "{preset:?} text_muted on {bg_name} contrast {muted:.2}:1 < 4.5:1"
                );
            }
        }
    }
}
