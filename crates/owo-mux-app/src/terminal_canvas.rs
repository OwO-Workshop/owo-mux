use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, Font, FontFeatures, FontId, FontStyle, FontWeight, GlyphId, Hsla,
    PaintQuad, Pixels, Point, ScrollDelta, ScrollWheelEvent, ShapedLine, SharedString, Size,
    TextRun, TouchPhase, UnderlineStyle, Window, fill, outline, point, px, rgb, size,
};
use owo_mux_core::{
    ABSENT_ROW_ID, AnchoredSelection, DEFAULT_MOUSE_SCROLL_MULTIPLIER, DEFAULT_TERMINAL_BG,
    DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, DEFAULT_TERMINAL_FONT_SIZE_PX,
    DEFAULT_TERMINAL_LINE_HEIGHT_PX, MAX_TERMINAL_PADDING_PX, SessionId, SmartCopyTarget,
    TerminalCell, TerminalCellPoint, TerminalCellStyle, TerminalCursorStyle, TerminalGridGeometry,
    TerminalLinkSpan, TerminalMouseButton, TerminalMouseSurface, TerminalPalette,
    TerminalPalettePreset, TerminalRgb, TerminalRowMeta, TerminalScrollback,
    TerminalScrollbackPoint, TerminalSelection, TerminalSelectionMode, TerminalSettings,
    TerminalSize, TerminalSnapshot, ThemeColors, extract_selected_text, hit_test_terminal_cell,
};
#[cfg(test)]
use owo_mux_core::{is_safe_openable_url, resolve_smart_copy_target};

use crate::theme::{
    TERMINAL_CONTEXT_MENU_HEIGHT_PX, TERMINAL_CONTEXT_MENU_MARGIN_PX,
    TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX, TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX,
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX, TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
    TerminalSelectionColors, WCAG_LUMINANCE_OFFSET, contrasting_foreground_for_bg, is_light_rgb,
    linear_to_srgb_channel, linear_to_srgb_channel_ceil, relative_luminance, rgb_from_u32,
    srgb_channel_to_linear, terminal_selection_colors_with_overrides, wcag_contrast_ratio,
};

/// Default monospace font family on macOS for terminal cells.
pub const TERMINAL_FONT_FAMILY: &str = "Menlo";
/// Terminal font size in logical pixels (standard crisp Retina terminal size).
pub const TERMINAL_FONT_SIZE_PX: f32 = DEFAULT_TERMINAL_FONT_SIZE_PX as f32;
/// Terminal line height in logical pixels (~1.46x font size for comfortable line spacing).
pub const TERMINAL_LINE_HEIGHT_PX: f32 = DEFAULT_TERMINAL_LINE_HEIGHT_PX;
/// Inner horizontal/vertical padding around the terminal cell grid.
pub const TERMINAL_PADDING_PX: f32 = 10.0;
/// Maximum lines scrolled per wheel event to keep viewport updates bounded and overflow-safe.
pub const MAX_SCROLL_LINES_PER_EVENT: isize = 200;
/// Fraction of a terminal line height required to emit one discrete wheel report in mouse-tracking mode.
const MOUSE_TRACKING_SCROLL_STEP_FACTOR: f32 = 0.5;
/// Fallback monospace advance width when CoreText reports zero width.
const FALLBACK_CELL_WIDTH_PX: f32 = 7.8;
/// Most lines one autoscroll tick scrolls a selection drag.
const MAX_DRAG_AUTOSCROLL_LINES: usize = 5;
/// Smallest edge zone inside the canvas that starts drag autoscroll when the vertical padding is thinner (Alacritty uses 5 px).
const MIN_DRAG_AUTOSCROLL_EDGE_PX: f32 = 5.0;
/// Minimum terminal grid width in columns.
const MIN_TERMINAL_COLS: u16 = 1;
/// Minimum terminal grid height in rows.
const MIN_TERMINAL_ROWS: u16 = 1;
/// Maximum terminal grid columns clamped against pathological window bounds.
const MAX_TERMINAL_COLS: u16 = 512;
/// Maximum terminal grid rows clamped against pathological window bounds.
const MAX_TERMINAL_ROWS: u16 = 256;
/// Maximum pixel dimension for a single glyph cell when reporting `winsize`.
const MAX_CELL_DIMENSION_PX: f32 = 256.0;
/// Maximum logical canvas pixel dimension passed to `TerminalMouseSurface` (fits comfortably in `u16` / Retina 16K bounds).
const MAX_MOUSE_SURFACE_DIMENSION_PX: f32 = 65_535.0;
/// Alpha opacity of the focused block cursor so the character underneath stays legible.
const FOCUSED_CURSOR_OPACITY: f32 = 0.65;
/// Minimum allowed focused cursor opacity (`10%`).
const MIN_CURSOR_OPACITY: f32 = 0.1;
/// Maximum allowed focused cursor opacity (`100%`).
const MAX_CURSOR_OPACITY: f32 = 1.0;
/// Opacity threshold at or above which a `Block` cursor is treated as opaque and repaints the covered cell glyph.
const OPAQUE_CURSOR_OPACITY_THRESHOLD: f32 = 0.99;
/// Logical width in pixels of the vertical `Bar` cursor.
const CURSOR_BAR_WIDTH_PX: f32 = 2.0;
/// Logical height in pixels of the horizontal `Underline` cursor.
const CURSOR_UNDERLINE_HEIGHT_PX: f32 = 2.0;
/// Maximum WCAG 2.1 contrast ratio ceiling (pure black against pure white).
const MAX_WCAG_CONTRAST_RATIO: f64 = 21.0;
/// FNV-1a 64-bit offset basis for fast stack-only font-configuration cache fingerprints.
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime multiplier.
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Pure black RGB constant returned when maximum contrast tightening bottoms out on light backgrounds.
const PURE_BLACK_RGB: TerminalRgb = TerminalRgb { r: 0, g: 0, b: 0 };
/// Pure white RGB constant returned when maximum contrast lightening tops out on dark backgrounds.
const PURE_WHITE_RGB: TerminalRgb = TerminalRgb {
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
/// Underline stroke thickness in logical pixels.
const UNDERLINE_THICKNESS_PX: f32 = 1.0;
/// Accent underline stroke thickness in logical pixels for a `Cmd`-hovered terminal link.
const HOVERED_LINK_UNDERLINE_THICKNESS_PX: f32 = 1.5;
/// Maximum cached shaped terminal rows retained across frames and Session switches (~8x a 65-row 4K viewport).
pub const MAX_SHAPED_ROW_CACHE_ENTRIES: usize = 512;
/// First printable non-space ASCII byte cached in the L1-resident direct-glyph table (`'!'`).
const ASCII_DIRECT_FIRST_BYTE: u8 = b'!';
/// Last printable non-space ASCII byte cached in the L1-resident direct-glyph table (`'~'`).
const ASCII_DIRECT_LAST_BYTE: u8 = b'~';
/// Number of printable non-space ASCII glyphs (`'!'..='~'`) stored per `(bold, italic)` face.
pub const ASCII_DIRECT_GLYPH_COUNT: usize =
    (ASCII_DIRECT_LAST_BYTE - ASCII_DIRECT_FIRST_BYTE + 1) as usize;
/// Number of monospace style variants (`regular`, `italic`, `bold`, `bold_italic`).
const ASCII_STYLE_VARIANT_COUNT: usize = 4;
/// Byte stride between adjacent printable ASCII characters in the space-separated probe string (`"c "` -> 2 bytes).
const ASCII_PROBE_STRIDE: usize = 2;
/// Byte length of the space-separated printable ASCII probe (`"! \" # ... ~"`), preventing cross-glyph ligatures.
const ASCII_PROBE_LEN: usize = ASCII_DIRECT_GLYPH_COUNT * ASCII_PROBE_STRIDE - 1;
/// Underline descent ratio matching GPUI 0.2.2 `ShapedLine::paint` (`descent * 0.618`).
const GPUI_UNDERLINE_DESCENT_RATIO: f32 = 0.618;
/// Fallback ascent fraction of `font_size` when an underlined-blank-only row has no font metrics.
const FALLBACK_ASCENT_RATIO: f32 = 0.8;
/// Fallback descent fraction of `font_size` when an underlined-blank-only row has no font metrics.
const FALLBACK_DESCENT_RATIO: f32 = 0.2;
/// Minimum contiguous blank run inside a fallback narrow segment that splits it before `shape_line`.
const MIN_INTERNAL_BLANK_GAP_TO_SPLIT: usize = 2;
/// Minimum WCAG 2.1 AA contrast ratio enforced for ANSI foreground colors painted onto light terminal surfaces.
const LIGHT_SURFACE_MIN_CONTRAST_RATIO: f64 = 4.5;
/// Maximum channel spread (`max - min`) treating an ANSI foreground as achromatic white/gray for clean lightness inversion on light surfaces.
const ACHROMATIC_CHROMA_THRESHOLD: u8 = 24;

/// Complete per-frame terminal typography, padding, cursor, contrast, and color-override configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalRenderConfig {
    /// Monospace font family name (default `"Menlo"`).
    pub font_family: SharedString,
    /// Active terminal font size in logical pixels.
    pub font_size_px: f32,
    /// Active terminal row line height in logical pixels.
    pub line_height_px: f32,
    /// Enables programming font ligatures (bypasses `AsciiGlyphTable` when `true`).
    pub font_ligatures: bool,
    /// Explicit OpenType feature overrides (`(tag, value)`), bypassing `AsciiGlyphTable` when non-empty.
    pub font_features: Vec<(String, u32)>,
    /// Horizontal inner terminal canvas padding in logical pixels (`0.0..=48.0`, default `10.0`).
    pub padding_x_px: f32,
    /// Vertical inner terminal canvas padding in logical pixels (`0.0..=48.0`, default `10.0`).
    pub padding_y_px: f32,
    /// Focused cursor fill opacity in `0.1..=1.0` (default `0.65`).
    pub cursor_opacity: f32,
    /// Optional explicit cursor color override.
    pub cursor_color: Option<TerminalRgb>,
    /// Optional explicit glyph color rendered on top of an opaque `Block` cursor.
    pub cursor_text_color: Option<TerminalRgb>,
    /// Active cursor blink visibility phase (`true` = drawn, `false` = hidden during blink-off half-period).
    pub cursor_blink_visible: bool,
    /// Minimum WCAG 2.1 contrast ratio (`1.0..=21.0`; `<= 1.0` keeps default light-surface `4.5:1` readability).
    pub minimum_contrast: f64,
    /// Optional explicit terminal canvas background color override.
    pub background_override: Option<TerminalRgb>,
    /// Optional explicit default terminal foreground color override.
    pub foreground_override: Option<TerminalRgb>,
    /// Optional explicit selection highlight background override.
    pub selection_bg_override: Option<TerminalRgb>,
    /// Optional explicit selection highlight foreground override.
    pub selection_fg_override: Option<TerminalRgb>,
}

impl Default for TerminalRenderConfig {
    fn default() -> Self {
        Self {
            font_family: SharedString::from(TERMINAL_FONT_FAMILY),
            font_size_px: TERMINAL_FONT_SIZE_PX,
            line_height_px: TERMINAL_LINE_HEIGHT_PX,
            font_ligatures: false,
            font_features: Vec::new(),
            padding_x_px: TERMINAL_PADDING_PX,
            padding_y_px: TERMINAL_PADDING_PX,
            cursor_opacity: FOCUSED_CURSOR_OPACITY,
            cursor_color: None,
            cursor_text_color: None,
            cursor_blink_visible: true,
            minimum_contrast: 1.0,
            background_override: None,
            foreground_override: None,
            selection_bg_override: None,
            selection_fg_override: None,
        }
    }
}

impl TerminalRenderConfig {
    /// Projects persisted `TerminalSettings` and active blink visibility into a per-frame `TerminalRenderConfig`.
    pub fn from_terminal_settings(settings: &TerminalSettings, cursor_blink_visible: bool) -> Self {
        let clean = settings.sanitized();
        let preset_spec = (clean.ansi_palette_preset != TerminalPalettePreset::ThemeDefault)
            .then(|| clean.ansi_palette_preset.spec());
        let selection_bg_override = clean
            .selection_background
            .or_else(|| preset_spec.map(|spec| spec.selection_bg))
            .map(TerminalRgb::from_u32);
        let selection_fg_override = clean
            .selection_foreground
            .or_else(|| preset_spec.and_then(|spec| spec.selection_fg))
            .map(TerminalRgb::from_u32);
        Self {
            font_family: SharedString::from(clean.font_family.clone()),
            font_size_px: f32::from(clean.font_size_px),
            line_height_px: clean.effective_line_height_px(),
            font_ligatures: clean.font_ligatures,
            font_features: clean.font_features,
            padding_x_px: f32::from(clean.padding_x_px),
            padding_y_px: f32::from(clean.padding_y_px),
            cursor_opacity: f32::from(clean.cursor_opacity_percent) / 100.0,
            cursor_color: clean.cursor_color.map(TerminalRgb::from_u32),
            cursor_text_color: clean.cursor_text_color.map(TerminalRgb::from_u32),
            cursor_blink_visible,
            minimum_contrast: f64::from(clean.minimum_contrast_tenths) / 10.0,
            background_override: clean.background_color.map(TerminalRgb::from_u32),
            foreground_override: clean.foreground_color.map(TerminalRgb::from_u32),
            selection_bg_override,
            selection_fg_override,
        }
    }

    /// Returns `true` when ligatures or explicit OpenType features require full CoreText shaping instead of `AsciiGlyphTable`.
    #[inline]
    pub fn uses_custom_shaping(&self) -> bool {
        self.font_ligatures || !self.font_features.is_empty()
    }

    /// Returns the sanitized font family name, falling back to `TERMINAL_FONT_FAMILY` when blank.
    #[inline]
    pub fn effective_font_family(&self) -> SharedString {
        if self.font_family.trim().is_empty() {
            SharedString::from(TERMINAL_FONT_FAMILY)
        } else {
            self.font_family.clone()
        }
    }

    /// Returns sanitized font size in logical pixels (`>= 1.0`).
    #[inline]
    pub fn sanitized_font_size_px(&self) -> f32 {
        finite_at_least(self.font_size_px, 1.0, TERMINAL_FONT_SIZE_PX)
    }

    /// Returns sanitized row line height in logical pixels (`>= 1.0`).
    #[inline]
    pub fn sanitized_line_height_px(&self) -> f32 {
        finite_at_least(self.line_height_px, 1.0, TERMINAL_LINE_HEIGHT_PX)
    }

    /// Returns clamped horizontal inner padding in logical pixels (`0.0..=48.0`).
    #[inline]
    pub fn sanitized_padding_x_px(&self) -> f32 {
        sanitize_padding_px(self.padding_x_px)
    }

    /// Returns clamped vertical inner padding in logical pixels (`0.0..=48.0`).
    #[inline]
    pub fn sanitized_padding_y_px(&self) -> f32 {
        sanitize_padding_px(self.padding_y_px)
    }

    /// Returns clamped focused cursor opacity (`0.1..=1.0`).
    #[inline]
    pub fn sanitized_cursor_opacity(&self) -> f32 {
        if self.cursor_opacity.is_finite() {
            self.cursor_opacity
                .clamp(MIN_CURSOR_OPACITY, MAX_CURSOR_OPACITY)
        } else {
            FOCUSED_CURSOR_OPACITY
        }
    }

    /// Returns clamped WCAG 2.1 minimum contrast ratio (`1.0..=21.0`).
    #[inline]
    pub fn sanitized_minimum_contrast(&self) -> f64 {
        if self.minimum_contrast.is_finite() {
            self.minimum_contrast.clamp(1.0, MAX_WCAG_CONTRAST_RATIO)
        } else {
            1.0
        }
    }

    /// Builds GPUI `FontFeatures` honoring `font_ligatures` and explicit OpenType feature overrides.
    pub fn gpui_font_features(&self) -> FontFeatures {
        if !self.font_ligatures && self.font_features.is_empty() {
            return FontFeatures::disable_ligatures();
        }
        let mut features = Vec::with_capacity(self.font_features.len() + 2);
        let has_tag = |target: &str| self.font_features.iter().any(|(tag, _)| tag == target);
        let default_lig = u32::from(self.font_ligatures);
        if !has_tag("calt") {
            features.push(("calt".to_string(), default_lig));
        }
        if !has_tag("liga") {
            features.push(("liga".to_string(), default_lig));
        }
        for (tag, value) in &self.font_features {
            features.push((tag.clone(), *value));
        }
        FontFeatures(Arc::new(features))
    }

    /// Computes a deterministic 64-bit hash of the configured font family name.
    #[inline]
    pub fn font_family_hash(&self) -> u64 {
        let family = if self.font_family.trim().is_empty() {
            TERMINAL_FONT_FAMILY
        } else {
            self.font_family.as_ref()
        };
        fnv1a_bytes(FNV1A_OFFSET_BASIS, family.as_bytes())
    }

    /// Computes a deterministic 64-bit hash of `(font_family, font_ligatures, font_features)`.
    #[inline]
    pub fn font_config_hash(&self) -> u64 {
        let mut hash = self.font_family_hash();
        hash = fnv1a_bytes(hash, &[u8::from(self.font_ligatures)]);
        for (tag, value) in &self.font_features {
            hash = fnv1a_bytes(hash, tag.as_bytes());
            hash = fnv1a_bytes(hash, &value.to_le_bytes());
        }
        hash
    }

    /// Resolves terminal text selection highlight colors applying any configured BG/FG overrides.
    pub fn resolved_selection_colors(&self, theme_colors: ThemeColors) -> TerminalSelectionColors {
        terminal_selection_colors_with_overrides(
            theme_colors,
            self.selection_bg_override.map(TerminalRgb::to_u32),
            self.selection_fg_override.map(TerminalRgb::to_u32),
        )
    }
}

/// Folds `bytes` into a running 64-bit FNV-1a hash with zero heap allocations.
#[inline]
fn fnv1a_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

/// Returns `raw` when finite and `>= min`, otherwise `default`.
#[inline]
fn finite_at_least(raw: f32, min: f32, default: f32) -> f32 {
    if raw.is_finite() && raw >= min {
        raw
    } else {
        default
    }
}

/// Sanitizes a logical inner canvas padding value into `[0.0, MAX_TERMINAL_PADDING_PX]`.
#[inline]
fn sanitize_padding_px(raw: f32) -> f32 {
    if raw.is_finite() && raw >= 0.0 {
        raw.min(f32::from(MAX_TERMINAL_PADDING_PX))
    } else {
        TERMINAL_PADDING_PX
    }
}

/// Resolves the effective terminal surface palette from `snapshot_palette` and the active `theme_colors` (`RULE-027`).
///
/// Replaces unmodified backend defaults (`DEFAULT_TERMINAL_*`) with the active theme's `terminal_bg`,
/// `terminal_fg`, and `terminal_cursor` while preserving explicit OSC 10/11/12 overrides emitted by TUI apps.
pub fn resolve_terminal_surface_palette(
    snapshot_palette: TerminalPalette,
    theme_colors: ThemeColors,
) -> TerminalPalette {
    let default_bg = if snapshot_palette.default_bg == DEFAULT_TERMINAL_BG {
        rgb_from_u32(theme_colors.terminal_bg)
    } else {
        snapshot_palette.default_bg
    };
    let default_fg = if snapshot_palette.default_fg == DEFAULT_TERMINAL_FG {
        rgb_from_u32(theme_colors.terminal_fg)
    } else {
        snapshot_palette.default_fg
    };
    let cursor = match snapshot_palette.cursor {
        Some(c) if c == DEFAULT_TERMINAL_CURSOR => Some(rgb_from_u32(theme_colors.terminal_cursor)),
        None => Some(rgb_from_u32(theme_colors.terminal_cursor)),
        Some(custom) => Some(custom),
    };
    TerminalPalette {
        default_fg,
        default_bg,
        cursor,
    }
}

/// Resolves the effective terminal surface palette layering explicit `TerminalRenderConfig` color overrides.
pub fn resolve_terminal_surface_palette_with_config(
    snapshot_palette: TerminalPalette,
    theme_colors: ThemeColors,
    render_config: &TerminalRenderConfig,
) -> TerminalPalette {
    let base = resolve_terminal_surface_palette(snapshot_palette, theme_colors);
    TerminalPalette {
        default_fg: render_config.foreground_override.unwrap_or(base.default_fg),
        default_bg: render_config.background_override.unwrap_or(base.default_bg),
        cursor: render_config.cursor_color.or(base.cursor),
    }
}

/// Adjusts an explicit ANSI foreground `fg` so bright dark-theme ANSI colors meet WCAG AA (`>= 4.5:1`) on light terminal surfaces.
///
/// Dark surfaces return `fg` unchanged. On light surfaces (`is_light_rgb(bg)`), already-dark colors
/// pass through untouched, achromatic light grays/white invert cleanly, and bright chromatic colors
/// darken proportionally in linear sRGB while preserving hue.
pub fn resolve_readable_terminal_fg(
    fg: TerminalRgb,
    bg: TerminalRgb,
    default_fg: TerminalRgb,
) -> TerminalRgb {
    resolve_readable_terminal_fg_with_min_contrast(fg, bg, default_fg, 1.0)
}

/// Adjusts `fg` against `bg` to satisfy `minimum_contrast` (`1.0..=21.0`) on both light and dark surfaces.
///
/// When `minimum_contrast <= 1.0` (or non-finite), preserves the default `4.5:1` readability adjustment on
/// light backgrounds while returning `fg` unchanged on dark backgrounds. When `minimum_contrast > 1.0`,
/// darkens `fg` on light backgrounds and lightens `fg` on dark backgrounds until the requested WCAG ratio
/// is met or the pure black/white ceiling is reached.
pub fn resolve_readable_terminal_fg_with_min_contrast(
    fg: TerminalRgb,
    bg: TerminalRgb,
    default_fg: TerminalRgb,
    minimum_contrast: f64,
) -> TerminalRgb {
    let explicit_min = minimum_contrast.is_finite() && minimum_contrast > 1.0;
    let light_bg = is_light_rgb(bg);
    if !explicit_min && !light_bg {
        return fg;
    }

    let target_ratio = if explicit_min {
        minimum_contrast.clamp(1.0, MAX_WCAG_CONTRAST_RATIO)
    } else {
        LIGHT_SURFACE_MIN_CONTRAST_RATIO
    };

    if explicit_min && wcag_contrast_ratio(fg, bg) >= target_ratio {
        return fg;
    }

    let bg_lum = relative_luminance(bg);
    if light_bg {
        let max_fg_lum = (bg_lum + WCAG_LUMINANCE_OFFSET) / target_ratio - WCAG_LUMINANCE_OFFSET;
        let dark_fallback = if explicit_min {
            PURE_BLACK_RGB
        } else {
            default_fg
        };
        if max_fg_lum <= 0.0 {
            return dark_fallback;
        }
        let fg_lum = relative_luminance(fg);
        if fg_lum <= max_fg_lum {
            return fg;
        }
        let max_channel = fg.r.max(fg.g).max(fg.b);
        let min_channel = fg.r.min(fg.g).min(fg.b);
        if max_channel.saturating_sub(min_channel) < ACHROMATIC_CHROMA_THRESHOLD {
            let inverted = TerminalRgb {
                r: u8::MAX - fg.r,
                g: u8::MAX - fg.g,
                b: u8::MAX - fg.b,
            };
            let inv_lum = relative_luminance(inverted);
            if inv_lum <= max_fg_lum {
                return inverted;
            }
            return scale_rgb_linear_to_luminance(inverted, inv_lum, max_fg_lum, dark_fallback);
        }
        return scale_rgb_linear_to_luminance(fg, fg_lum, max_fg_lum, dark_fallback);
    }

    let min_fg_lum = target_ratio * (bg_lum + WCAG_LUMINANCE_OFFSET) - WCAG_LUMINANCE_OFFSET;
    if min_fg_lum >= 1.0 {
        return PURE_WHITE_RGB;
    }
    lighten_rgb_linear_to_luminance(fg, min_fg_lum)
}

/// Darkens `color` proportionally in linear sRGB so its relative luminance does not exceed `target_lum` (`RULE-027`).
fn scale_rgb_linear_to_luminance(
    color: TerminalRgb,
    current_lum: f64,
    target_lum: f64,
    fallback: TerminalRgb,
) -> TerminalRgb {
    if !current_lum.is_finite() || current_lum <= 0.0 {
        return fallback;
    }
    let scale = (target_lum / current_lum).clamp(0.0, 1.0);
    TerminalRgb {
        r: linear_to_srgb_channel(srgb_channel_to_linear(color.r) * scale),
        g: linear_to_srgb_channel(srgb_channel_to_linear(color.g) * scale),
        b: linear_to_srgb_channel(srgb_channel_to_linear(color.b) * scale),
    }
}

/// Lightens `color` in linear sRGB so its relative luminance reaches at least `target_lum`, preserving hue when possible (`RULE-027`).
fn lighten_rgb_linear_to_luminance(color: TerminalRgb, target_lum: f64) -> TerminalRgb {
    let clamped_target = target_lum.clamp(0.0, 1.0);
    let lr = srgb_channel_to_linear(color.r);
    let lg = srgb_channel_to_linear(color.g);
    let lb = srgb_channel_to_linear(color.b);
    let current_lum = relative_luminance(color);
    if current_lum >= clamped_target {
        return color;
    }
    if current_lum > 0.0 {
        let scale = clamped_target / current_lum;
        let max_chan = lr.max(lg).max(lb);
        if max_chan * scale <= 1.0 {
            return TerminalRgb {
                r: linear_to_srgb_channel_ceil(lr * scale),
                g: linear_to_srgb_channel_ceil(lg * scale),
                b: linear_to_srgb_channel_ceil(lb * scale),
            };
        }
    }
    let denom = (1.0 - current_lum).max(f64::EPSILON);
    let blend = ((clamped_target - current_lum) / denom).clamp(0.0, 1.0);
    TerminalRgb {
        r: linear_to_srgb_channel_ceil(lr + blend * (1.0 - lr)),
        g: linear_to_srgb_channel_ceil(lg + blend * (1.0 - lg)),
        b: linear_to_srgb_channel_ceil(lb + blend * (1.0 - lb)),
    }
}

/// Resolves the optional background quad color for one terminal cell without running foreground contrast math.
#[inline]
pub fn resolve_cell_bg(style: TerminalCellStyle, palette: TerminalPalette) -> Option<TerminalRgb> {
    if style.inverse {
        let bg = match (style.fg, style.bg) {
            (Some(explicit_fg), None) => {
                resolve_readable_terminal_fg(explicit_fg, palette.default_bg, palette.default_fg)
            }
            (Some(explicit_fg), Some(_)) => explicit_fg,
            (None, _) => palette.default_fg,
        };
        Some(bg)
    } else {
        style.bg
    }
}

/// Resolves the foreground color for one terminal cell given its resolved `bg`, running WCAG adjustment at most once.
fn resolve_cell_fg_with_bg(
    style: TerminalCellStyle,
    palette: TerminalPalette,
    bg: Option<TerminalRgb>,
    minimum_contrast: f64,
) -> TerminalRgb {
    let explicit_min = minimum_contrast.is_finite() && minimum_contrast > 1.0;
    let effective_bg = bg.unwrap_or(palette.default_bg);
    let (base_fg, contrast_fallback) = if style.inverse {
        let base = match (style.bg, style.fg) {
            (Some(explicit_bg), None)
                if is_light_rgb(explicit_bg) == is_light_rgb(effective_bg) =>
            {
                rgb_from_u32(contrasting_foreground_for_bg(effective_bg.to_u32()))
            }
            (Some(explicit_bg), _) => explicit_bg,
            (None, _) => palette.default_bg,
        };
        (base, palette.default_bg)
    } else {
        let base = match (style.fg, style.bg) {
            (Some(explicit_fg), None) if !explicit_min => {
                resolve_readable_terminal_fg(explicit_fg, palette.default_bg, palette.default_fg)
            }
            (Some(explicit_fg), _) => explicit_fg,
            (None, Some(explicit_bg))
                if is_light_rgb(explicit_bg) == is_light_rgb(palette.default_fg) =>
            {
                rgb_from_u32(contrasting_foreground_for_bg(explicit_bg.to_u32()))
            }
            (None, _) => palette.default_fg,
        };
        (base, palette.default_fg)
    };
    let fg = if explicit_min {
        resolve_readable_terminal_fg_with_min_contrast(
            base_fg,
            effective_bg,
            contrast_fallback,
            minimum_contrast,
        )
    } else {
        base_fg
    };
    faint_fg(style, fg, effective_bg)
}

/// Resolves the foreground color for one terminal cell while enforcing `minimum_contrast`.
#[inline]
pub fn resolve_cell_fg(
    style: TerminalCellStyle,
    palette: TerminalPalette,
    minimum_contrast: f64,
) -> TerminalRgb {
    resolve_cell_fg_with_bg(
        style,
        palette,
        resolve_cell_bg(style, palette),
        minimum_contrast,
    )
}

/// Resolves `(background_quad, foreground)` colors for one terminal cell across normal and inverse video (`RULE-027`).
///
/// Guarantees readable contrast on light terminal surfaces for both normal cells and inverse-video
/// cells (such as vim/tmux/less status bars emitting `\x1b[7;37m` or `\x1b[7;40m`).
#[cfg(test)]
pub fn resolve_cell_colors(
    style: TerminalCellStyle,
    palette: TerminalPalette,
) -> (Option<TerminalRgb>, TerminalRgb) {
    resolve_cell_colors_with_min_contrast(style, palette, 1.0)
}

/// Resolves `(background_quad, foreground)` colors for one terminal cell while enforcing `minimum_contrast`.
#[cfg(test)]
pub fn resolve_cell_colors_with_min_contrast(
    style: TerminalCellStyle,
    palette: TerminalPalette,
    minimum_contrast: f64,
) -> (Option<TerminalRgb>, TerminalRgb) {
    let bg = resolve_cell_bg(style, palette);
    let fg = resolve_cell_fg_with_bg(style, palette, bg, minimum_contrast);
    (bg, fg)
}

/// Blends a faint (SGR 2) cell's foreground 50% toward its own opaque cell background, matching Ghostty's default `faint-opacity = 0.5`.
///
/// Runs after `minimum_contrast` on purpose, as Ghostty does, so faint text may sit below the configured ratio.
fn faint_fg(style: TerminalCellStyle, fg: TerminalRgb, bg: TerminalRgb) -> TerminalRgb {
    if !style.faint {
        return fg;
    }
    TerminalRgb {
        r: fg.r.midpoint(bg.r),
        g: fg.g.midpoint(bg.g),
        b: fg.b.midpoint(bg.b),
    }
}

/// Read-only view over a shaped GPUI line so production `ShapedLine` paints zero-copy and tests/benches supply safe fakes (`PROG-038`).
pub trait ShapedSegmentLine {
    /// Glyph identifier type stored in `AsciiGlyphTable` and forwarded to `paint_glyph`/`paint_emoji`.
    type Glyph: Copy + Eq + std::fmt::Debug;

    /// Returns the UTF-8 text that was shaped into this line.
    fn text(&self) -> &str;

    /// Returns the logical font size used when shaping this line.
    fn font_size(&self) -> Pixels;

    /// Returns the shaped line ascent in logical pixels.
    fn ascent(&self) -> Pixels;

    /// Returns the shaped line descent in logical pixels.
    fn descent(&self) -> Pixels;

    /// Visits every positioned glyph across all shaped runs without allocating.
    fn for_each_glyph(&self, f: impl FnMut(FontId, Self::Glyph, Point<Pixels>, usize, bool));
}

impl ShapedSegmentLine for ShapedLine {
    type Glyph = GlyphId;

    #[inline]
    fn text(&self) -> &str {
        &self.text
    }

    #[inline]
    fn font_size(&self) -> Pixels {
        self.font_size
    }

    #[inline]
    fn ascent(&self) -> Pixels {
        self.ascent
    }

    #[inline]
    fn descent(&self) -> Pixels {
        self.descent
    }

    #[inline]
    fn for_each_glyph(&self, mut f: impl FnMut(FontId, GlyphId, Point<Pixels>, usize, bool)) {
        for run in &self.runs {
            for glyph in &run.glyphs {
                f(
                    run.font_id,
                    glyph.id,
                    glyph.position,
                    glyph.index,
                    glyph.is_emoji,
                );
            }
        }
    }
}

/// Static-dispatch paint surface seam bridging GPUI `Window` and deterministic test/benchmark harnesses (`PROG-038`).
pub trait TerminalPaintSurface {
    /// Shaped line representation returned by `shape_line`.
    type Line: ShapedSegmentLine;

    /// Returns the active display scale factor (`window.scale_factor()`).
    fn scale_factor(&self) -> f32;

    /// Resolves `font` to its platform `FontId`.
    fn resolve_font(&self, font: &Font) -> FontId;

    /// Shapes one single-line UTF-8 segment via CoreText/GPUI `shape_line`.
    fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> Self::Line;

    /// Batches all primitives painted inside `f` under one GPUI Metal scene layer (`BoundsTree::insert` once).
    fn paint_layer<R>(&mut self, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R;

    /// Paints a solid or outlined quad into the active Metal layer.
    fn paint_quad(&mut self, quad: PaintQuad);

    /// Paints a single monochrome glyph at its baseline `origin`.
    fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: <Self::Line as ShapedSegmentLine>::Glyph,
        font_size: Pixels,
        color: Hsla,
    ) -> gpui::Result<()>;

    /// Paints a single polychrome emoji glyph at its baseline `origin`.
    fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: <Self::Line as ShapedSegmentLine>::Glyph,
        font_size: Pixels,
    ) -> gpui::Result<()>;

    /// Paints a horizontal underline stroke of `width` logical pixels at `origin`.
    fn paint_underline(&mut self, origin: Point<Pixels>, width: Pixels, style: &UnderlineStyle);
}

impl TerminalPaintSurface for Window {
    type Line = ShapedLine;

    #[inline]
    fn scale_factor(&self) -> f32 {
        Window::scale_factor(self)
    }

    #[inline]
    fn resolve_font(&self, font: &Font) -> FontId {
        self.text_system().resolve_font(font)
    }

    #[inline]
    fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> ShapedLine {
        self.text_system()
            .shape_line(text, font_size, runs, force_width)
    }

    #[inline]
    fn paint_layer<R>(&mut self, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
        Window::paint_layer(self, bounds, f)
    }

    #[inline]
    fn paint_quad(&mut self, quad: PaintQuad) {
        Window::paint_quad(self, quad);
    }

    #[inline]
    fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
    ) -> gpui::Result<()> {
        Window::paint_glyph(self, origin, font_id, glyph_id, font_size, color)
    }

    #[inline]
    fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
    ) -> gpui::Result<()> {
        Window::paint_emoji(self, origin, font_id, glyph_id, font_size)
    }

    #[inline]
    fn paint_underline(&mut self, origin: Point<Pixels>, width: Pixels, style: &UnderlineStyle) {
        Window::paint_underline(self, origin, width, style);
    }
}

/// Pre-resolved L1-resident glyph table for one `(bold, italic)` monospace ASCII face (`'!'..='~'`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct AsciiFontStyleTable<G: Copy = GlyphId> {
    /// Resolved GPUI font identifier for this `(bold, italic)` face.
    font_id: FontId,
    /// Font ascent in logical pixels at the cached font size.
    ascent: Pixels,
    /// Font descent in logical pixels at the cached font size.
    descent: Pixels,
    /// Direct glyph IDs indexed by `(byte - b'!')`, or `None` when a character must fall back to `ShapedRowCache`.
    glyphs: [Option<G>; ASCII_DIRECT_GLYPH_COUNT],
}

/// L1-resident `4 x 94` printable ASCII direct-glyph table cached per `(font_family_hash, font_size_bits, scale_factor_bits)`.
#[derive(Debug, Clone, PartialEq)]
struct AsciiGlyphTable<G: Copy = GlyphId> {
    /// 64-bit FNV-1a hash of the monospace font family used to build this table.
    font_family_hash: u64,
    /// IEEE-754 bit pattern of the logical font size used to build this table.
    font_size_bits: u32,
    /// IEEE-754 bit pattern of the window display scale factor used to build this table.
    scale_factor_bits: u32,
    /// Style-specific glyph tables indexed by `AsciiGlyphTable::style_index(bold, italic)`.
    variants: [AsciiFontStyleTable<G>; ASCII_STYLE_VARIANT_COUNT],
}

impl<G: Copy> AsciiGlyphTable<G> {
    /// Maps `(bold, italic)` flags onto the 4-entry variant index (`0=regular, 1=italic, 2=bold, 3=bold_italic`).
    #[inline]
    const fn style_index(bold: bool, italic: bool) -> usize {
        ((bold as usize) << 1) | (italic as usize)
    }

    /// Maps a printable non-space ASCII scalar `'!'..='~'` onto its `0..94` table slot, or `None` otherwise.
    #[inline]
    const fn glyph_slot(ch: char) -> Option<usize> {
        let code = ch as u32;
        if code >= ASCII_DIRECT_FIRST_BYTE as u32 && code <= ASCII_DIRECT_LAST_BYTE as u32 {
            Some((code - ASCII_DIRECT_FIRST_BYTE as u32) as usize)
        } else {
            None
        }
    }

    /// Constructs a table directly from 4 pre-built style variants for deterministic testing.
    const fn from_variants(
        font_family_hash: u64,
        font_size_bits: u32,
        scale_factor_bits: u32,
        variants: [AsciiFontStyleTable<G>; ASCII_STYLE_VARIANT_COUNT],
    ) -> Self {
        Self {
            font_family_hash,
            font_size_bits,
            scale_factor_bits,
            variants,
        }
    }

    /// Returns `true` when this table matches the active `(font_family_hash, font_size_bits, scale_factor_bits)`.
    #[inline]
    const fn matches_metrics(
        &self,
        font_family_hash: u64,
        font_size_bits: u32,
        scale_factor_bits: u32,
    ) -> bool {
        self.font_family_hash == font_family_hash
            && self.font_size_bits == font_size_bits
            && self.scale_factor_bits == scale_factor_bits
    }

    /// Looks up `(font_id, glyph_id, ascent, descent)` using safe `.get()` indexing (`RULE-025`).
    #[inline]
    fn lookup(&self, bold: bool, italic: bool, ch: char) -> Option<(FontId, G, Pixels, Pixels)> {
        let variant = self.variants.get(Self::style_index(bold, italic))?;
        let slot = Self::glyph_slot(ch)?;
        let glyph_id = (*variant.glyphs.get(slot)?)?;
        Some((variant.font_id, glyph_id, variant.ascent, variant.descent))
    }

    /// Returns the regular monospace face `(ascent, descent)` for uniform row underline alignment.
    #[inline]
    fn regular_metrics(&self) -> Option<(Pixels, Pixels)> {
        self.variants
            .first()
            .map(|variant| (variant.ascent, variant.descent))
    }
}

/// Builds the 187-byte space-separated printable ASCII probe string (`"! \" # ... ~"`).
fn build_ascii_probe_string() -> String {
    let mut probe = String::with_capacity(ASCII_PROBE_LEN);
    for byte in ASCII_DIRECT_FIRST_BYTE..=ASCII_DIRECT_LAST_BYTE {
        if byte > ASCII_DIRECT_FIRST_BYTE {
            probe.push(' ');
        }
        probe.push(char::from(byte));
    }
    probe
}

/// Extracts single-glyph non-emoji primary-font ASCII mappings from a shaped space-separated probe line.
///
/// Any slot missing from `expected_font_id`, flagged as emoji, or decomposed into multiple glyphs stays `None`
/// so callers cleanly fall back to `ShapedRowCache` (`RULE-025`). Per-slot occurrence counts saturate at `u8::MAX`
/// so pathological multi-glyph decompositions cannot wrap back to `1` (`PROG-072`).
fn extract_ascii_glyphs_from_line<L: ShapedSegmentLine>(
    line: &L,
    expected_font_id: FontId,
) -> [Option<L::Glyph>; ASCII_DIRECT_GLYPH_COUNT] {
    let mut glyphs = [None; ASCII_DIRECT_GLYPH_COUNT];
    let mut seen = [0u8; ASCII_DIRECT_GLYPH_COUNT];
    line.for_each_glyph(|font_id, glyph_id, _pos, byte_index, is_emoji| {
        if !byte_index.is_multiple_of(ASCII_PROBE_STRIDE) {
            return;
        }
        let slot = byte_index / ASCII_PROBE_STRIDE;
        let (Some(seen_slot), Some(glyph_slot)) = (seen.get_mut(slot), glyphs.get_mut(slot)) else {
            return;
        };
        *seen_slot = seen_slot.saturating_add(1);
        if font_id == expected_font_id && !is_emoji && *seen_slot == 1 {
            *glyph_slot = Some(glyph_id);
        } else {
            *glyph_slot = None;
        }
    });
    glyphs
}

/// Populates a boxed L1-resident `4 x 94` `AsciiGlyphTable` using 4 `shape_line` calls on `surface`.
fn build_ascii_glyph_table<S: TerminalPaintSurface>(
    font_family: &SharedString,
    font_family_hash: u64,
    font_size: Pixels,
    font_size_bits: u32,
    scale_factor_bits: u32,
    surface: &S,
) -> Box<AsciiGlyphTable<<S::Line as ShapedSegmentLine>::Glyph>> {
    let probe = build_ascii_probe_string();
    let probe_len = probe.len();
    let features = FontFeatures::disable_ligatures();
    let style_flags = [(false, false), (false, true), (true, false), (true, true)];
    let variants = std::array::from_fn(|variant_idx| {
        let (bold, italic) = style_flags
            .get(variant_idx)
            .copied()
            .unwrap_or((false, false));
        let font = terminal_font_with_family(font_family, &features, bold, italic);
        let font_id = surface.resolve_font(&font);
        let run = TextRun {
            len: probe_len,
            font,
            color: Hsla::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = surface.shape_line(SharedString::from(probe.clone()), font_size, &[run], None);
        let glyphs = extract_ascii_glyphs_from_line(&shaped, font_id);
        AsciiFontStyleTable {
            font_id,
            ascent: shaped.ascent(),
            descent: shaped.descent(),
            glyphs,
        }
    });
    Box::new(AsciiGlyphTable::from_variants(
        font_family_hash,
        font_size_bits,
        scale_factor_bits,
        variants,
    ))
}

/// One coalesced contiguous horizontal background quad span covering columns `start_col..end_col`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoalescedBgSpan {
    /// Inclusive starting column index.
    start_col: usize,
    /// Exclusive ending column index.
    end_col: usize,
    /// Resolved RGB background fill color.
    color: TerminalRgb,
}

/// One coalesced contiguous horizontal underline stroke covering columns `start_col..end_col`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoalescedUnderlineSpan {
    /// Inclusive starting column index.
    start_col: usize,
    /// Exclusive ending column index.
    end_col: usize,
    /// Resolved RGB foreground/underline color.
    color: TerminalRgb,
}

/// One foreground color decoration run aligned to UTF-8 byte lengths inside a `CachedShapedSegment`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CachedDecorationRun {
    /// Length of this decoration run in UTF-8 bytes.
    len: usize,
    /// Resolved foreground color for glyphs inside this byte range.
    color: Hsla,
}

/// One pre-shaped GPUI segment anchored at its starting column on a terminal row.
struct CachedShapedSegment<L: ShapedSegmentLine = ShapedLine> {
    /// Starting column index for horizontal placement (`origin_x + cell_width * start_col`).
    start_col: usize,
    /// True for monospace narrow runs that may contain single-space gaps safe to skip during direct painting;
    /// false for standalone wide/grapheme cluster segments (preserving space-prefixed combining marks like `" \u{0301}"`).
    skip_ascii_spaces: bool,
    /// Pre-shaped line painted directly via `LineLayout::runs` without nested `paint_layer`.
    line: L,
    /// Coalesced foreground color runs aligned with UTF-8 byte offsets in `line.text()`.
    decorations: Vec<CachedDecorationRun>,
}

/// Cached fallback shaping payload for one terminal row (trimmed non-blank segments + coalesced underlines).
struct CachedShapedRow<L: ShapedSegmentLine = ShapedLine> {
    /// Trimmed non-blank shaped segments painted directly inside Pass 2's single layer.
    segments: Vec<CachedShapedSegment<L>>,
    /// Coalesced row underlines covering both visible glyphs and underlined blank cells.
    underlines: Vec<CoalescedUnderlineSpan>,
    /// Font ascent used to position row underlines.
    underline_ascent: Pixels,
    /// Font descent used to position row underlines.
    underline_descent: Pixels,
}

impl<L: ShapedSegmentLine> Default for CachedShapedRow<L> {
    fn default() -> Self {
        Self {
            segments: Vec::new(),
            underlines: Vec::new(),
            underline_ascent: px(0.0),
            underline_descent: px(0.0),
        }
    }
}

/// Cache key uniquely identifying one shaped terminal row under its active selection, palette, and font metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShapedRowCacheKey {
    /// Owning Session ID preventing cross-terminal `RowId` collisions while preserving hits across Session switches.
    session_id: Option<SessionId>,
    /// Stable `libghostty-vt` row identity (`ABSENT_ROW_ID` bypasses caching).
    row_id: [u64; 2],
    /// Per-row content generation bumped whenever cells on this row change.
    row_generation: u64,
    /// Inclusive selected column range on this row, if any.
    selection_range: Option<(usize, usize)>,
    /// Foreground highlight color applied to `selection_range`, if any.
    selection_fg: Option<TerminalRgb>,
    /// Terminal default foreground color affecting unstyled cells.
    default_fg: TerminalRgb,
    /// Terminal default background color affecting inverse cells without explicit bg.
    default_bg: TerminalRgb,
    /// IEEE-754 bit pattern of measured monospace `cell_width`.
    cell_width_bits: u32,
    /// IEEE-754 bit pattern of `font_size`.
    font_size_bits: u32,
    /// IEEE-754 bit pattern of `window.scale_factor()` so Retina/non-Retina monitor moves re-shape cleanly.
    scale_factor_bits: u32,
    /// 64-bit hash of `(font_family, font_ligatures, font_features)`.
    font_config_hash: u64,
    /// IEEE-754 bit pattern of configured `minimum_contrast`.
    minimum_contrast_bits: u64,
}

impl ShapedRowCacheKey {
    /// Returns `true` when this key carries a non-sentinel `RowId` safe for cross-frame reuse.
    const fn is_cacheable(self) -> bool {
        self.row_id[0] != ABSENT_ROW_ID[0] || self.row_id[1] != ABSENT_ROW_ID[1]
    }
}

/// Planned styled UTF-8 run inside `ShapingScratch::text` prior to GPUI `shape_line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlannedTextRun {
    /// UTF-8 byte length of this styled run.
    len: usize,
    /// Foreground and font-face attributes shared across this run.
    key: TextRunStyleKey,
}

/// Planned non-blank segment slice inside `ShapingScratch::text` and `ShapingScratch::planned_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlannedSegmentRange {
    /// Starting terminal column index for this segment.
    start_col: usize,
    /// Inclusive UTF-8 byte start offset inside `ShapingScratch::text`.
    text_start: usize,
    /// Exclusive UTF-8 byte end offset inside `ShapingScratch::text`.
    text_end: usize,
    /// Inclusive start index inside `ShapingScratch::planned_runs`.
    runs_start: usize,
    /// Exclusive end index inside `ShapingScratch::planned_runs`.
    runs_end: usize,
    /// True when GPUI `force_width` monospace advance should be enforced (narrow cells); false for wide/grapheme cells.
    force_monospace: bool,
}

/// Reusable scratch buffers held inside `ShapedRowCache` to eliminate per-row `String`/`Vec<TextRun>` churn.
#[derive(Default)]
struct ShapingScratch {
    /// Reusable UTF-8 text staging buffer for planned fallback segments.
    text: String,
    /// Reusable GPUI `TextRun` buffer passed to `shape_line`.
    runs: Vec<TextRun>,
    /// Reusable planned styled runs across all segments of the current row.
    planned_runs: Vec<PlannedTextRun>,
    /// Reusable planned segment slice ranges for the current row.
    planned_segments: Vec<PlannedSegmentRange>,
}

/// Cached shaped `(ascent, descent)` metrics for the active custom-shaping font configuration.
#[derive(Clone, Copy)]
struct CustomUnderlineMetrics {
    font_config_hash: u64,
    font_size_bits: u32,
    scale_factor_bits: u32,
    ascent: Pixels,
    descent: Pixels,
}

/// Bounded per-`RowId` fallback shaping cache, boxed L1 ASCII glyph table, and reusable scratch buffers.
///
/// Boxing `AsciiGlyphTable` keeps `ShapedRowCache::new()` small on the stack while storing the `4 x 94`
/// lookup table as a single L1-resident contiguous block allocated once per font-size/scale change.
pub struct ShapedRowCache<L: ShapedSegmentLine = ShapedLine> {
    /// Bounded LRU cache of shaped non-ASCII/fallback rows.
    entries: HashMap<ShapedRowCacheKey, (u64, CachedShapedRow<L>)>,
    /// Monotonic painted frame counter driving LRU eviction.
    frame_counter: u64,
    /// Boxed L1-resident `4 x 94` printable ASCII direct-glyph table cached per `(font_family_hash, font_size_bits, scale_factor_bits)`.
    ascii_table: Option<Box<AsciiGlyphTable<L::Glyph>>>,
    /// Last shaped `(ascent, descent)` observed under custom shaping.
    custom_underline_metrics: Option<CustomUnderlineMetrics>,
    /// Reusable text and run scratch buffers for fallback shaping.
    scratch: ShapingScratch,
}

impl<L: ShapedSegmentLine> Default for ShapedRowCache<L> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            frame_counter: 0,
            ascii_table: None,
            custom_underline_metrics: None,
            scratch: ShapingScratch::default(),
        }
    }
}

impl ShapedRowCache<ShapedLine> {
    /// Creates an empty shaped-row cache for production GPUI `Window` rendering.
    pub fn new() -> Self {
        Self::default()
    }
}

impl<L: ShapedSegmentLine> ShapedRowCache<L> {
    /// Advances the internal frame clock once per painted terminal frame for LRU-style eviction.
    pub fn begin_frame(&mut self) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
    }

    /// Returns the number of currently cached fallback shaped rows.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the active L1-resident `4 x 94` ASCII glyph table if initialized.
    #[inline]
    fn ascii_table(&self) -> Option<&AsciiGlyphTable<L::Glyph>> {
        self.ascii_table.as_deref()
    }

    /// Ensures the cached `4 x 94` `AsciiGlyphTable` matches `(font_family_hash, font_size_bits, scale_factor_bits)`, rebuilding once on mismatch.
    fn ensure_ascii_table<S: TerminalPaintSurface<Line = L>>(
        &mut self,
        font_family: &SharedString,
        font_family_hash: u64,
        font_size: Pixels,
        font_size_bits: u32,
        scale_factor_bits: u32,
        surface: &S,
    ) {
        let up_to_date = self.ascii_table.as_deref().is_some_and(|table| {
            table.matches_metrics(font_family_hash, font_size_bits, scale_factor_bits)
        });
        if !up_to_date {
            self.ascii_table = Some(build_ascii_glyph_table(
                font_family,
                font_family_hash,
                font_size,
                font_size_bits,
                scale_factor_bits,
                surface,
            ));
        }
    }

    /// Drops `ascii_table` when its font/size/scale no longer matches the active custom-shaping frame so stale metrics never leak.
    fn invalidate_stale_ascii_table(
        &mut self,
        font_family_hash: u64,
        font_size_bits: u32,
        scale_factor_bits: u32,
    ) {
        if self.ascii_table.as_deref().is_some_and(|table| {
            !table.matches_metrics(font_family_hash, font_size_bits, scale_factor_bits)
        }) {
            self.ascii_table = None;
        }
    }

    /// Records `(ascent, descent)` from a shaped segment for the active custom-shaping font configuration.
    fn record_custom_underline_metrics(
        &mut self,
        frame: FrameRenderContext<'_>,
        metrics: (Pixels, Pixels),
    ) {
        if frame.uses_custom_shaping {
            self.custom_underline_metrics = Some(CustomUnderlineMetrics {
                font_config_hash: frame.font_config_hash,
                font_size_bits: frame.font_size_bits,
                scale_factor_bits: frame.scale_factor_bits,
                ascent: metrics.0,
                descent: metrics.1,
            });
        }
    }

    /// Returns verified `(ascent, descent)` for the active frame, never returning stale `AsciiGlyphTable` metrics.
    fn regular_underline_metrics(&self, frame: FrameRenderContext<'_>) -> Option<(Pixels, Pixels)> {
        if frame.uses_custom_shaping
            && let Some(cached) = self.custom_underline_metrics
            && cached.font_config_hash == frame.font_config_hash
            && cached.font_size_bits == frame.font_size_bits
            && cached.scale_factor_bits == frame.scale_factor_bits
        {
            return Some((cached.ascent, cached.descent));
        }
        self.ascii_table
            .as_deref()
            .filter(|table| {
                table.matches_metrics(
                    frame.font_family_hash,
                    frame.font_size_bits,
                    frame.scale_factor_bits,
                )
            })
            .and_then(AsciiGlyphTable::regular_metrics)
    }

    /// Returns a cached fallback shaped row for `key`, or builds and inserts it with bounded eviction (`RULE-027`).
    fn get_or_insert_row(
        &mut self,
        key: ShapedRowCacheKey,
        build: impl FnOnce(&mut ShapingScratch) -> CachedShapedRow<L>,
    ) -> Option<&CachedShapedRow<L>> {
        let frame = self.frame_counter;
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_SHAPED_ROW_CACHE_ENTRIES {
                evict_stale_map(&mut self.entries, frame);
            }
            let row = build(&mut self.scratch);
            self.entries.insert(key, (frame, row));
        }
        let (last_used, row) = self.entries.get_mut(&key)?;
        *last_used = frame;
        Some(&*row)
    }
}

/// Evicts oldest cache entries strictly older than `current_frame - 1` down to half capacity (`RULE-027`).
///
/// Keeps active viewport rows from the previous frame and recent background Sessions warm during early-row misses,
/// falling back to removing the single oldest entry if every cached key was touched in the last two frames.
fn evict_stale_map<K: Copy + Eq + Hash, V>(entries: &mut HashMap<K, (u64, V)>, current_frame: u64) {
    let target_len = MAX_SHAPED_ROW_CACHE_ENTRIES / 2;
    let to_remove = entries.len().saturating_sub(target_len);
    if to_remove > 0 {
        let mut stale: Vec<(u64, K)> = entries
            .iter()
            .filter_map(|(&key, &(last_used, _))| {
                let age = current_frame.wrapping_sub(last_used);
                (age > 1).then_some((age, key))
            })
            .collect();
        stale.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        for (_, key) in stale.into_iter().take(to_remove) {
            entries.remove(&key);
        }
    }
    if entries.len() >= MAX_SHAPED_ROW_CACHE_ENTRIES
        && let Some(oldest_key) = entries
            .iter()
            .max_by_key(|(_, (last_used, _))| current_frame.wrapping_sub(*last_used))
            .map(|(key, _)| *key)
    {
        entries.remove(&oldest_key);
    }
}

/// Dynamic monospace typography and cell advance metrics retained for unit tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalCanvasMetrics {
    /// Active terminal font size in logical pixels.
    pub font_size_px: f32,
    /// Active terminal row line height in logical pixels.
    pub line_height_px: f32,
    /// Measured monospace cell advance width in logical pixels.
    pub cell_width: Pixels,
}

/// Cached pixel metrics for painting one terminal frame.
#[derive(Clone, Copy)]
struct GridRenderMetrics {
    /// Left pixel origin of column 0 inside the padded canvas.
    origin_x: Pixels,
    /// Measured monospace cell advance width in pixels.
    cell_width: Pixels,
    /// Fixed row height in pixels.
    line_height: Pixels,
    /// Terminal font size in pixels.
    font_size: Pixels,
}

/// Style key grouping contiguous narrow cells into a single shaped `TextRun`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextRunStyleKey {
    /// Resolved foreground color for the run.
    fg: TerminalRgb,
    /// Whether the run uses bold font weight.
    bold: bool,
    /// Whether the run uses italic font style.
    italic: bool,
}

/// Converts logical panel bounds and measured font cell geometry into a validated `TerminalSize` using default uniform padding.
#[cfg(test)]
pub fn compute_terminal_size_from_pixels(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
) -> TerminalSize {
    compute_terminal_size_from_pixels_with_padding(
        width_px,
        height_px,
        cell_width_px,
        line_height_px,
        TERMINAL_PADDING_PX,
        TERMINAL_PADDING_PX,
    )
}

/// Converts logical panel bounds, measured cell geometry, and independent X/Y inner padding into a validated `TerminalSize`.
pub fn compute_terminal_size_from_pixels_with_padding(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
    padding_x_px: f32,
    padding_y_px: f32,
) -> TerminalSize {
    let clamped_cell_width = if cell_width_px.is_finite() && cell_width_px >= 1.0 {
        cell_width_px
    } else {
        FALLBACK_CELL_WIDTH_PX
    };
    let clamped_cell_height = if line_height_px.is_finite() && line_height_px >= 1.0 {
        line_height_px
    } else {
        TERMINAL_LINE_HEIGHT_PX
    };
    let pad_x = sanitize_padding_px(padding_x_px);
    let pad_y = sanitize_padding_px(padding_y_px);

    let usable_width = (width_px - (pad_x * 2.0)).max(0.0);
    let usable_height = (height_px - (pad_y * 2.0)).max(0.0);

    let cols = clamp_dimension(
        (usable_width / clamped_cell_width).floor(),
        MIN_TERMINAL_COLS,
        MAX_TERMINAL_COLS,
    );
    let rows = clamp_dimension(
        (usable_height / clamped_cell_height).floor(),
        MIN_TERMINAL_ROWS,
        MAX_TERMINAL_ROWS,
    );

    let cell_width_u32 = clamped_cell_width.round().clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;
    let cell_height_u32 = clamped_cell_height
        .round()
        .clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;

    TerminalSize::new_clamped(cols, rows, cell_width_u32, cell_height_u32)
}

/// Clamps a floating-point grid dimension into `[min, max]`, mapping non-finite values to `min`.
fn clamp_dimension(raw: f32, min: u16, max: u16) -> u16 {
    if !raw.is_finite() || raw < f32::from(min) {
        return min;
    }
    if raw > f32::from(max) {
        return max;
    }
    raw as u16
}

/// Measures the monospace cell advance width for `render_config`'s configured font family and size on `window`.
pub fn measure_cell_width_with_config(
    window: &mut Window,
    render_config: &TerminalRenderConfig,
) -> Pixels {
    let safe_font_size = render_config.sanitized_font_size_px();
    let family = render_config.effective_font_family();
    let features = render_config.gpui_font_features();
    let font = terminal_font_with_family(&family, &features, false, false);
    let run = TextRun {
        len: 1,
        font,
        color: Hsla::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from("M"), px(safe_font_size), &[run], None);
    let measured = f32::from(shaped.width);
    if measured.is_finite() && measured >= 1.0 {
        shaped.width
    } else {
        px((FALLBACK_CELL_WIDTH_PX * (safe_font_size / TERMINAL_FONT_SIZE_PX)).max(1.0))
    }
}

/// Resolved smart-copy payload captured once when the terminal right-click context menu opens.
///
/// Computing target, word, line, and OSC 133 output block on right-click avoids repeating
/// `libghostty-vt` FFI queries on every paint frame and keeps copy payloads stable while PTY output streams.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalContextMenuState {
    /// Window pixel coordinate where the user right-clicked.
    pub position: Point<Pixels>,
    /// Detected native OSC 8 hyperlink, text URL, or POSIX file path under the right-clicked cell.
    pub target: Option<SmartCopyTarget>,
    /// Non-blank word/token under the right-clicked cell.
    pub word: Option<String>,
    /// Full soft-wrapped logical line under the right-clicked cell.
    pub line: Option<String>,
    /// OSC 133 semantic command output block resolved for the right-click (or latest viewport output), or `None` when OSC 133 marks are absent.
    pub output_block: Option<String>,
    /// Whether to offer Copy as Markdown: a selection with markdown structure, or one in a local Claude Code pane
    /// (bound or not: checking the `--session-id` binding needs `ps`, which stays off the main thread).
    pub markdown_copy: bool,
}

/// Session-scoped terminal selection, pointer gesture, cached canvas geometry, and context-menu state.
///
/// Binding selection and pointer-gesture state to `SessionId` ensures switching, spawning, closing,
/// or dispatching Sessions automatically invalidates prior interactions without manual clears at every switch site.
pub struct TerminalSelectionState {
    canvas_bounds: Option<Bounds<Pixels>>,
    cell_width_px: f32,
    line_height_px: f32,
    padding_x_px: f32,
    padding_y_px: f32,
    /// Pixels the painted grid sits below its whole-row spot during a smooth trackpad scroll (negative: above).
    scroll_offset_px: f32,
    selection: Option<(SessionId, AnchoredSelection)>,
    drag_anchor: Option<(SessionId, TerminalScrollbackPoint)>,
    drag_mode: TerminalSelectionMode,
    context_menu: Option<(SessionId, TerminalContextMenuState)>,
    reported_button: Option<(SessionId, TerminalMouseButton)>,
    pending_click_cursor: Option<(SessionId, TerminalCellPoint)>,
}

impl TerminalSelectionState {
    /// Creates an empty selection state seeded with a fallback monospace cell width.
    pub const fn new(initial_cell_width_px: f32) -> Self {
        Self {
            canvas_bounds: None,
            cell_width_px: initial_cell_width_px,
            line_height_px: TERMINAL_LINE_HEIGHT_PX,
            padding_x_px: TERMINAL_PADDING_PX,
            padding_y_px: TERMINAL_PADDING_PX,
            scroll_offset_px: 0.0,
            selection: None,
            drag_anchor: None,
            drag_mode: TerminalSelectionMode::Character,
            context_menu: None,
            reported_button: None,
            pending_click_cursor: None,
        }
    }

    /// Returns the latest painted terminal canvas bounds, if measured.
    pub const fn canvas_bounds(&self) -> Option<Bounds<Pixels>> {
        self.canvas_bounds
    }

    /// Caches the latest painted terminal canvas bounds, measured monospace cell width, and active line height using default padding.
    #[cfg(test)]
    pub fn update_geometry(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_width_px: f32,
        line_height_px: f32,
    ) {
        self.update_geometry_with_padding(
            bounds,
            cell_width_px,
            line_height_px,
            TERMINAL_PADDING_PX,
            TERMINAL_PADDING_PX,
        );
    }

    /// Caches the latest painted terminal canvas bounds, cell metrics, and independent horizontal/vertical inner padding.
    pub fn update_geometry_with_padding(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_width_px: f32,
        line_height_px: f32,
        padding_x_px: f32,
        padding_y_px: f32,
    ) {
        self.canvas_bounds = Some(bounds);
        self.cell_width_px = cell_width_px;
        self.line_height_px = if line_height_px.is_finite() && line_height_px >= 1.0 {
            line_height_px
        } else {
            TERMINAL_LINE_HEIGHT_PX
        };
        self.padding_x_px = sanitize_padding_px(padding_x_px);
        self.padding_y_px = sanitize_padding_px(padding_y_px);
    }

    /// Records the smooth-scroll offset the grid is painted at so `hit_test` maps pointers to the rows on screen.
    pub const fn set_scroll_offset_px(&mut self, offset_px: f32) {
        self.scroll_offset_px = offset_px;
    }

    /// `true` when `position` lies on one of the snapshot's `rows` as painted, not on the padding or the partial edge
    /// row a smooth-scroll offset reveals, which `hit_test` would clamp onto another row.
    pub fn is_on_grid_row(&self, position: Point<Pixels>, rows: u16) -> bool {
        let Some(bounds) = self.canvas_bounds else {
            return false;
        };
        let y = f32::from(position.y)
            - (f32::from(bounds.origin.y) + self.padding_y_px + self.scroll_offset_px);
        (0.0..self.line_height_px * f32::from(rows)).contains(&y)
    }

    /// The smooth-scroll offset the grid was last painted at (`0.0` at whole rows).
    pub const fn scroll_offset_px(&self) -> f32 {
        self.scroll_offset_px
    }

    /// Returns the scrollback-anchored selection when it belongs to `active_session_id`.
    pub fn anchored_selection_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<AnchoredSelection> {
        let active_id = active_session_id?;
        self.selection
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, selection)| selection)
    }

    /// Returns `true` when `active_session_id` owns a selection, visible or scrolled away.
    pub fn has_selection_for(&self, active_session_id: Option<SessionId>) -> bool {
        self.anchored_selection_for(active_session_id).is_some()
    }

    /// Projects the active selection onto `snapshot`'s viewport, or `None` when evicted or scrolled fully out of view.
    pub fn selection_for(
        &self,
        active_session_id: Option<SessionId>,
        snapshot: &TerminalSnapshot,
    ) -> Option<TerminalSelection> {
        self.anchored_selection_for(active_session_id)?
            .to_viewport(snapshot)
    }

    /// Drops `session_id`'s selection once its rows were evicted from that Session's `scrollback`, returning `true` if dropped.
    pub fn clear_if_evicted(
        &mut self,
        session_id: Option<SessionId>,
        scrollback: TerminalScrollback,
    ) -> bool {
        if self
            .anchored_selection_for(session_id)
            .is_some_and(|selection| selection.is_evicted(scrollback))
        {
            self.selection = None;
            self.drag_anchor = None;
            return true;
        }
        false
    }

    /// Lines to auto-scroll while a selection drag sits `position` in or past the top (negative) or bottom (positive)
    /// edge zone, the vertical padding inside the canvas; one more line per line height of distance.
    pub fn drag_autoscroll_lines(&self, position: Point<Pixels>) -> isize {
        let Some(bounds) = self.canvas_bounds else {
            return 0;
        };
        // Capped at a third of the height so a short canvas keeps a middle band that does not scroll.
        let zone = self
            .padding_y_px
            .max(MIN_DRAG_AUTOSCROLL_EDGE_PX)
            .min(f32::from(bounds.size.height) / 3.0);
        let y = f32::from(position.y);
        let top = f32::from(bounds.origin.y) + zone;
        let bottom = f32::from(bounds.origin.y) + f32::from(bounds.size.height) - zone;
        let overshoot = if y < top {
            y - top
        } else if y > bottom {
            y - bottom
        } else {
            return 0;
        };
        if !overshoot.is_finite() {
            return 0;
        }
        let lines = (overshoot.abs() / self.line_height_px)
            .ceil()
            .min(MAX_DRAG_AUTOSCROLL_LINES as f32) as isize;
        if overshoot < 0.0 { -lines } else { lines }
    }

    /// Returns the open right-click context menu state when it belongs to `active_session_id`.
    pub fn context_menu_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<&TerminalContextMenuState> {
        let active_id = active_session_id?;
        self.context_menu
            .as_ref()
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, menu)| menu)
    }

    /// Clears all selection, drag, pointer-gesture, and context-menu state. Returns `true` if any visible state cleared.
    pub fn clear(&mut self) -> bool {
        let had_visible = self.selection.is_some() || self.context_menu.is_some();
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        had_visible
    }

    /// Dismisses only the floating context menu, returning `true` if one was open.
    pub fn dismiss_context_menu(&mut self) -> bool {
        self.context_menu.take().is_some()
    }

    /// Ends any in-progress mouse drag or TUI button capture and dismisses the context menu (for example on window blur).
    pub fn end_interaction(&mut self) -> bool {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        self.dismiss_context_menu()
    }

    /// Ends any active local drag, pending zero-drag click, or TUI button capture without clearing finalized selection.
    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
    }

    /// Returns `true` while a local text-selection drag is in progress.
    pub const fn is_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    /// Returns `true` while a local text-selection drag is in progress for `session_id`.
    pub fn is_dragging_session(&self, session_id: Option<SessionId>) -> bool {
        self.drag_anchor
            .as_ref()
            .is_some_and(|(drag_session_id, _)| session_id.as_ref() == Some(drag_session_id))
    }

    /// Returns `true` when `position` lies within the latest painted terminal canvas bounds.
    pub fn contains_point(&self, position: Point<Pixels>) -> bool {
        self.canvas_bounds
            .is_some_and(|bounds| bounds.contains(&position))
    }

    /// Resolves `TerminalMouseSurface`, surface-local pixel coordinates, and clamped cell coordinate for `position`.
    pub fn mouse_surface_and_position(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<(TerminalMouseSurface, f32, f32, TerminalCellPoint)> {
        let bounds = self.canvas_bounds?;
        let cell = self.hit_test(position, snapshot)?;
        let width_f32 = f32::from(bounds.size.width).max(0.0);
        let height_f32 = f32::from(bounds.size.height).max(0.0);
        let raw_x = f32::from(position.x) - f32::from(bounds.origin.x);
        let raw_y = f32::from(position.y) - f32::from(bounds.origin.y);
        let surface_x_px = if raw_x.is_finite() {
            raw_x.clamp(0.0, width_f32)
        } else {
            0.0
        };
        let surface_y_px = if raw_y.is_finite() {
            raw_y.clamp(0.0, height_f32)
        } else {
            0.0
        };
        let surface = TerminalMouseSurface {
            width_px: clamp_surface_pixel_u32(width_f32),
            height_px: clamp_surface_pixel_u32(height_f32),
            cell_width_px: clamp_surface_pixel_u32(self.cell_width_px),
            cell_height_px: clamp_surface_pixel_u32(self.line_height_px),
            padding_x_px: self
                .padding_x_px
                .round()
                .clamp(0.0, f32::from(MAX_TERMINAL_PADDING_PX)) as u32,
            padding_y_px: self
                .padding_y_px
                .round()
                .clamp(0.0, f32::from(MAX_TERMINAL_PADDING_PX)) as u32,
        };
        Some((surface, surface_x_px, surface_y_px, cell))
    }

    /// Records a mouse button press forwarded to a TUI app so drag and release stay paired across Shift changes.
    pub fn begin_reported_button(&mut self, session_id: SessionId, button: TerminalMouseButton) {
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = Some((session_id, button));
    }

    /// Returns the currently held TUI-reported button when it belongs to `active_session_id`.
    pub fn reported_button_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<TerminalMouseButton> {
        let active_id = active_session_id?;
        self.reported_button
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, button)| button)
    }

    /// Clears and returns `true` when `button` matches the active TUI-reported button for `active_session_id`.
    pub fn take_reported_button_if_matches(
        &mut self,
        active_session_id: Option<SessionId>,
        button: TerminalMouseButton,
    ) -> bool {
        let Some(active_id) = active_session_id else {
            self.reported_button = None;
            return false;
        };
        match self.reported_button {
            Some((session_id, reported)) if session_id == active_id && reported == button => {
                self.reported_button = None;
                true
            }
            Some((session_id, _)) if session_id != active_id => {
                self.reported_button = None;
                false
            }
            _ => false,
        }
    }

    /// Arms a plain zero-drag single click candidate at `cell` for click-to-position cursor on `mouse_up`.
    pub fn arm_click_to_cursor(&mut self, session_id: SessionId, cell: TerminalCellPoint) {
        self.pending_click_cursor = Some((session_id, cell));
    }

    /// Consumes the pending zero-drag click candidate on Left `mouse_up`, returning `Some(cell)` only if released inside the canvas on the same cell.
    pub fn take_click_to_cursor_target(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        snapshot: Option<&TerminalSnapshot>,
    ) -> Option<TerminalCellPoint> {
        self.drag_anchor = None;
        let (pending_session, down_cell) = self.pending_click_cursor.take()?;
        let active_id = active_session_id?;
        if active_id != pending_session
            || self.has_selection_for(Some(active_id))
            || !self.contains_point(position)
        {
            return None;
        }
        let up_cell = self.hit_test(position, snapshot?)?;
        (up_cell == down_cell).then_some(down_cell)
    }

    /// Opens the right-click context menu for `session_id` with captured smart-copy context without clearing selection.
    pub fn open_context_menu(&mut self, session_id: SessionId, menu: TerminalContextMenuState) {
        self.drag_anchor = None;
        self.pending_click_cursor = None;
        self.context_menu = Some((session_id, menu));
    }

    /// Takes and dismisses the open right-click context menu state without cloning its payloads.
    pub fn take_context_menu(&mut self) -> Option<TerminalContextMenuState> {
        self.context_menu.take().map(|(_, menu)| menu)
    }

    /// Selects all visible rows in `snapshot` for `session_id` (`Cmd+A`).
    pub fn select_all(&mut self, session_id: SessionId, snapshot: &TerminalSnapshot) {
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.selection = TerminalSelection::select_all(snapshot).map(|selection| {
            (
                session_id,
                AnchoredSelection::from_viewport(selection, snapshot.scrollback),
            )
        });
    }

    /// Hit-tests window `position` against cached terminal canvas bounds and `snapshot` dimensions.
    pub fn hit_test(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<TerminalCellPoint> {
        let bounds = self.canvas_bounds?;
        hit_test_terminal_cell(
            f32::from(position.x),
            f32::from(position.y),
            TerminalGridGeometry {
                bounds_origin_x: f32::from(bounds.origin.x),
                bounds_origin_y: f32::from(bounds.origin.y) + self.scroll_offset_px,
                padding_x_px: self.padding_x_px,
                padding_y_px: self.padding_y_px,
                cell_width_px: self.cell_width_px,
                line_height_px: self.line_height_px,
                cols: snapshot.cols,
                rows: snapshot.rows,
            },
        )
    }

    /// Handles left `mouse_down` on the terminal canvas (single click, double-click word, triple-click line, Shift+click).
    ///
    /// `scrollback` is the position of the viewport `cell` was hit-tested against, pinning the selection to that text.
    pub fn handle_left_mouse_down(
        &mut self,
        session_id: SessionId,
        cell: TerminalCellPoint,
        click_count: usize,
        shift: bool,
        scrollback: TerminalScrollback,
    ) {
        let cell = scrollback.point_at(cell);
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = None;
        if shift && let Some(existing) = self.anchored_selection_for(Some(session_id)) {
            self.selection = Some((session_id, existing.extend_to(cell)));
            self.drag_anchor = Some((session_id, existing.anchor));
            self.drag_mode = existing.mode;
            return;
        }

        match click_count {
            0 | 1 => {
                self.selection = None;
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Character;
            }
            2 => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Word;
                self.selection = Some((
                    session_id,
                    AnchoredSelection {
                        anchor: cell,
                        focus: cell,
                        mode: TerminalSelectionMode::Word,
                    },
                ));
            }
            _ => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Line;
                self.selection = Some((
                    session_id,
                    AnchoredSelection {
                        anchor: cell,
                        focus: cell,
                        mode: TerminalSelectionMode::Line,
                    },
                ));
            }
        }
    }

    /// Updates an active mouse drag and returns `true` only when the highlighted selection changed.
    pub fn handle_mouse_drag(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        is_dragging: bool,
        snapshot: Option<&TerminalSnapshot>,
    ) -> bool {
        let Some((drag_session_id, anchor)) = self.drag_anchor else {
            return false;
        };
        if !is_dragging || active_session_id != Some(drag_session_id) {
            self.drag_anchor = None;
            self.pending_click_cursor = None;
            return false;
        }
        let Some(snapshot) = snapshot else {
            return false;
        };
        let Some(cell) = self.hit_test(position, snapshot) else {
            return false;
        };
        let cell = snapshot.scrollback.point_at(cell);

        let existing = self.anchored_selection_for(Some(drag_session_id));
        let next_selection = match self.drag_mode {
            TerminalSelectionMode::Character => {
                if cell != anchor || existing.is_some() {
                    self.pending_click_cursor = None;
                    Some((
                        drag_session_id,
                        AnchoredSelection {
                            anchor,
                            focus: cell,
                            mode: TerminalSelectionMode::Character,
                        },
                    ))
                } else {
                    None
                }
            }
            mode => {
                self.pending_click_cursor = None;
                Some((
                    drag_session_id,
                    AnchoredSelection {
                        anchor,
                        focus: cell,
                        mode,
                    },
                ))
            }
        };

        if next_selection != self.selection {
            self.selection = next_selection;
            true
        } else {
            false
        }
    }
}

/// Extracts non-empty copyable text for `Cmd+C` / right-click Copy from the active selection only.
///
/// Returns `None` when nothing is selected or the selected cells contain only whitespace,
/// matching standard macOS terminal behavior.
pub fn resolve_selected_copy_text(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<TerminalSelection>,
) -> Option<String> {
    let snapshot = snapshot?;
    let selection = selection?;
    let text = extract_selected_text(snapshot, &selection);
    if text.is_empty() { None } else { Some(text) }
}

/// Extracts copy text for an anchored `selection`: from `snapshot` when fully visible, else through
/// `load_scrollback_text` so rows scrolled away or overwritten on screen still copy exactly what was selected.
pub fn resolve_anchored_copy_text<E>(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<AnchoredSelection>,
    load_scrollback_text: impl FnOnce(
        TerminalScrollbackPoint,
        TerminalScrollbackPoint,
    ) -> Result<Option<String>, E>,
) -> Result<Option<String>, E> {
    let (Some(snapshot), Some(selection)) = (snapshot, selection) else {
        return Ok(None);
    };
    if selection.is_fully_visible(snapshot) {
        return Ok(resolve_selected_copy_text(
            Some(snapshot),
            selection.to_viewport(snapshot),
        ));
    }
    let Some((start, end)) = selection.scrollback_bounds(snapshot) else {
        return Ok(None);
    };
    Ok(load_scrollback_text(start, end)?.filter(|text| !text.trim().is_empty()))
}

/// Resolves copyable text for `Cmd+Shift+C`: prefers already-resolved non-empty `selected` text,
/// falling back to `load_visible_text` when nothing is selected.
pub fn resolve_cmd_shift_c_copy_text<E>(
    selected: Option<String>,
    load_visible_text: impl FnOnce() -> Result<Option<String>, E>,
) -> Result<Option<String>, E> {
    if let Some(selected) = selected.filter(|text| !text.is_empty()) {
        return Ok(Some(selected));
    }
    Ok(load_visible_text()?.filter(|text| !text.is_empty()))
}

/// Resolves a safe browser-openable `http(s)://` URL under `cell` for `Cmd+Click`, preferring
/// native OSC 8 hyperlinks and blocking non-HTTP(S) schemes such as `file://` or `javascript:`.
#[cfg(test)]
pub fn resolve_cmd_click_open_url(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
    osc8_hyperlink: Option<&str>,
) -> Option<String> {
    match resolve_smart_copy_target(snapshot, cell, osc8_hyperlink) {
        Some(SmartCopyTarget::Url(url)) if is_safe_openable_url(&url) => Some(url),
        _ => None,
    }
}

/// Estimates the logical pixel height of a floating terminal context menu with `item_count` rows
/// and `separator_count` horizontal dividers for viewport edge clamping.
pub fn estimate_terminal_context_menu_height(item_count: usize, separator_count: usize) -> f32 {
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX
        + (item_count as f32) * TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX
        + (separator_count as f32) * TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX
}

/// Clamps a floating context menu origin with `menu_width` and `menu_height` inside the active window viewport (`RULE-027`).
pub fn clamp_menu_origin(
    click_x: f32,
    click_y: f32,
    menu_width: f32,
    menu_height: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let clamp_axis = |click: f32, menu_len: f32, default_len: f32, viewport_len: f32| {
        let safe_len = if menu_len.is_finite() && menu_len > 0.0 {
            menu_len
        } else {
            default_len
        };
        let max_pos = (viewport_len - safe_len - TERMINAL_CONTEXT_MENU_MARGIN_PX)
            .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
        if click.is_finite() {
            click.clamp(TERMINAL_CONTEXT_MENU_MARGIN_PX, max_pos)
        } else {
            TERMINAL_CONTEXT_MENU_MARGIN_PX
        }
    };
    (
        clamp_axis(
            click_x,
            menu_width,
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            viewport_width,
        ),
        clamp_axis(
            click_y,
            menu_height,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            viewport_height,
        ),
    )
}

/// Paints a `TerminalSnapshot` directly onto the GPUI Metal scene graph inside a strict clip mask.
///
/// With `smooth_scroll`, renders the shifted viewport grid AND the overscan edge row in a single
/// Pass 1 + Pass 2 (`shaped_cache.begin_frame()` is called once per frame), clipped to the rows'
/// text area so partial rows never bleed into vertical padding.
///
/// Uses an L1-resident `4 x 94` ASCII direct-glyph table for pure ASCII rows (zero CoreText shaping,
/// zero space `paint_glyph` calls), trims blank spans with reusable scratch buffers for non-ASCII
/// fallback rows, and batches all backgrounds (Pass 1) and all glyphs/emojis/underlines (Pass 2)
/// into two single-layer `paint_layer` calls.
#[allow(clippy::too_many_arguments)]
pub fn paint_terminal_snapshot(
    bounds: Bounds<Pixels>,
    session_id: Option<SessionId>,
    snapshot: &TerminalSnapshot,
    theme_colors: ThemeColors,
    render_config: &TerminalRenderConfig,
    cell_width: Pixels,
    is_focused: bool,
    selection: Option<(TerminalSelection, TerminalSelectionColors)>,
    hovered_link: Option<&TerminalLinkSpan>,
    smooth_scroll: Option<SmoothScrollFrame<'_>>,
    ime_marked_text: Option<&str>,
    shaped_cache: &mut ShapedRowCache,
    window: &mut Window,
    _cx: &mut App,
) {
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let Some(smooth) = smooth_scroll else {
            if ime_marked_text.is_none_or(str::is_empty) {
                paint_terminal_snapshot_to_surface(
                    bounds,
                    session_id,
                    snapshot,
                    theme_colors,
                    render_config,
                    cell_width,
                    is_focused,
                    selection,
                    hovered_link,
                    shaped_cache,
                    window,
                );
            } else {
                paint_terminal_snapshot_to_surface_with_overlays(
                    bounds,
                    session_id,
                    snapshot,
                    theme_colors,
                    render_config,
                    cell_width,
                    is_focused,
                    selection,
                    hovered_link,
                    None,
                    ime_marked_text,
                    shaped_cache,
                    window,
                );
            }
            return;
        };
        let layout = smooth_scroll_layout(
            bounds,
            snapshot.rows,
            render_config.sanitized_line_height_px(),
            render_config.sanitized_padding_y_px(),
            smooth.offset_px,
        );
        let palette = resolve_terminal_surface_palette_with_config(
            snapshot.palette,
            theme_colors,
            render_config,
        );
        window.paint_quad(fill(bounds, to_hsla(palette.default_bg)));
        window.with_content_mask(
            Some(ContentMask {
                bounds: layout.grid_clip,
            }),
            |window| {
                paint_terminal_snapshot_to_surface_with_overlays(
                    bounds,
                    session_id,
                    snapshot,
                    theme_colors,
                    render_config,
                    cell_width,
                    is_focused,
                    selection,
                    hovered_link,
                    Some(smooth),
                    ime_marked_text,
                    shaped_cache,
                    window,
                );
            },
        );
    });
}

/// Sub-row trackpad scroll offset to paint, plus the one row it reveals past the viewport edge.
#[derive(Clone, Copy)]
pub struct SmoothScrollFrame<'a> {
    /// Pixels the grid moves down (positive, revealing `edge_row` above it) or up (negative, revealing it below).
    pub offset_px: f32,
    /// One-row snapshot of the row just past the viewport edge the offset reveals.
    pub edge_row: &'a TerminalSnapshot,
    /// The active selection projected onto `edge_row`, with its colors.
    pub edge_selection: Option<(TerminalSelection, TerminalSelectionColors)>,
}

/// Where a smooth-scrolled frame paints: clipped to `grid_clip`, the grid at `grid`, and the revealed row at `edge_row`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SmoothScrollLayout {
    /// The rows' text area (inside vertical padding), so partial rows never draw into the padding.
    pub(crate) grid_clip: Bounds<Pixels>,
    /// Canvas bounds moved by the offset; painting the grid here puts every row `offset_px` off its whole-row spot.
    pub(crate) grid: Bounds<Pixels>,
    /// Exactly one row tall, just above or below the moved grid.
    pub(crate) edge_row: Bounds<Pixels>,
}

/// Lays out a smooth-scrolled frame of `rows` rows in `bounds`, moved by `offset_px` (see `SmoothScrollFrame`).
pub(crate) fn smooth_scroll_layout(
    bounds: Bounds<Pixels>,
    rows: u16,
    line_height_px: f32,
    padding_y_px: f32,
    offset_px: f32,
) -> SmoothScrollLayout {
    let grid_top = bounds.origin.y + px(padding_y_px);
    let grid_height_px = (line_height_px * f32::from(rows))
        .min(f32::from(bounds.size.height) - padding_y_px)
        .max(0.0);
    let edge_y = if offset_px > 0.0 {
        grid_top + px(offset_px - line_height_px)
    } else {
        grid_top + px(offset_px + line_height_px * f32::from(rows))
    };
    SmoothScrollLayout {
        grid_clip: Bounds {
            origin: point(bounds.origin.x, grid_top),
            size: size(bounds.size.width, px(grid_height_px)),
        },
        grid: Bounds {
            origin: point(bounds.origin.x, bounds.origin.y + px(offset_px)),
            size: bounds.size,
        },
        edge_row: Bounds {
            origin: point(bounds.origin.x, edge_y),
            size: size(bounds.size.width, px(line_height_px)),
        },
    }
}

/// Per-frame immutable rendering parameters threaded through Pass 1 and Pass 2 helpers.
#[derive(Clone, Copy)]
struct FrameRenderContext<'a> {
    /// Active Session ID scoping per-row cache keys.
    session_id: Option<SessionId>,
    /// Borrowed per-frame terminal render configuration (zero allocation on hot path).
    config: &'a TerminalRenderConfig,
    /// Right pixel edge of the terminal canvas bounds used for horizontal glyph clipping.
    bounds_right: Pixels,
    /// Measured cell advance, line height, and font size metrics for this frame.
    metrics: GridRenderMetrics,
    /// IEEE-754 bit pattern of `metrics.cell_width`.
    cell_width_bits: u32,
    /// IEEE-754 bit pattern of `metrics.font_size`.
    font_size_bits: u32,
    /// IEEE-754 bit pattern of `surface.scale_factor()`.
    scale_factor_bits: u32,
    /// 64-bit FNV-1a hash of the active monospace font family.
    font_family_hash: u64,
    /// 64-bit hash of `(font_family, font_ligatures, font_features)`.
    font_config_hash: u64,
    /// Sanitized WCAG 2.1 minimum contrast ratio (`1.0..=21.0`).
    minimum_contrast: f64,
    /// IEEE-754 bit pattern of `minimum_contrast`.
    minimum_contrast_bits: u64,
    /// `true` when ligatures or explicit OpenType features bypass `AsciiGlyphTable`.
    uses_custom_shaping: bool,
    /// Effective terminal foreground/background/cursor palette after theme and config resolution.
    palette: TerminalPalette,
    /// Preconverted `Hsla` for `palette.default_fg` avoiding repeated sRGB->HSLA conversion on unstyled ASCII cells.
    default_fg_hsla: Hsla,
}

/// Executes the two-pass single-layer terminal paint pipeline against any `TerminalPaintSurface` (`PROG-038`).
#[allow(clippy::too_many_arguments)]
pub fn paint_terminal_snapshot_to_surface<S: TerminalPaintSurface>(
    bounds: Bounds<Pixels>,
    session_id: Option<SessionId>,
    snapshot: &TerminalSnapshot,
    theme_colors: ThemeColors,
    render_config: &TerminalRenderConfig,
    cell_width: Pixels,
    is_focused: bool,
    selection: Option<(TerminalSelection, TerminalSelectionColors)>,
    hovered_link: Option<&TerminalLinkSpan>,
    shaped_cache: &mut ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    paint_terminal_snapshot_to_surface_with_overlays(
        bounds,
        session_id,
        snapshot,
        theme_colors,
        render_config,
        cell_width,
        is_focused,
        selection,
        hovered_link,
        None,
        None,
        shaped_cache,
        surface,
    );
}

/// Executes the single-pass two-layer terminal paint pipeline with optional 120Hz smooth-scroll overscan row
/// and inline IME preedit overlay (`shaped_cache.begin_frame()` is called strictly once per frame).
#[allow(clippy::too_many_arguments)]
pub fn paint_terminal_snapshot_to_surface_with_overlays<S: TerminalPaintSurface>(
    bounds: Bounds<Pixels>,
    session_id: Option<SessionId>,
    snapshot: &TerminalSnapshot,
    theme_colors: ThemeColors,
    render_config: &TerminalRenderConfig,
    cell_width: Pixels,
    is_focused: bool,
    selection: Option<(TerminalSelection, TerminalSelectionColors)>,
    hovered_link: Option<&TerminalLinkSpan>,
    smooth_scroll: Option<SmoothScrollFrame<'_>>,
    ime_marked_text: Option<&str>,
    shaped_cache: &mut ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    shaped_cache.begin_frame();
    let effective_palette =
        resolve_terminal_surface_palette_with_config(snapshot.palette, theme_colors, render_config);
    let default_bg = to_hsla(effective_palette.default_bg);
    let default_fg = to_hsla(effective_palette.default_fg);
    let cursor_rgb = effective_palette
        .cursor
        .unwrap_or(effective_palette.default_fg);

    let safe_font_size_px = render_config.sanitized_font_size_px();
    let safe_line_height_px = render_config.sanitized_line_height_px();
    let padding_x_px = render_config.sanitized_padding_x_px();
    let padding_y_px = render_config.sanitized_padding_y_px();
    let minimum_contrast = render_config.sanitized_minimum_contrast();
    let uses_custom_shaping = render_config.uses_custom_shaping();
    let metrics = GridRenderMetrics {
        origin_x: bounds.origin.x + px(padding_x_px),
        cell_width,
        line_height: px(safe_line_height_px),
        font_size: px(safe_font_size_px),
    };
    let smooth_offset_px = smooth_scroll.map_or(0.0, |frame| frame.offset_px);
    let origin_y = bounds.origin.y + px(padding_y_px) + px(smooth_offset_px);
    let bounds_bottom = bounds.origin.y + bounds.size.height;
    let font_family_hash = render_config.font_family_hash();
    let frame = FrameRenderContext {
        session_id,
        config: render_config,
        bounds_right: bounds.origin.x + bounds.size.width,
        metrics,
        cell_width_bits: f32::from(metrics.cell_width).to_bits(),
        font_size_bits: f32::from(metrics.font_size).to_bits(),
        scale_factor_bits: surface.scale_factor().to_bits(),
        font_family_hash,
        font_config_hash: render_config.font_config_hash(),
        minimum_contrast,
        minimum_contrast_bits: minimum_contrast.to_bits(),
        uses_custom_shaping,
        palette: effective_palette,
        default_fg_hsla: default_fg,
    };

    if uses_custom_shaping {
        shaped_cache.invalidate_stale_ascii_table(
            frame.font_family_hash,
            frame.font_size_bits,
            frame.scale_factor_bits,
        );
    } else {
        let font_family = render_config.effective_font_family();
        shaped_cache.ensure_ascii_table(
            &font_family,
            frame.font_family_hash,
            frame.metrics.font_size,
            frame.font_size_bits,
            frame.scale_factor_bits,
            surface,
        );
    }

    // Resolve selection bounds once per frame so Word/Line boundary scans never repeat per row.
    let resolved_selection = selection.and_then(|(active, colors)| {
        active
            .normalized_bounds(snapshot)
            .map(|bounds_pair| (bounds_pair, colors))
    });
    let resolved_edge = smooth_scroll.map(|smooth| {
        let edge_y = if smooth.offset_px > 0.0 {
            origin_y - frame.metrics.line_height
        } else {
            origin_y + frame.metrics.line_height * f32::from(snapshot.rows)
        };
        let edge_row_selection = smooth.edge_selection.and_then(|(active, colors)| {
            let (start, end) = active.normalized_bounds(smooth.edge_row)?;
            TerminalSelection::row_col_range_for_bounds(smooth.edge_row, start, end, 0)
                .map(|cols| (cols, colors))
        });
        (smooth.edge_row, edge_y, edge_row_selection)
    });

    let visible_rows = count_visible_rows(
        snapshot.row_count(),
        origin_y,
        frame.metrics.line_height,
        bounds_bottom,
    );

    surface.paint_layer(bounds, |surface| {
        surface.paint_quad(fill(bounds, default_bg));
        for row_index in 0..visible_rows {
            let row_y = origin_y + frame.metrics.line_height * (row_index as f32);
            let Some(row_cells) = snapshot.row_cells(row_index) else {
                continue;
            };
            let Some(row_meta) = snapshot.row_meta(row_index) else {
                continue;
            };
            let row_selection = resolved_selection.and_then(|((start, end), colors)| {
                TerminalSelection::row_col_range_for_bounds(snapshot, start, end, row_index)
                    .map(|cols| (cols, colors))
            });
            if row_meta.has_bg_or_inverse || row_selection.is_some() {
                for_each_row_bg_span(row_cells, frame.palette, row_selection, |span| {
                    paint_bg_span(span, row_y, frame.metrics, surface);
                });
            }
        }
        if let Some((edge_snapshot, edge_y, edge_row_selection)) = resolved_edge
            && let (Some(edge_cells), Some(edge_meta)) =
                (edge_snapshot.row_cells(0), edge_snapshot.row_meta(0))
            && (edge_meta.has_bg_or_inverse || edge_row_selection.is_some())
        {
            for_each_row_bg_span(edge_cells, frame.palette, edge_row_selection, |span| {
                paint_bg_span(span, edge_y, frame.metrics, surface);
            });
        }
    });

    if visible_rows > 0 || resolved_edge.is_some() {
        surface.paint_layer(bounds, |surface| {
            for row_index in 0..visible_rows {
                let row_y = origin_y + frame.metrics.line_height * (row_index as f32);
                let Some(row_cells) = snapshot.row_cells(row_index) else {
                    continue;
                };
                let Some(row_meta) = snapshot.row_meta(row_index) else {
                    continue;
                };
                let row_selection = resolved_selection.and_then(|((start, end), colors)| {
                    TerminalSelection::row_col_range_for_bounds(snapshot, start, end, row_index)
                        .map(|cols| (cols, colors))
                });
                paint_row(
                    frame,
                    row_cells,
                    *row_meta,
                    row_y,
                    snapshot,
                    row_selection,
                    shaped_cache,
                    surface,
                );
            }
            if let Some((edge_snapshot, edge_y, edge_row_selection)) = resolved_edge
                && let (Some(edge_cells), Some(edge_meta)) =
                    (edge_snapshot.row_cells(0), edge_snapshot.row_meta(0))
            {
                paint_row(
                    frame,
                    edge_cells,
                    *edge_meta,
                    edge_y,
                    edge_snapshot,
                    edge_row_selection,
                    shaped_cache,
                    surface,
                );
            }
            if let Some(link) = hovered_link {
                paint_hovered_link_underlines(
                    frame,
                    origin_y,
                    visible_rows,
                    snapshot.cols,
                    link,
                    theme_colors.border_accent,
                    shaped_cache,
                    surface,
                );
            }
        });
    }

    paint_terminal_cursor(
        frame,
        snapshot,
        origin_y,
        cursor_rgb,
        is_focused,
        shaped_cache,
        surface,
    );

    if let Some(marked_text) = ime_marked_text.filter(|text| !text.is_empty()) {
        paint_ime_preedit(
            frame,
            snapshot,
            origin_y,
            default_bg,
            marked_text,
            shaped_cache,
            surface,
        );
    }
}

/// Paints active IME composition (`ime_marked_text`) inline at the terminal cursor cell with an opaque backing quad and underline.
fn paint_ime_preedit<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    snapshot: &TerminalSnapshot,
    origin_y: Pixels,
    default_bg: Hsla,
    marked_text: &str,
    shaped_cache: &ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    if snapshot.cursor.row >= snapshot.rows || snapshot.cursor.col >= snapshot.cols {
        return;
    }
    let row_y = origin_y + frame.metrics.line_height * f32::from(snapshot.cursor.row);
    let start_x = frame.metrics.origin_x + frame.metrics.cell_width * f32::from(snapshot.cursor.col);
    let font_family = frame.config.effective_font_family();
    let font_features = frame.config.gpui_font_features();
    let font = terminal_font_with_family(&font_family, &font_features, false, false);
    let run = TextRun {
        len: marked_text.len(),
        font,
        color: frame.default_fg_hsla,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = surface.shape_line(
        SharedString::from(marked_text.to_string()),
        frame.metrics.font_size,
        &[run],
        None,
    );
    let mut rightmost_px = 0.0f32;
    shaped.for_each_glyph(|_, _, pos, _, _| {
        rightmost_px = rightmost_px.max(f32::from(pos.x) + f32::from(frame.metrics.cell_width));
    });
    let preedit_width = px(rightmost_px.max(f32::from(frame.metrics.cell_width)));
    let bg_bounds = Bounds::new(
        Point::new(start_x, row_y),
        Size::new(preedit_width, frame.metrics.line_height),
    );
    surface.paint_quad(fill(bg_bounds, default_bg));

    let baseline_y = row_y + (frame.metrics.line_height - shaped.ascent() - shaped.descent()) * 0.5
        + shaped.ascent();
    shaped.for_each_glyph(|font_id, glyph_id, pos, _, is_emoji| {
        let glyph_origin = Point::new(start_x + pos.x, baseline_y + pos.y);
        if is_emoji {
            let _ = surface.paint_emoji(glyph_origin, font_id, glyph_id, shaped.font_size());
        } else {
            let _ = surface.paint_glyph(
                glyph_origin,
                font_id,
                glyph_id,
                shaped.font_size(),
                frame.default_fg_hsla,
            );
        }
    });

    let (ascent, descent) = shaped_cache.regular_underline_metrics(frame).unwrap_or((
        frame.metrics.font_size * FALLBACK_ASCENT_RATIO,
        frame.metrics.font_size * FALLBACK_DESCENT_RATIO,
    ));
    let underline_y = underline_y_for_row(row_y, frame.metrics.line_height, ascent, descent);
    let underline_style = UnderlineStyle {
        color: Some(frame.default_fg_hsla),
        thickness: px(UNDERLINE_THICKNESS_PX),
        wavy: false,
    };
    surface.paint_underline(Point::new(start_x, underline_y), preedit_width, &underline_style);
}

/// Paints crisp accent underlines beneath every visible `TerminalLinkRowSpan` of a `Cmd`-hovered URL.
#[allow(clippy::too_many_arguments)]
fn paint_hovered_link_underlines<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    origin_y: Pixels,
    visible_rows: usize,
    snapshot_cols: u16,
    link: &TerminalLinkSpan,
    accent_color_rgb: u32,
    shaped_cache: &ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    let Some(max_col) = snapshot_cols.checked_sub(1) else {
        return;
    };
    let (ascent, descent) = shaped_cache.regular_underline_metrics(frame).unwrap_or((
        frame.metrics.font_size * FALLBACK_ASCENT_RATIO,
        frame.metrics.font_size * FALLBACK_DESCENT_RATIO,
    ));
    let style = UnderlineStyle {
        color: Some(to_hsla(rgb_from_u32(accent_color_rgb))),
        thickness: px(HOVERED_LINK_UNDERLINE_THICKNESS_PX),
        wavy: false,
    };

    for segment in &link.segments {
        let row_index = usize::from(segment.row);
        if row_index >= visible_rows || segment.start_col > max_col {
            continue;
        }
        let end_col = segment.end_col.min(max_col);
        if end_col < segment.start_col {
            continue;
        }
        let span_cols = usize::from(end_col - segment.start_col) + 1;
        let row_y = origin_y + frame.metrics.line_height * (row_index as f32);
        let underline_y = underline_y_for_row(row_y, frame.metrics.line_height, ascent, descent);
        let origin = Point::new(
            frame.metrics.origin_x + frame.metrics.cell_width * f32::from(segment.start_col),
            underline_y,
        );
        surface.paint_underline(
            origin,
            frame.metrics.cell_width * (span_cols as f32),
            &style,
        );
    }
}

/// Paints the active terminal cursor across all 4 cursor shapes, honoring blink visibility, wide-cell span, opacity, and opaque block text repainting.
fn paint_terminal_cursor<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    snapshot: &TerminalSnapshot,
    origin_y: Pixels,
    cursor_rgb: TerminalRgb,
    is_focused: bool,
    shaped_cache: &ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    if !snapshot.cursor.visible
        || snapshot.cursor.row >= snapshot.rows
        || snapshot.cursor.col >= snapshot.cols
    {
        return;
    }
    if is_focused && !frame.config.cursor_blink_visible {
        return;
    }

    let (cursor_col, cursor_span_cols) = if snapshot.cursor.at_wide_tail && snapshot.cursor.col > 0
    {
        let lead_col = snapshot.cursor.col - 1;
        let span = 2u16.min(snapshot.cols.saturating_sub(lead_col)).max(1);
        (lead_col, span)
    } else if snapshot
        .cell(
            usize::from(snapshot.cursor.row),
            usize::from(snapshot.cursor.col),
        )
        .is_some_and(|cell| cell.display_width == 2)
    {
        let span = 2u16
            .min(snapshot.cols.saturating_sub(snapshot.cursor.col))
            .max(1);
        (snapshot.cursor.col, span)
    } else {
        (snapshot.cursor.col, 1)
    };

    let row_y = origin_y + frame.metrics.line_height * f32::from(snapshot.cursor.row);
    let cursor_origin = Point::new(
        frame.metrics.origin_x + frame.metrics.cell_width * f32::from(cursor_col),
        row_y,
    );
    let cursor_width = frame.metrics.cell_width * f32::from(cursor_span_cols);
    let cursor_height = frame.metrics.line_height;
    let full_bounds = Bounds::new(cursor_origin, Size::new(cursor_width, cursor_height));
    let cursor_hsla = to_hsla(cursor_rgb);

    if !is_focused {
        surface.paint_quad(outline(full_bounds, cursor_hsla, gpui::BorderStyle::Solid));
        return;
    }

    let effective_style = snapshot.cursor.style;
    let opacity = frame.config.sanitized_cursor_opacity();

    match effective_style {
        TerminalCursorStyle::Block => {
            let mut fill_color = cursor_hsla;
            fill_color.a = opacity;
            surface.paint_quad(fill(full_bounds, fill_color));
            if frame.config.cursor_text_color.is_some()
                || opacity >= OPAQUE_CURSOR_OPACITY_THRESHOLD
            {
                let text_rgb = frame.config.cursor_text_color.unwrap_or_else(|| {
                    rgb_from_u32(contrasting_foreground_for_bg(cursor_rgb.to_u32()))
                });
                repaint_cursor_covered_cell(
                    frame,
                    snapshot,
                    usize::from(snapshot.cursor.row),
                    usize::from(cursor_col),
                    cursor_origin.x,
                    row_y,
                    to_hsla(text_rgb),
                    shaped_cache,
                    surface,
                );
            }
        }
        TerminalCursorStyle::Bar => {
            let bar_width = px(CURSOR_BAR_WIDTH_PX).min(frame.metrics.cell_width);
            let mut fill_color = cursor_hsla;
            fill_color.a = opacity;
            surface.paint_quad(fill(
                Bounds::new(cursor_origin, Size::new(bar_width, cursor_height)),
                fill_color,
            ));
        }
        TerminalCursorStyle::Underline => {
            let bar_height = px(CURSOR_UNDERLINE_HEIGHT_PX).min(cursor_height);
            let mut fill_color = cursor_hsla;
            fill_color.a = opacity;
            surface.paint_quad(fill(
                Bounds::new(
                    Point::new(
                        cursor_origin.x,
                        cursor_origin.y + cursor_height - bar_height,
                    ),
                    Size::new(cursor_width, bar_height),
                ),
                fill_color,
            ));
        }
        TerminalCursorStyle::BlockHollow => {
            let mut stroke_color = cursor_hsla;
            stroke_color.a = opacity;
            surface.paint_quad(outline(full_bounds, stroke_color, gpui::BorderStyle::Solid));
        }
    }
}

/// Repaints the glyph inside an opaque or explicitly `cursor_text_color`-styled `Block` cursor cell.
#[allow(clippy::too_many_arguments)]
fn repaint_cursor_covered_cell<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    snapshot: &TerminalSnapshot,
    row_idx: usize,
    col_idx: usize,
    cell_x: Pixels,
    row_y: Pixels,
    text_color: Hsla,
    shaped_cache: &ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    let Some(cell) = snapshot.cell(row_idx, col_idx) else {
        return;
    };
    if cell.display_width == 0 || cell.style.invisible || cell.glyph.is_empty() {
        return;
    }
    if !frame.uses_custom_shaping
        && let Some(ch) = cell.glyph.inline_char()
        && let Some(ascii_table) = shaped_cache.ascii_table()
        && let Some((font_id, glyph_id, ascent, descent)) =
            ascii_table.lookup(cell.style.bold, cell.style.italic, ch)
    {
        let baseline_y = baseline_y_for_row(row_y, frame.metrics.line_height, ascent, descent);
        emit_glyph_or_emoji(
            surface,
            Point::new(cell_x, baseline_y),
            font_id,
            glyph_id,
            frame.metrics.font_size,
            text_color,
            false,
        );
        return;
    }

    let mut inline_buf = [0u8; 4];
    let text = snapshot.cell_text(cell, &mut inline_buf);
    if text.is_empty() || text == " " {
        return;
    }
    let family = frame.config.effective_font_family();
    let features = frame.config.gpui_font_features();
    let run = TextRun {
        len: text.len(),
        font: terminal_font_with_family(&family, &features, cell.style.bold, cell.style.italic),
        color: text_color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let force_width = (cell.display_width == 1
        && !cell.glyph.is_grapheme_cluster()
        && !frame.uses_custom_shaping)
        .then_some(frame.metrics.cell_width);
    let shaped = surface.shape_line(
        SharedString::new(text),
        frame.metrics.font_size,
        &[run],
        force_width,
    );
    paint_shaped_line(
        frame,
        &shaped,
        cell_x,
        row_y,
        false,
        false,
        |_| text_color,
        surface,
    );
}

/// Counts how many leading snapshot rows start strictly above `bounds_bottom`.
fn count_visible_rows(
    row_count: usize,
    origin_y: Pixels,
    line_height: Pixels,
    bounds_bottom: Pixels,
) -> usize {
    let mut visible = 0usize;
    while visible < row_count {
        let row_y = origin_y + line_height * (visible as f32);
        if row_y >= bounds_bottom {
            break;
        }
        visible += 1;
    }
    visible
}

/// Resolves the effective foreground RGB for cell `col_index`, applying selection foreground override and `minimum_contrast` (`RULE-027`).
#[inline]
fn resolve_row_cell_fg(
    col_index: usize,
    style: TerminalCellStyle,
    palette: TerminalPalette,
    minimum_contrast: f64,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
) -> TerminalRgb {
    if let Some(((start, end), colors)) = row_selection
        && col_index >= start
        && col_index <= end
    {
        return colors.foreground;
    }
    resolve_cell_fg(style, palette, minimum_contrast)
}

/// Computes the vertical baseline coordinate matching GPUI `ShapedLine::paint` (`line.rs:207-208`).
#[inline]
fn baseline_y_for_row(
    row_y: Pixels,
    line_height: Pixels,
    ascent: Pixels,
    descent: Pixels,
) -> Pixels {
    let padding_top = (line_height - ascent - descent) / 2.0;
    row_y + padding_top + ascent
}

/// Computes the horizontal underline Y coordinate matching GPUI `ShapedLine::paint` (`line.rs:304`).
#[inline]
fn underline_y_for_row(
    row_y: Pixels,
    line_height: Pixels,
    ascent: Pixels,
    descent: Pixels,
) -> Pixels {
    baseline_y_for_row(row_y, line_height, ascent, descent)
        + (descent * GPUI_UNDERLINE_DESCENT_RATIO)
}

/// Streams coalesced horizontal background/selection spans for one row without allocating (`RULE-027`).
fn for_each_row_bg_span(
    row_cells: &[TerminalCell],
    palette: TerminalPalette,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    mut emit: impl FnMut(CoalescedBgSpan),
) {
    let mut run_start_col: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;

    for (col_index, cell) in row_cells.iter().enumerate() {
        let resolved_bg = match row_selection {
            Some(((start, end), colors)) if col_index >= start && col_index <= end => {
                Some(colors.background)
            }
            _ => resolve_cell_bg(cell.style, palette),
        };

        if resolved_bg != run_bg {
            if let (Some(start), Some(color)) = (run_start_col, run_bg) {
                emit(CoalescedBgSpan {
                    start_col: start,
                    end_col: col_index,
                    color,
                });
            }
            run_start_col = resolved_bg.map(|_| col_index);
            run_bg = resolved_bg;
        }
    }

    if let (Some(start), Some(color)) = (run_start_col, run_bg) {
        emit(CoalescedBgSpan {
            start_col: start,
            end_col: row_cells.len(),
            color,
        });
    }
}

/// Advances the active coalesced underline span with `start_col..end_col` and emits any finished previous span (`RULE-027`).
#[inline]
fn advance_underline_span(
    active: &mut Option<CoalescedUnderlineSpan>,
    start_col: usize,
    end_col: usize,
    color: TerminalRgb,
    mut emit: impl FnMut(CoalescedUnderlineSpan),
) {
    if end_col <= start_col {
        return;
    }
    match active.as_mut() {
        Some(current) if current.end_col == start_col && current.color == color => {
            current.end_col = end_col;
        }
        _ => {
            if let Some(previous) = active.replace(CoalescedUnderlineSpan {
                start_col,
                end_col,
                color,
            }) {
                emit(previous);
            }
        }
    }
}

/// Coalesces adjacent underlined cells sharing a resolved foreground color into `out`, honoring wide cell spans (`RULE-027`).
///
/// Column endpoints clamp to `start_col_offset + row_cells.len()` via saturating addition so pathological cell widths never overflow (`PROG-072`).
fn collect_row_underline_spans(
    row_cells: &[TerminalCell],
    start_col_offset: usize,
    palette: TerminalPalette,
    minimum_contrast: f64,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    out: &mut Vec<CoalescedUnderlineSpan>,
) {
    out.clear();
    let row_end = start_col_offset.saturating_add(row_cells.len());
    let mut active: Option<CoalescedUnderlineSpan> = None;

    for (offset, cell) in row_cells.iter().enumerate() {
        let col_index = start_col_offset.saturating_add(offset);
        if cell.display_width == 0 {
            continue;
        }
        if !cell.style.underline {
            if let Some(span) = active.take() {
                out.push(span);
            }
            continue;
        }
        let fg = resolve_row_cell_fg(
            col_index,
            cell.style,
            palette,
            minimum_contrast,
            row_selection,
        );
        let span_end = col_index
            .saturating_add(usize::from(cell.display_width))
            .min(row_end);
        advance_underline_span(&mut active, col_index, span_end, fg, |span| out.push(span));
    }

    if let Some(span) = active {
        out.push(span);
    }
}

/// Paints a solid background quad covering `span.start_col..span.end_col` on `row_y`.
fn paint_bg_span<S: TerminalPaintSurface>(
    span: CoalescedBgSpan,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    surface: &mut S,
) {
    // Clamp against accidental inverted bounds so we never paint a negative-width quad.
    let span_cols = span.end_col.saturating_sub(span.start_col);
    if span_cols == 0 {
        return;
    }
    let quad_bounds = Bounds::new(
        Point::new(
            metrics.origin_x + metrics.cell_width * (span.start_col as f32),
            row_y,
        ),
        Size::new(metrics.cell_width * (span_cols as f32), metrics.line_height),
    );
    surface.paint_quad(fill(quad_bounds, to_hsla(span.color)));
}

/// Emits one horizontal underline primitive covering `span.start_col..span.end_col` at `underline_y`.
///
/// Inverted column ranges clamp to zero width via saturating subtraction so no negative-width stroke is emitted (`PROG-072`).
fn paint_underline_span<S: TerminalPaintSurface>(
    span: CoalescedUnderlineSpan,
    underline_y: Pixels,
    metrics: GridRenderMetrics,
    surface: &mut S,
) {
    let span_cols = span.end_col.saturating_sub(span.start_col);
    if span_cols == 0 {
        return;
    }
    let origin = Point::new(
        metrics.origin_x + metrics.cell_width * (span.start_col as f32),
        underline_y,
    );
    let style = UnderlineStyle {
        color: Some(to_hsla(span.color)),
        thickness: px(UNDERLINE_THICKNESS_PX),
        wavy: false,
    };
    surface.paint_underline(origin, metrics.cell_width * (span_cols as f32), &style);
}

/// Emits one monochrome glyph or polychrome emoji primitive onto `surface`, logging any backend paint error.
#[inline]
fn emit_glyph_or_emoji<S: TerminalPaintSurface>(
    surface: &mut S,
    origin: Point<Pixels>,
    font_id: FontId,
    glyph_id: <S::Line as ShapedSegmentLine>::Glyph,
    font_size: Pixels,
    color: Hsla,
    is_emoji: bool,
) {
    let result = if is_emoji {
        surface.paint_emoji(origin, font_id, glyph_id, font_size)
    } else {
        surface.paint_glyph(origin, font_id, glyph_id, font_size, color)
    };
    if let Err(err) = result {
        eprintln!("owo-mux failed to paint terminal glyph: {err}");
    }
}

/// Maps UTF-8 byte offsets in a narrow single-scalar segment to column offsets in amortized O(1) without allocating.
struct ByteColCursor {
    byte_index: usize,
    col: usize,
}

impl ByteColCursor {
    /// Returns the column offset for `target_byte` inside `text`, handling RTL backwards jumps safely.
    #[inline]
    fn col_for_byte(&mut self, text: &[u8], target_byte: usize) -> usize {
        if target_byte < self.byte_index {
            self.byte_index = 0;
            self.col = 0;
        }
        let end = target_byte.min(text.len());
        while self.byte_index < end {
            if (text[self.byte_index] & 0xC0) != 0x80 {
                self.col += 1;
            }
            self.byte_index += 1;
        }
        self.col
    }
}

/// Paints a shaped line's glyphs onto `surface`, optionally snapping each cluster to the monospace cell grid.
#[allow(clippy::too_many_arguments)]
fn paint_shaped_line<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    line: &S::Line,
    origin_x: Pixels,
    row_y: Pixels,
    snap_to_cell_grid: bool,
    skip_ascii_spaces: bool,
    mut color_for_byte: impl FnMut(usize) -> Hsla,
    surface: &mut S,
) {
    let baseline_y = baseline_y_for_row(
        row_y,
        frame.metrics.line_height,
        line.ascent(),
        line.descent(),
    );
    let font_size = line.font_size();
    let text_bytes = line.text().as_bytes();
    let is_ascii_text = text_bytes.is_ascii();
    let mut col_cursor = ByteColCursor {
        byte_index: 0,
        col: 0,
    };
    let mut last_cluster: Option<(usize, Pixels, Pixels)> = None;

    line.for_each_glyph(|font_id, glyph_id, position, byte_index, is_emoji| {
        if skip_ascii_spaces
            && !is_emoji
            && text_bytes.get(byte_index) == Some(&b' ')
            && text_bytes
                .get(byte_index.saturating_add(1))
                .is_none_or(u8::is_ascii)
        {
            return;
        }
        let glyph_x = if snap_to_cell_grid {
            match last_cluster {
                Some((cluster_byte, cluster_origin_x, cluster_pos_x))
                    if cluster_byte == byte_index =>
                {
                    cluster_origin_x + (position.x - cluster_pos_x)
                }
                _ => {
                    let col = if is_ascii_text {
                        byte_index
                    } else {
                        col_cursor.col_for_byte(text_bytes, byte_index)
                    };
                    let snapped_x = origin_x + frame.metrics.cell_width * (col as f32);
                    last_cluster = Some((byte_index, snapped_x, position.x));
                    snapped_x
                }
            }
        } else {
            origin_x + position.x
        };
        if glyph_x >= frame.bounds_right {
            return;
        }
        let color = if is_emoji {
            frame.default_fg_hsla
        } else {
            color_for_byte(byte_index)
        };
        emit_glyph_or_emoji(
            surface,
            Point::new(glyph_x, baseline_y),
            font_id,
            glyph_id,
            font_size,
            color,
            is_emoji,
        );
    });
}

/// Paints one terminal row in a single pass: ASCII prefixes directly via `AsciiGlyphTable`, falling back to `ShapedRowCache` on the first non-ASCII/wide/missing cell.
#[allow(clippy::too_many_arguments)]
fn paint_row<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    row_cells: &[TerminalCell],
    row_meta: TerminalRowMeta,
    row_y: Pixels,
    snapshot: &TerminalSnapshot,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    shaped_cache: &mut ShapedRowCache<S::Line>,
    surface: &mut S,
) {
    let mut active_underline: Option<CoalescedUnderlineSpan> = None;
    let mut fallback_start: Option<usize> = Some(0);

    if !frame.uses_custom_shaping
        && !row_meta.has_graphemes
        && let Some(ascii_table) = shaped_cache.ascii_table()
    {
        let (underline_ascent, underline_descent) = ascii_table.regular_metrics().unwrap_or((
            frame.metrics.font_size * FALLBACK_ASCENT_RATIO,
            frame.metrics.font_size * FALLBACK_DESCENT_RATIO,
        ));
        let underline_y = underline_y_for_row(
            row_y,
            frame.metrics.line_height,
            underline_ascent,
            underline_descent,
        );
        fallback_start = None;

        for (col_index, cell) in row_cells.iter().enumerate() {
            if cell.display_width != 1 {
                fallback_start = Some(col_index);
                break;
            }
            let is_blank = cell.style.invisible || cell.glyph.is_empty();
            if is_blank && !cell.style.underline {
                if let Some(span) = active_underline.take() {
                    paint_underline_span(span, underline_y, frame.metrics, surface);
                }
                continue;
            }
            let direct_glyph = if is_blank {
                None
            } else {
                let Some(entry) = cell
                    .glyph
                    .inline_char()
                    .and_then(|ch| ascii_table.lookup(cell.style.bold, cell.style.italic, ch))
                else {
                    fallback_start = Some(col_index);
                    break;
                };
                Some(entry)
            };

            let fg = resolve_row_cell_fg(
                col_index,
                cell.style,
                frame.palette,
                frame.minimum_contrast,
                row_selection,
            );
            if let Some((font_id, glyph_id, ascent, descent)) = direct_glyph {
                let glyph_x =
                    frame.metrics.origin_x + frame.metrics.cell_width * (col_index as f32);
                if glyph_x < frame.bounds_right {
                    let color = if fg == frame.palette.default_fg {
                        frame.default_fg_hsla
                    } else {
                        to_hsla(fg)
                    };
                    let baseline_y =
                        baseline_y_for_row(row_y, frame.metrics.line_height, ascent, descent);
                    emit_glyph_or_emoji(
                        surface,
                        Point::new(glyph_x, baseline_y),
                        font_id,
                        glyph_id,
                        frame.metrics.font_size,
                        color,
                        false,
                    );
                }
            }

            if cell.style.underline {
                advance_underline_span(
                    &mut active_underline,
                    col_index,
                    col_index + 1,
                    fg,
                    |span| paint_underline_span(span, underline_y, frame.metrics, surface),
                );
            } else if let Some(span) = active_underline.take() {
                paint_underline_span(span, underline_y, frame.metrics, surface);
            }
        }

        if fallback_start.is_none() {
            if let Some(span) = active_underline {
                paint_underline_span(span, underline_y, frame.metrics, surface);
            }
            return;
        }
    }

    let start_col = fallback_start.unwrap_or(0);
    let tail_cells = row_cells.get(start_col..).unwrap_or(&[]);
    let cache_key = ShapedRowCacheKey {
        session_id: frame.session_id,
        row_id: row_meta.row_id,
        row_generation: row_meta.row_generation,
        selection_range: row_selection.map(|(cols, _)| cols),
        selection_fg: row_selection.map(|(_, colors)| colors.foreground),
        default_fg: frame.palette.default_fg,
        default_bg: frame.palette.default_bg,
        cell_width_bits: frame.cell_width_bits,
        font_size_bits: frame.font_size_bits,
        scale_factor_bits: frame.scale_factor_bits,
        font_config_hash: frame.font_config_hash,
        minimum_contrast_bits: frame.minimum_contrast_bits,
    };

    let regular_metrics = shaped_cache.regular_underline_metrics(frame);
    if cache_key.is_cacheable() {
        let mut shaped_metrics: Option<(Pixels, Pixels)> = None;
        if let Some(cached_row) = shaped_cache.get_or_insert_row(cache_key, |scratch| {
            let row = shape_row_into_cached(
                frame,
                tail_cells,
                start_col,
                snapshot,
                row_selection,
                regular_metrics,
                scratch,
                surface,
            );
            if !row.segments.is_empty() {
                shaped_metrics = Some((row.underline_ascent, row.underline_descent));
            }
            row
        }) {
            paint_cached_row_direct(frame, cached_row, row_y, active_underline, surface);
        }
        if let Some(metrics) = shaped_metrics {
            shaped_cache.record_custom_underline_metrics(frame, metrics);
        }
    } else {
        let cached_row = shape_row_into_cached(
            frame,
            tail_cells,
            start_col,
            snapshot,
            row_selection,
            regular_metrics,
            &mut shaped_cache.scratch,
            surface,
        );
        if !cached_row.segments.is_empty() {
            shaped_cache.record_custom_underline_metrics(
                frame,
                (cached_row.underline_ascent, cached_row.underline_descent),
            );
        }
        paint_cached_row_direct(frame, &cached_row, row_y, active_underline, surface);
    }
}

/// Cursor tracking the active foreground color run while iterating positioned glyphs in a `CachedShapedSegment`.
struct DecorationCursor {
    /// Index of the next unread `CachedDecorationRun` slice entry.
    next_index: usize,
    /// Inclusive UTF-8 byte start of the currently active color run.
    range_start: usize,
    /// Exclusive UTF-8 byte end of the currently active color run.
    range_end: usize,
    /// Active foreground color for `range_start..range_end`.
    color: Hsla,
}

impl DecorationCursor {
    /// Creates a decoration cursor seeded with `default_color` before scanning a segment's runs.
    fn new(default_color: Hsla) -> Self {
        Self {
            next_index: 0,
            range_start: 0,
            range_end: 0,
            color: default_color,
        }
    }

    /// Resolves foreground color at `byte_index` in amortized O(1) for LTR runs while handling RTL jumps safely (`RULE-025`).
    ///
    /// Run end offsets clamp with saturating addition so malformed run lengths cannot overflow (`PROG-072`).
    #[inline]
    fn color_for_byte(&mut self, decorations: &[CachedDecorationRun], byte_index: usize) -> Hsla {
        if byte_index >= self.range_start && byte_index < self.range_end {
            return self.color;
        }
        if byte_index < self.range_start {
            self.next_index = 0;
            self.range_start = 0;
            self.range_end = 0;
        }
        while let Some(decoration) = decorations.get(self.next_index) {
            let start = self.range_end;
            let end = start.saturating_add(decoration.len);
            self.next_index += 1;
            self.range_start = start;
            self.range_end = end;
            self.color = decoration.color;
            if byte_index < end {
                return self.color;
            }
        }
        self.color
    }
}

/// Paints a `CachedShapedRow` directly from `LineLayout::runs` inside Pass 2's single layer, merging any carried prefix underline.
fn paint_cached_row_direct<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    cached_row: &CachedShapedRow<S::Line>,
    row_y: Pixels,
    mut active_underline: Option<CoalescedUnderlineSpan>,
    surface: &mut S,
) {
    for segment in &cached_row.segments {
        let origin_x =
            frame.metrics.origin_x + frame.metrics.cell_width * (segment.start_col as f32);
        let mut cursor = DecorationCursor::new(frame.default_fg_hsla);
        paint_shaped_line(
            frame,
            &segment.line,
            origin_x,
            row_y,
            segment.skip_ascii_spaces,
            segment.skip_ascii_spaces,
            |byte_index| cursor.color_for_byte(&segment.decorations, byte_index),
            surface,
        );
    }

    if active_underline.is_some() || !cached_row.underlines.is_empty() {
        let underline_y = underline_y_for_row(
            row_y,
            frame.metrics.line_height,
            cached_row.underline_ascent,
            cached_row.underline_descent,
        );
        for &span in &cached_row.underlines {
            advance_underline_span(
                &mut active_underline,
                span.start_col,
                span.end_col,
                span.color,
                |done| paint_underline_span(done, underline_y, frame.metrics, surface),
            );
        }
        if let Some(span) = active_underline {
            paint_underline_span(span, underline_y, frame.metrics, surface);
        }
    }
}

/// Plans trimmed non-blank shaping segments into reusable `scratch` buffers without allocating per row (`RULE-024`).
///
/// Flushes open narrow segments on any wide blank/invisible cell or orphan `display_width == 0` spacer so subsequent
/// columns stay locked to their exact grid offset; blank counts clamp via saturating addition (`PROG-072`).
fn plan_row_shaping_segments(
    row_cells: &[TerminalCell],
    start_col_offset: usize,
    snapshot: &TerminalSnapshot,
    palette: TerminalPalette,
    minimum_contrast: f64,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    scratch: &mut ShapingScratch,
) {
    scratch.text.clear();
    scratch.planned_runs.clear();
    scratch.planned_segments.clear();

    struct NarrowSegmentState {
        start_col: Option<usize>,
        text_start: usize,
        runs_start: usize,
        current_key: Option<TextRunStyleKey>,
        pending_blanks: usize,
    }

    impl NarrowSegmentState {
        fn flush(&mut self, scratch: &mut ShapingScratch) {
            if let Some(start_col) = self.start_col.take()
                && scratch.text.len() > self.text_start
            {
                scratch.planned_segments.push(PlannedSegmentRange {
                    start_col,
                    text_start: self.text_start,
                    text_end: scratch.text.len(),
                    runs_start: self.runs_start,
                    runs_end: scratch.planned_runs.len(),
                    force_monospace: true,
                });
            }
            self.current_key = None;
            self.pending_blanks = 0;
        }
    }

    let mut narrow = NarrowSegmentState {
        start_col: None,
        text_start: 0,
        runs_start: 0,
        current_key: None,
        pending_blanks: 0,
    };
    let mut inline_buf = [0u8; 4];

    for (offset, cell) in row_cells.iter().enumerate() {
        let col_index = start_col_offset.saturating_add(offset);
        if cell.display_width == 0 {
            if narrow.start_col.is_some() {
                narrow.flush(scratch);
            }
            continue;
        }

        let is_blank_cell = cell.style.invisible || cell.glyph.is_empty();
        let resolved_glyph = if is_blank_cell {
            ""
        } else {
            snapshot.cell_text(cell, &mut inline_buf)
        };
        let effective_blank = is_blank_cell
            || resolved_glyph.is_empty()
            || (cell.display_width == 1
                && !cell.glyph.is_grapheme_cluster()
                && resolved_glyph == " ");

        if effective_blank {
            if narrow.start_col.is_some() {
                narrow.pending_blanks = narrow
                    .pending_blanks
                    .saturating_add(usize::from(cell.display_width));
                if narrow.pending_blanks >= MIN_INTERNAL_BLANK_GAP_TO_SPLIT {
                    narrow.flush(scratch);
                }
            }
            continue;
        }

        let fg = resolve_row_cell_fg(
            col_index,
            cell.style,
            palette,
            minimum_contrast,
            row_selection,
        );
        let key = TextRunStyleKey {
            fg,
            bold: cell.style.bold,
            italic: cell.style.italic,
        };

        // Paint wide CJK/emoji cells or multi-scalar grapheme clusters individually at their exact
        // column x-offset so GPUI's monospace `force_width` never shifts subsequent columns left.
        if cell.display_width > 1 || cell.glyph.is_grapheme_cluster() {
            narrow.flush(scratch);
            let text_start = scratch.text.len();
            scratch.text.push_str(resolved_glyph);
            let runs_start = scratch.planned_runs.len();
            scratch.planned_runs.push(PlannedTextRun {
                len: resolved_glyph.len(),
                key,
            });
            scratch.planned_segments.push(PlannedSegmentRange {
                start_col: col_index,
                text_start,
                text_end: scratch.text.len(),
                runs_start,
                runs_end: scratch.planned_runs.len(),
                force_monospace: false,
            });
            continue;
        }

        if narrow.start_col.is_none() {
            narrow.start_col = Some(col_index);
            narrow.text_start = scratch.text.len();
            narrow.runs_start = scratch.planned_runs.len();
            narrow.pending_blanks = 0;
        } else if narrow.pending_blanks > 0 {
            for _ in 0..narrow.pending_blanks {
                scratch.text.push(' ');
            }
            if scratch.planned_runs.len() > narrow.runs_start
                && let Some(last_run) = scratch.planned_runs.last_mut()
            {
                last_run.len += narrow.pending_blanks;
            } else {
                scratch.planned_runs.push(PlannedTextRun {
                    len: narrow.pending_blanks,
                    key,
                });
                narrow.current_key = Some(key);
            }
            narrow.pending_blanks = 0;
        }

        scratch.text.push_str(resolved_glyph);
        if narrow.current_key == Some(key)
            && scratch.planned_runs.len() > narrow.runs_start
            && let Some(last_run) = scratch.planned_runs.last_mut()
        {
            last_run.len += resolved_glyph.len();
        } else {
            scratch.planned_runs.push(PlannedTextRun {
                len: resolved_glyph.len(),
                key,
            });
            narrow.current_key = Some(key);
        }
    }

    narrow.flush(scratch);
}

/// Shapes one fallback terminal row into a `CachedShapedRow`, reusing `scratch` buffers and coalescing underlines.
///
/// Prefers `regular_underline_metrics` (regular monospace face metrics from `AsciiGlyphTable`) over shaped segment
/// metrics so emoji-leading rows keep their underlines vertically aligned with adjacent ASCII rows.
#[allow(clippy::too_many_arguments)]
fn shape_row_into_cached<S: TerminalPaintSurface>(
    frame: FrameRenderContext<'_>,
    row_cells: &[TerminalCell],
    start_col_offset: usize,
    snapshot: &TerminalSnapshot,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    regular_underline_metrics: Option<(Pixels, Pixels)>,
    scratch: &mut ShapingScratch,
    surface: &S,
) -> CachedShapedRow<S::Line> {
    plan_row_shaping_segments(
        row_cells,
        start_col_offset,
        snapshot,
        frame.palette,
        frame.minimum_contrast,
        row_selection,
        scratch,
    );

    let mut segments = Vec::with_capacity(scratch.planned_segments.len());
    let mut shaped_underline_metrics: Option<(Pixels, Pixels)> = None;
    let font_family = frame.config.effective_font_family();
    let font_features = frame.config.gpui_font_features();

    for plan_idx in 0..scratch.planned_segments.len() {
        let Some(plan) = scratch.planned_segments.get(plan_idx).copied() else {
            continue;
        };
        let Some(segment_str) = scratch.text.get(plan.text_start..plan.text_end) else {
            continue;
        };
        let Some(planned_runs) = scratch.planned_runs.get(plan.runs_start..plan.runs_end) else {
            continue;
        };

        scratch.runs.clear();
        let mut decorations: Vec<CachedDecorationRun> = Vec::with_capacity(planned_runs.len());
        for run in planned_runs {
            let color = to_hsla(run.key.fg);
            scratch.runs.push(make_text_run(
                run.len,
                run.key,
                color,
                &font_family,
                &font_features,
            ));
            if let Some(last_decoration) = decorations.last_mut()
                && last_decoration.color == color
            {
                last_decoration.len += run.len;
            } else {
                decorations.push(CachedDecorationRun {
                    len: run.len,
                    color,
                });
            }
        }

        let force_width = (plan.force_monospace && !frame.uses_custom_shaping)
            .then_some(frame.metrics.cell_width);
        let shaped = surface.shape_line(
            SharedString::new(segment_str),
            frame.metrics.font_size,
            &scratch.runs,
            force_width,
        );
        if shaped_underline_metrics.is_none() {
            shaped_underline_metrics = Some((shaped.ascent(), shaped.descent()));
        }
        segments.push(CachedShapedSegment {
            start_col: plan.start_col,
            skip_ascii_spaces: plan.force_monospace,
            line: shaped,
            decorations,
        });
    }

    let mut underlines = Vec::new();
    collect_row_underline_spans(
        row_cells,
        start_col_offset,
        frame.palette,
        frame.minimum_contrast,
        row_selection,
        &mut underlines,
    );
    let (underline_ascent, underline_descent) = if frame.uses_custom_shaping {
        shaped_underline_metrics.or(regular_underline_metrics)
    } else {
        regular_underline_metrics.or(shaped_underline_metrics)
    }
    .unwrap_or((
        frame.metrics.font_size * FALLBACK_ASCENT_RATIO,
        frame.metrics.font_size * FALLBACK_DESCENT_RATIO,
    ));

    CachedShapedRow {
        segments,
        underlines,
        underline_ascent,
        underline_descent,
    }
}

/// Builds a GPUI `TextRun` of `byte_len` bytes from a resolved `TextRunStyleKey`, precomputed `color`, font family, and OpenType features.
fn make_text_run(
    byte_len: usize,
    key: TextRunStyleKey,
    color: Hsla,
    font_family: &SharedString,
    font_features: &FontFeatures,
) -> TextRun {
    TextRun {
        len: byte_len,
        font: terminal_font_with_family(font_family, font_features, key.bold, key.italic),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// Constructs a monospace terminal `Font` for `font_family`, `font_features`, and bold/italic flags.
fn terminal_font_with_family(
    font_family: &SharedString,
    font_features: &FontFeatures,
    bold: bool,
    italic: bool,
) -> Font {
    Font {
        family: font_family.clone(),
        features: font_features.clone(),
        fallbacks: None,
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// Clamps a positive logical pixel dimension into `[1, MAX_MOUSE_SURFACE_DIMENSION_PX]`.
fn clamp_surface_pixel_u32(raw: f32) -> u32 {
    if !raw.is_finite() || raw <= 1.0 {
        return 1;
    }
    raw.round().clamp(1.0, MAX_MOUSE_SURFACE_DIMENSION_PX) as u32
}

/// Converts a core `TerminalRgb` into GPUI `Hsla`.
fn to_hsla(color: TerminalRgb) -> Hsla {
    rgb(color.to_u32()).into()
}

/// Adds `delta_px` to the carried sub-line `remainder_px` and returns the whole lines to scroll (clamped to
/// `MAX_SCROLL_LINES_PER_EVENT`) plus the new remainder; a direction flip drops the old remainder.
pub fn accumulate_scroll_lines(
    remainder_px: f32,
    delta_px: f32,
    line_height_px: f32,
) -> (isize, f32) {
    let carried = if remainder_px * delta_px < 0.0 {
        0.0
    } else {
        remainder_px
    };
    split_scroll_lines(carried + delta_px, line_height_px)
}

/// Splits `accumulated_px` into whole lines (clamped to `MAX_SCROLL_LINES_PER_EVENT`) and the sub-line remainder.
fn split_scroll_lines(accumulated_px: f32, line_height_px: f32) -> (isize, f32) {
    // Snap f32 drift so ten 0.1-line ticks land on exactly one line instead of 0.9999.
    let whole_lines = (accumulated_px / line_height_px + 1e-4_f32.copysign(accumulated_px)).trunc();
    let clamped = whole_lines.clamp(
        -(MAX_SCROLL_LINES_PER_EVENT as f32),
        MAX_SCROLL_LINES_PER_EVENT as f32,
    ) as isize;
    (clamped, accumulated_px - whole_lines * line_height_px)
}

/// Turns one wheel event into whole lines to scroll plus the new pixel remainder: a trackpad gesture start drops
/// the old remainder in local scrollback, and a wheel click scrolls at least one line before `scroll_multiplier` since
/// macOS reports slow clicks as ~0.1 line. A non-finite delta scrolls nothing and keeps the remainder.
///
/// While `remainder_is_painted` (the grid is drawn offset by it) outside mouse-tracking mode, trackpad deltas always
/// carry it, even across a gesture start or direction flip, so the view never jumps. In `mouse_tracking` mode
/// (discrete TUI wheel reports without smooth pixel painting), trackpad deltas preserve the remainder across gesture
/// starts and use a half-line step threshold so short flicks scroll responsively without a dead-zone.
pub fn wheel_scroll_lines(
    event: &ScrollWheelEvent,
    remainder_px: f32,
    remainder_is_painted: bool,
    mouse_tracking: bool,
    scroll_multiplier: f32,
    line_height_px: f32,
) -> (isize, f32) {
    let step_px = if mouse_tracking {
        (line_height_px * MOUSE_TRACKING_SCROLL_STEP_FACTOR).max(1.0)
    } else {
        line_height_px
    };
    let delta_px = match event.delta {
        ScrollDelta::Lines(point) if point.y == 0.0 => 0.0,
        ScrollDelta::Lines(point) => {
            point.y.signum() * point.y.abs().max(1.0) * scroll_multiplier * step_px
        }
        ScrollDelta::Pixels(point) => {
            f32::from(point.y) * scroll_multiplier / f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER)
        }
    };
    if !delta_px.is_finite() {
        return (0, remainder_px);
    }
    if !mouse_tracking && remainder_is_painted && matches!(event.delta, ScrollDelta::Pixels(_)) {
        return split_scroll_lines(remainder_px + delta_px, line_height_px);
    }
    let carried_px = if matches!(event.touch_phase, TouchPhase::Started) && !mouse_tracking {
        0.0
    } else {
        remainder_px
    };
    accumulate_scroll_lines(carried_px, delta_px, step_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faint_cells_dim_fg_toward_cell_bg_but_keep_selection_fg() {
        let rgb_of = TerminalRgb::from_u32;
        let palette = TerminalPalette {
            default_fg: rgb_of(0xF0F0F0),
            default_bg: rgb_of(0x101010),
            cursor: None,
        };
        let faint = TerminalCellStyle {
            faint: true,
            ..TerminalCellStyle::default()
        };
        assert_eq!(
            resolve_cell_colors(faint, palette),
            (None, rgb_of(0x808080))
        );
        assert_eq!(
            resolve_cell_colors(TerminalCellStyle::default(), palette).1,
            palette.default_fg
        );

        let faint_bold_on_bg = TerminalCellStyle {
            fg: Some(rgb_of(0xFF0000)),
            bg: Some(rgb_of(0x0000FF)),
            bold: true,
            ..faint
        };
        assert_eq!(
            resolve_cell_colors(faint_bold_on_bg, palette),
            (Some(rgb_of(0x0000FF)), rgb_of(0x7F007F))
        );

        let faint_inverse = TerminalCellStyle {
            inverse: true,
            ..faint
        };
        assert_eq!(
            resolve_cell_colors(faint_inverse, palette),
            (Some(rgb_of(0xF0F0F0)), rgb_of(0x808080))
        );

        let selection = TerminalSelectionColors {
            background: rgb_of(0x334466),
            foreground: rgb_of(0xFFFFFF),
        };
        assert_eq!(
            resolve_row_cell_fg(0, faint, palette, 1.0, Some(((0, 4), selection))),
            rgb_of(0xFFFFFF)
        );
    }

    #[test]
    fn compute_terminal_size_clamps_both_lower_and_upper_bounds() {
        let tiny = compute_terminal_size_from_pixels(0.0, 0.0, 8.0, 16.0);
        assert_eq!(tiny.cols(), 1);
        assert_eq!(tiny.rows(), 1);

        let nan_bounds = compute_terminal_size_from_pixels(f32::NAN, -50.0, 0.0, -4.0);
        assert_eq!(nan_bounds.cols(), 1);
        assert_eq!(nan_bounds.rows(), 1);

        let huge = compute_terminal_size_from_pixels(100_000.0, 100_000.0, 8.0, 16.0);
        assert_eq!(huge.cols(), MAX_TERMINAL_COLS);
        assert_eq!(huge.rows(), MAX_TERMINAL_ROWS);

        let standard = compute_terminal_size_from_pixels(820.0, 500.0, 8.0, 16.0);
        assert_eq!(standard.cols(), 100);
        assert_eq!(standard.rows(), 30);
        assert_eq!(standard.cell_width_px(), 8);
        assert_eq!(standard.cell_height_px(), 16);
    }

    fn sample_snapshot() -> TerminalSnapshot {
        use owo_mux_core::{
            TerminalCell, TerminalCellStyle, TerminalCursor, TerminalPalette, TerminalRowMeta,
        };
        let rows_text = ["hello world", "second line", ""];
        let mut cells = Vec::with_capacity(rows_text.len() * 12);
        for text in rows_text {
            let mut count = 0usize;
            for ch in text.chars() {
                cells.push(TerminalCell::from_char(ch, TerminalCellStyle::default(), 1));
                count += 1;
            }
            while count < 12 {
                cells.push(TerminalCell::blank());
                count += 1;
            }
        }
        TerminalSnapshot {
            cols: 12,
            rows: 3,
            cells,
            row_meta: vec![TerminalRowMeta::default(); 3],
            graphemes: Vec::new(),
            cursor: TerminalCursor::new(0, 0, true),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        }
    }

    #[test]
    fn shaped_row_cache_reuses_unchanged_rows_across_scrolls_invalidates_on_changes_and_bounds_size()
     {
        let mut cache = ShapedRowCache::new();
        let make_key = |row_id: [u64; 2], row_generation: u64| ShapedRowCacheKey {
            session_id: Some(SessionId::new(1)),
            row_id,
            row_generation,
            selection_range: None,
            selection_fg: None,
            default_fg: owo_mux_core::DEFAULT_TERMINAL_FG,
            default_bg: owo_mux_core::DEFAULT_TERMINAL_BG,
            cell_width_bits: 7.8f32.to_bits(),
            font_size_bits: TERMINAL_FONT_SIZE_PX.to_bits(),
            scale_factor_bits: 2.0f32.to_bits(),
            font_config_hash: TerminalRenderConfig::default().font_config_hash(),
            minimum_contrast_bits: 1.0f64.to_bits(),
        };

        assert!(!make_key(ABSENT_ROW_ID, 1).is_cacheable());
        assert!(make_key([1, 42], 1).is_cacheable());

        cache.begin_frame();
        let mut shaped_count = 0usize;
        for id in 1u64..=50 {
            let _ = cache.get_or_insert_row(make_key([1, id], 1), |_| {
                shaped_count += 1;
                CachedShapedRow {
                    segments: vec![CachedShapedSegment {
                        start_col: 0,
                        skip_ascii_spaces: true,
                        line: ShapedLine::default(),
                        decorations: Vec::new(),
                    }],
                    ..CachedShapedRow::default()
                }
            });
        }
        assert_eq!(shaped_count, 50);
        assert_eq!(cache.len(), 50);

        cache.begin_frame();
        for id in 1u64..=50 {
            let _ = cache.get_or_insert_row(make_key([1, id], 1), |_| {
                shaped_count += 1;
                CachedShapedRow::default()
            });
        }
        assert_eq!(shaped_count, 50);

        cache.begin_frame();
        for id in 2u64..=51 {
            let _ = cache.get_or_insert_row(make_key([1, id], 1), |_| {
                shaped_count += 1;
                CachedShapedRow::default()
            });
        }
        assert_eq!(shaped_count, 51);

        let _ = cache.get_or_insert_row(make_key([1, 51], 2), |_| {
            shaped_count += 1;
            CachedShapedRow::default()
        });
        let mut selected_key = make_key([1, 51], 2);
        selected_key.selection_range = Some((0, 5));
        let _ = cache.get_or_insert_row(selected_key, |_| {
            shaped_count += 1;
            CachedShapedRow::default()
        });
        assert_eq!(shaped_count, 53);

        cache.begin_frame();
        for id in 1_000u64..(1_000 + MAX_SHAPED_ROW_CACHE_ENTRIES as u64 + 64) {
            let _ = cache.get_or_insert_row(make_key([2, id], 1), |_| CachedShapedRow::default());
        }
        assert!(cache.len() <= MAX_SHAPED_ROW_CACHE_ENTRIES);
    }

    #[test]
    fn shaped_row_cache_row_zero_miss_at_capacity_preserves_previous_frame_viewport() {
        let mut cache = ShapedRowCache::new();
        let make_key = |session: u64, row_id: u64| ShapedRowCacheKey {
            session_id: Some(SessionId::new(session)),
            row_id: [session, row_id],
            row_generation: 1,
            selection_range: None,
            selection_fg: None,
            default_fg: owo_mux_core::DEFAULT_TERMINAL_FG,
            default_bg: owo_mux_core::DEFAULT_TERMINAL_BG,
            cell_width_bits: 7.8f32.to_bits(),
            font_size_bits: TERMINAL_FONT_SIZE_PX.to_bits(),
            scale_factor_bits: 2.0f32.to_bits(),
            font_config_hash: TerminalRenderConfig::default().font_config_hash(),
            minimum_contrast_bits: 1.0f64.to_bits(),
        };

        let viewport_rows = 65u64;
        let stale_rows = (MAX_SHAPED_ROW_CACHE_ENTRIES as u64) - viewport_rows;
        cache.begin_frame();
        for id in 1..=stale_rows {
            let _ = cache.get_or_insert_row(make_key(99, id), |_| CachedShapedRow::default());
        }

        cache.begin_frame();
        cache.begin_frame();
        for id in 1..=viewport_rows {
            let _ = cache.get_or_insert_row(make_key(1, id), |_| CachedShapedRow::default());
        }
        assert_eq!(cache.len(), MAX_SHAPED_ROW_CACHE_ENTRIES);

        cache.begin_frame();
        let mut miss_count = 0usize;
        let _ = cache.get_or_insert_row(make_key(1, 0), |_| {
            miss_count += 1;
            CachedShapedRow::default()
        });
        for id in 1..viewport_rows {
            let _ = cache.get_or_insert_row(make_key(1, id), |_| {
                miss_count += 1;
                CachedShapedRow::default()
            });
        }
        assert_eq!(
            miss_count, 1,
            "a row-0 miss at capacity must keep all previous-frame viewport rows cached"
        );
        assert!(cache.len() <= MAX_SHAPED_ROW_CACHE_ENTRIES);
    }

    #[test]
    fn cmd_c_copies_only_active_selection_and_cmd_a_selects_full_viewport() {
        let snapshot = sample_snapshot();

        assert_eq!(resolve_selected_copy_text(Some(&snapshot), None), None);

        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), Some(blank_sel)),
            None
        );

        let select_all = TerminalSelection::select_all(&snapshot);
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), select_all).as_deref(),
            Some("hello world\nsecond line")
        );
    }

    #[test]
    fn selection_state_auto_invalidates_across_session_switches() {
        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);

        state.select_all(session_a, &snapshot);
        state.open_context_menu(
            session_a,
            TerminalContextMenuState {
                position: Point::new(px(40.0), px(40.0)),
                target: None,
                word: Some("hello".to_string()),
                line: Some("hello world".to_string()),
                output_block: None,
                markdown_copy: false,
            },
        );
        assert!(state.selection_for(Some(session_a), &snapshot).is_some());
        assert!(state.context_menu_for(Some(session_a)).is_some());

        assert_eq!(state.selection_for(Some(session_b), &snapshot), None);
        assert_eq!(state.context_menu_for(Some(session_b)), None);
        assert_eq!(state.selection_for(None, &snapshot), None);
    }

    /// The selection stays when scrolling pushes it out of view, and another Session's row numbers never evict it.
    #[test]
    fn selection_state_keeps_selection_pinned_to_text_across_scrolling_and_eviction() {
        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let mut state = TerminalSelectionState::new(8.0);
        let mut scrolled = sample_snapshot();
        scrolled.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 4,
        };

        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 0, row: 1 },
            3,
            false,
            scrolled.scrollback,
        );
        assert_eq!(
            state.selection_for(Some(session_a), &scrolled),
            Some(TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 1 },
                TerminalCellPoint { col: 0, row: 1 },
                TerminalSelectionMode::Line,
            ))
        );

        let mut up = sample_snapshot();
        up.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 2,
        };
        assert_eq!(state.selection_for(Some(session_a), &up), None);
        assert!(state.has_selection_for(Some(session_a)));
        let mut one_up = sample_snapshot();
        one_up.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 3,
        };
        assert_eq!(
            state
                .selection_for(Some(session_a), &one_up)
                .map(|selection| selection.anchor.row),
            Some(2)
        );

        let evicting = TerminalScrollback {
            first_row: 6,
            viewport_top: 6,
        };
        assert!(!state.clear_if_evicted(Some(session_a), snapshot.scrollback));
        assert!(!state.clear_if_evicted(Some(SessionId::new(2)), evicting));
        assert!(state.clear_if_evicted(Some(session_a), evicting));
        assert!(!state.has_selection_for(Some(session_a)));
    }

    /// After auto-scroll, a drag past the bottom lands on the new last row and an anchor scrolled off the top clamps to the first visible cell.
    #[test]
    fn selection_drag_keeps_extending_after_the_viewport_scrolls() {
        let session_a = SessionId::new(1);
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(80.0)),
        );
        state.update_geometry(bounds, 8.0, TERMINAL_LINE_HEIGHT_PX);
        let mut top = sample_snapshot();
        top.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 10,
        };
        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 2, row: 0 },
            1,
            false,
            top.scrollback,
        );

        let mut scrolled = sample_snapshot();
        scrolled.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 15,
        };
        let below_canvas = Point::new(px(140.0), px(500.0));
        assert!(state.handle_mouse_drag(Some(session_a), below_canvas, true, Some(&scrolled)));
        let anchored = state.anchored_selection_for(Some(session_a));
        assert_eq!(
            anchored.map(|selection| (selection.anchor, selection.focus.row)),
            Some((TerminalScrollbackPoint { row: 10, col: 2 }, 17))
        );
        assert_eq!(
            state
                .selection_for(Some(session_a), &scrolled)
                .map(|selection| selection.anchor),
            Some(TerminalCellPoint { col: 0, row: 0 })
        );
    }

    #[test]
    fn drag_autoscroll_lines_scrolls_in_the_edge_zone_and_grows_with_distance() {
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(80.0)),
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(10.0))),
            0
        );
        state.update_geometry(bounds, 8.0, 20.0);
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(90.0))),
            0
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(45.0))),
            -1
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(55.0))),
            -1
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(125.0))),
            1
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(145.0))),
            2
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(171.0))),
            3
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(-5_000.0))),
            -(MAX_DRAG_AUTOSCROLL_LINES as isize)
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(f32::NAN))),
            0
        );

        let short = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(60.0)),
        );
        state.update_geometry_with_padding(short, 8.0, 20.0, 10.0, 48.0);
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(80.0))),
            0
        );
        assert_eq!(
            state.drag_autoscroll_lines(Point::new(px(120.0), px(65.0))),
            -1
        );
    }

    #[test]
    fn resolve_anchored_copy_text_reads_snapshot_when_visible_and_scrollback_otherwise() {
        let snapshot = sample_snapshot();
        let visible = AnchoredSelection::from_viewport(
            TerminalSelection::new(
                TerminalCellPoint { col: 0, row: 1 },
                TerminalCellPoint { col: 5, row: 1 },
                TerminalSelectionMode::Character,
            ),
            snapshot.scrollback,
        );
        let from_snapshot =
            resolve_anchored_copy_text::<&str>(Some(&snapshot), Some(visible), |_, _| {
                Err("visible selections must not query scrollback")
            });
        assert_eq!(from_snapshot, Ok(Some("second".to_string())));

        let mut scrolled = sample_snapshot();
        scrolled.scrollback = TerminalScrollback {
            first_row: 0,
            viewport_top: 10,
        };
        let from_scrollback =
            resolve_anchored_copy_text::<&str>(Some(&scrolled), Some(visible), |start, end| {
                assert_eq!(
                    (start, end),
                    (
                        TerminalScrollbackPoint { row: 1, col: 0 },
                        TerminalScrollbackPoint { row: 1, col: 5 }
                    )
                );
                Ok(Some("second".to_string()))
            });
        assert_eq!(from_scrollback, Ok(Some("second".to_string())));

        scrolled.scrollback.first_row = 2;
        assert_eq!(
            resolve_anchored_copy_text::<&str>(Some(&scrolled), Some(visible), |_, _| {
                Err("evicted selections must not query scrollback")
            }),
            Ok(None)
        );
        assert_eq!(
            resolve_anchored_copy_text::<&str>(Some(&snapshot), None, |_, _| Ok(None)),
            Ok(None)
        );
    }

    #[test]
    fn clamp_context_menu_origin_keeps_menu_inside_window_bounds() {
        let width = crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX;
        let (x, y) = clamp_menu_origin(
            1300.0,
            840.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x, 1360.0 - width - TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(
            y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );

        let (nan_x, nan_y) = clamp_menu_origin(
            f32::NAN,
            -20.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            800.0,
            600.0,
        );
        assert_eq!(nan_x, TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(nan_y, TERMINAL_CONTEXT_MENU_MARGIN_PX);
    }

    #[test]
    fn clamp_menu_origin_respects_custom_menu_height_for_sidebar_context_menu() {
        let max_y =
            860.0 - crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX;
        let (x_at_boundary, y_at_boundary) = clamp_menu_origin(
            240.0,
            max_y,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_at_boundary, 240.0);
        assert_eq!(y_at_boundary, max_y);

        let (x_past_boundary, y_past_boundary) = clamp_menu_origin(
            240.0,
            max_y + 1.0,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_past_boundary, 240.0);
        assert_eq!(y_past_boundary, max_y);
    }

    #[test]
    fn mouse_gesture_state_distinguishes_zero_drag_click_from_drag_and_tracks_reported_buttons() {
        use owo_mux_core::TerminalMouseButton;

        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(80.0)),
        );
        state.update_geometry(bounds, 8.0, TERMINAL_LINE_HEIGHT_PX);

        let cell_2_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 18.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        let cell_4_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 34.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        assert!(state.contains_point(cell_2_0_pos));
        assert!(!state.contains_point(Point::new(px(20.0), px(20.0))));

        let surface_hit = state.mouse_surface_and_position(cell_2_0_pos, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, sx, sy, cell)) = surface_hit {
            assert_eq!(surface.width_px, 120);
            assert_eq!(surface.height_px, 80);
            assert_eq!(surface.padding_x_px, TERMINAL_PADDING_PX as u32);
            assert_eq!(surface.padding_y_px, TERMINAL_PADDING_PX as u32);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 0 });
            assert!((sx - 28.0).abs() < 0.01);
            assert!((sy - 14.0).abs() < 0.01);
        }

        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 2, row: 0 },
            1,
            false,
            snapshot.scrollback,
        );
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            Some(TerminalCellPoint { col: 2, row: 0 })
        );

        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 2, row: 0 },
            1,
            false,
            snapshot.scrollback,
        );
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert!(state.handle_mouse_drag(Some(session_a), cell_4_0_pos, true, Some(&snapshot)));
        assert!(state.handle_mouse_drag(Some(session_a), cell_2_0_pos, true, Some(&snapshot)));
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            None
        );

        state.begin_reported_button(session_a, TerminalMouseButton::Right);
        assert_eq!(
            state.reported_button_for(Some(session_a)),
            Some(TerminalMouseButton::Right)
        );
        assert_eq!(state.reported_button_for(Some(session_b)), None);
        assert!(!state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Left));
        assert!(state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Right));
        assert_eq!(state.reported_button_for(Some(session_a)), None);

        let origin_cell = TerminalCellPoint { col: 0, row: 0 };
        state.handle_left_mouse_down(session_a, origin_cell, 1, false, snapshot.scrollback);
        state.arm_click_to_cursor(session_a, origin_cell);
        assert_eq!(
            state.take_click_to_cursor_target(
                Some(session_a),
                Point::new(px(10.0), px(10.0)),
                Some(&snapshot)
            ),
            None
        );

        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 0, row: 0 },
            2,
            false,
            snapshot.scrollback,
        );
        assert!(state.selection_for(Some(session_a), &snapshot).is_some());
        state.handle_left_mouse_down(
            session_a,
            TerminalCellPoint { col: 6, row: 0 },
            2,
            false,
            snapshot.scrollback,
        );
        assert_eq!(
            state.selection_for(Some(session_a), &snapshot),
            Some(TerminalSelection::new(
                TerminalCellPoint { col: 6, row: 0 },
                TerminalCellPoint { col: 6, row: 0 },
                TerminalSelectionMode::Word,
            ))
        );
    }

    #[test]
    fn selection_geometry_hit_tests_and_reports_surface_with_zoomed_line_height() {
        let snapshot = sample_snapshot();
        let mut state = TerminalSelectionState::new(12.0);
        let bounds = Bounds::new(
            Point::new(px(40.0), px(20.0)),
            Size::new(px(300.0), px(200.0)),
        );
        let zoomed_cell_width = 12.0;
        let zoomed_line_height = 29.0;
        state.update_geometry(bounds, zoomed_cell_width, zoomed_line_height);
        assert_eq!(state.canvas_bounds(), Some(bounds));

        let row_1_point = Point::new(
            px(40.0 + TERMINAL_PADDING_PX + 26.0),
            px(20.0 + TERMINAL_PADDING_PX + 32.0),
        );
        assert_eq!(
            state.hit_test(row_1_point, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 1 })
        );

        let surface_hit = state.mouse_surface_and_position(row_1_point, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, _, _, cell)) = surface_hit {
            assert_eq!(surface.cell_width_px, 12);
            assert_eq!(surface.cell_height_px, 29);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 1 });
        }

        let metrics = TerminalCanvasMetrics {
            font_size_px: 20.0,
            line_height_px: zoomed_line_height,
            cell_width: px(zoomed_cell_width),
        };
        assert_eq!(metrics.font_size_px, 20.0);
        assert_eq!(metrics.line_height_px, 29.0);
    }

    #[test]
    fn dynamic_context_menu_height_and_clamping_fit_variable_item_counts_inside_viewport() {
        let min_height = estimate_terminal_context_menu_height(3, 1);
        let full_height = estimate_terminal_context_menu_height(8, 1);
        assert!(full_height > min_height);

        let (x, y) = clamp_menu_origin(
            1350.0,
            850.0,
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            full_height,
            1360.0,
            860.0,
        );
        assert_eq!(
            x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(y, 860.0 - full_height - TERMINAL_CONTEXT_MENU_MARGIN_PX);

        let (fallback_x, fallback_y) =
            clamp_menu_origin(1350.0, 850.0, f32::NAN, -5.0, 1360.0, 860.0);
        assert_eq!(
            fallback_x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(
            fallback_y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
    }

    #[test]
    fn cmd_shift_c_and_cmd_click_helpers_enforce_selection_fallback_and_safe_url_policy() {
        let snapshot = sample_snapshot();
        let word_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 0 },
            TerminalCellPoint { col: 4, row: 0 },
            TerminalSelectionMode::Character,
        );
        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );

        let mut loaded_when_selected = false;
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(
                resolve_selected_copy_text(Some(&snapshot), Some(word_sel)),
                || {
                    loaded_when_selected = true;
                    Ok(Some("full visible".to_string()))
                }
            ),
            Ok(Some("hello".to_string()))
        );
        assert!(!loaded_when_selected);

        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(
                resolve_selected_copy_text(Some(&snapshot), Some(blank_sel)),
                || { Ok(Some("full visible".to_string())) }
            ),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(None, || {
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(None, || Ok(Some(String::new()))),
            Ok(None)
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(None, || Err("vt error")),
            Err("vt error")
        );

        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("https://example.com/osc8")
            )
            .as_deref(),
            Some("https://example.com/osc8")
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("file:///System/Applications/Calculator.app")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("javascript:alert(1)")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(&snapshot, TerminalCellPoint { col: 1, row: 0 }, None),
            None
        );

        let www_line = "open www.example.com/docs/intro.";
        let www_cells: Vec<TerminalCell> = www_line
            .chars()
            .map(|ch| TerminalCell::from_char(ch, TerminalCellStyle::default(), 1))
            .collect();
        let www_snapshot = TerminalSnapshot {
            cols: www_cells.len() as u16,
            rows: 1,
            cells: www_cells,
            row_meta: vec![TerminalRowMeta::default()],
            graphemes: Vec::new(),
            cursor: owo_mux_core::TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        assert_eq!(
            resolve_cmd_click_open_url(&www_snapshot, TerminalCellPoint { col: 8, row: 0 }, None)
                .as_deref(),
            Some("https://www.example.com/docs/intro")
        );
    }

    #[test]
    fn terminal_surface_palette_applies_theme_defaults_preserves_osc_overrides_and_keeps_light_ansi_legible()
     {
        use crate::theme::wcag_contrast_ratio;
        use owo_mux_core::{
            DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, TerminalCellStyle,
            TerminalPalette, ThemeColors, ThemePreset,
        };

        let mono_light = ThemeColors::from_preset(ThemePreset::MonochromeLight);
        let resolved_light =
            resolve_terminal_surface_palette(TerminalPalette::default(), mono_light);
        assert_eq!(resolved_light.default_bg.to_u32(), mono_light.terminal_bg);
        assert_eq!(resolved_light.default_fg.to_u32(), mono_light.terminal_fg);
        assert_eq!(
            resolved_light.cursor.map(TerminalRgb::to_u32),
            Some(mono_light.terminal_cursor)
        );

        let custom_osc_palette = TerminalPalette {
            default_fg: TerminalRgb {
                r: 0x11,
                g: 0x22,
                b: 0x33,
            },
            default_bg: TerminalRgb {
                r: 0x44,
                g: 0x55,
                b: 0x66,
            },
            cursor: Some(TerminalRgb {
                r: 0xAA,
                g: 0xBB,
                b: 0xCC,
            }),
        };
        assert_eq!(
            resolve_terminal_surface_palette(custom_osc_palette, mono_light),
            custom_osc_palette
        );

        let none_cursor = TerminalPalette {
            default_fg: DEFAULT_TERMINAL_FG,
            default_bg: DEFAULT_TERMINAL_BG,
            cursor: None,
        };
        let resolved_none = resolve_terminal_surface_palette(none_cursor, mono_light);
        assert_eq!(
            resolved_none.cursor.map(TerminalRgb::to_u32),
            Some(mono_light.terminal_cursor)
        );

        let ansi_colors = [
            TerminalRgb {
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0xE5,
                g: 0xE5,
                b: 0xE5,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0xFF,
                b: 0x55,
            },
            TerminalRgb {
                r: 0x55,
                g: 0xFF,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0x55,
                g: 0xFF,
                b: 0x55,
            },
            TerminalRgb {
                r: 0x00,
                g: 0xFF,
                b: 0x00,
            },
            TerminalRgb {
                r: 0x00,
                g: 0xCD,
                b: 0x00,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0x00,
                b: 0x00,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0x00,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0xC0,
                g: 0x20,
                b: 0x20,
            },
        ];
        for light_preset in [ThemePreset::MonochromeLight, ThemePreset::SlateLight] {
            let light_colors = ThemeColors::from_preset(light_preset);
            let surface =
                resolve_terminal_surface_palette(TerminalPalette::default(), light_colors);
            for ansi in ansi_colors {
                let adjusted =
                    resolve_readable_terminal_fg(ansi, surface.default_bg, surface.default_fg);
                let contrast = wcag_contrast_ratio(adjusted, surface.default_bg);
                assert!(
                    contrast >= 4.5,
                    "expected >= 4.5 contrast for ANSI {ansi:?} on {light_preset:?} ({:?}), got {contrast:.2} (adjusted={adjusted:?})",
                    surface.default_bg
                );
            }

            let inverse_white = TerminalCellStyle {
                fg: Some(TerminalRgb {
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                }),
                bg: None,
                inverse: true,
                ..TerminalCellStyle::default()
            };
            let (inv_bg, inv_fg) = resolve_cell_colors(inverse_white, surface);
            let inv_bg_rgb = inv_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(inv_bg_rgb, inv_fg) >= 4.5,
                "expected legible inverse white cell on {light_preset:?}, got bg={inv_bg_rgb:?} fg={inv_fg:?}"
            );

            let inverse_dark_bg = TerminalCellStyle {
                fg: None,
                bg: Some(TerminalRgb {
                    r: 0x10,
                    g: 0x10,
                    b: 0x10,
                }),
                inverse: true,
                ..TerminalCellStyle::default()
            };
            let (inv_dark_bg, inv_dark_fg) = resolve_cell_colors(inverse_dark_bg, surface);
            let inv_dark_bg_rgb = inv_dark_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(inv_dark_bg_rgb, inv_dark_fg) >= 4.5,
                "expected legible inverse dark-bg cell on {light_preset:?}, got bg={inv_dark_bg_rgb:?} fg={inv_dark_fg:?}"
            );

            let explicit_dark_bar = TerminalCellStyle {
                fg: None,
                bg: Some(TerminalRgb {
                    r: 0x18,
                    g: 0x18,
                    b: 0x1B,
                }),
                ..TerminalCellStyle::default()
            };
            let (bar_bg, bar_fg) = resolve_cell_colors(explicit_dark_bar, surface);
            let bar_bg_rgb = bar_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(bar_bg_rgb, bar_fg) >= 4.5,
                "expected legible default fg on explicit dark bar for {light_preset:?}"
            );
        }

        let mid_light_bg = TerminalRgb {
            r: 0xA0,
            g: 0xA0,
            b: 0xA0,
        };
        let dark_navy = TerminalRgb {
            r: 0x00,
            g: 0x00,
            b: 0x30,
        };
        assert_eq!(
            resolve_readable_terminal_fg(dark_navy, mid_light_bg, resolved_light.default_fg),
            dark_navy
        );

        let dark_colors = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let dark_surface =
            resolve_terminal_surface_palette(TerminalPalette::default(), dark_colors);
        let bright_yellow = TerminalRgb {
            r: 0xFF,
            g: 0xFF,
            b: 0x55,
        };
        assert_eq!(
            resolve_readable_terminal_fg(
                bright_yellow,
                dark_surface.default_bg,
                dark_surface.default_fg
            ),
            bright_yellow
        );
        assert_ne!(DEFAULT_TERMINAL_CURSOR.to_u32(), mono_light.terminal_cursor);
    }

    struct MockGlyph {
        font_id: FontId,
        id: u32,
        position: Point<Pixels>,
        index: usize,
        is_emoji: bool,
    }

    struct MockShapedLine {
        text: SharedString,
        font_size: Pixels,
        ascent: Pixels,
        descent: Pixels,
        glyphs: Vec<MockGlyph>,
    }

    impl ShapedSegmentLine for MockShapedLine {
        type Glyph = u32;

        fn text(&self) -> &str {
            &self.text
        }

        fn font_size(&self) -> Pixels {
            self.font_size
        }

        fn ascent(&self) -> Pixels {
            self.ascent
        }

        fn descent(&self) -> Pixels {
            self.descent
        }

        fn for_each_glyph(&self, mut f: impl FnMut(FontId, u32, Point<Pixels>, usize, bool)) {
            for glyph in &self.glyphs {
                f(
                    glyph.font_id,
                    glyph.id,
                    glyph.position,
                    glyph.index,
                    glyph.is_emoji,
                );
            }
        }
    }

    struct RecordedShapeRun {
        family: SharedString,
        force_width: Option<Pixels>,
        features: Vec<(String, u32)>,
    }

    struct TestPaintSurface {
        scale_factor: f32,
        ascent: Pixels,
        descent: Pixels,
        emoji_ascent: Option<Pixels>,
        missing_ascii_char: Option<char>,
        reverse_fallback_glyph_order: bool,
        forbid_space_glyph: bool,
        custom_shape_glyphs: Option<fn(&str, FontId) -> Vec<MockGlyph>>,
        shape_runs: std::cell::RefCell<Vec<RecordedShapeRun>>,
        layer_depth: usize,
        layer_count: usize,
        bg_quad_layers: Vec<usize>,
        cursor_quads: Vec<PaintQuad>,
        glyph_layers: Vec<usize>,
        painted_glyphs: Vec<(u32, Point<Pixels>, Hsla)>,
        cursor_glyphs: Vec<(u32, Point<Pixels>, Hsla)>,
        emoji_layers: Vec<usize>,
        painted_emojis: Vec<u32>,
        underline_layers: Vec<usize>,
        painted_underlines: Vec<(Point<Pixels>, Pixels, UnderlineStyle)>,
    }

    impl TestPaintSurface {
        fn new() -> Self {
            Self {
                scale_factor: 2.0,
                ascent: px(10.0),
                descent: px(3.0),
                emoji_ascent: None,
                missing_ascii_char: None,
                reverse_fallback_glyph_order: false,
                forbid_space_glyph: false,
                custom_shape_glyphs: None,
                shape_runs: std::cell::RefCell::new(Vec::new()),
                layer_depth: 0,
                layer_count: 0,
                bg_quad_layers: Vec::new(),
                cursor_quads: Vec::new(),
                glyph_layers: Vec::new(),
                painted_glyphs: Vec::new(),
                cursor_glyphs: Vec::new(),
                emoji_layers: Vec::new(),
                painted_emojis: Vec::new(),
                underline_layers: Vec::new(),
                painted_underlines: Vec::new(),
            }
        }

        fn reset_frame_counters(&mut self) {
            self.shape_runs.borrow_mut().clear();
            self.layer_count = 0;
            self.bg_quad_layers.clear();
            self.cursor_quads.clear();
            self.glyph_layers.clear();
            self.painted_glyphs.clear();
            self.cursor_glyphs.clear();
            self.emoji_layers.clear();
            self.painted_emojis.clear();
            self.underline_layers.clear();
            self.painted_underlines.clear();
        }
    }

    impl TerminalPaintSurface for TestPaintSurface {
        type Line = MockShapedLine;

        fn scale_factor(&self) -> f32 {
            self.scale_factor
        }

        fn resolve_font(&self, font: &Font) -> FontId {
            let bold = font.weight == FontWeight::BOLD;
            let italic = font.style == FontStyle::Italic;
            FontId(1 + AsciiGlyphTable::<u32>::style_index(bold, italic))
        }

        fn shape_line(
            &self,
            text: SharedString,
            font_size: Pixels,
            runs: &[TextRun],
            force_width: Option<Pixels>,
        ) -> MockShapedLine {
            let first_run = runs.first();
            let font_id = first_run.map_or(FontId(1), |run| self.resolve_font(&run.font));
            self.shape_runs.borrow_mut().push(RecordedShapeRun {
                family: first_run.map_or_else(|| SharedString::from(""), |r| r.font.family.clone()),
                force_width,
                features: first_run
                    .map(|r| r.font.features.tag_value_list().to_vec())
                    .unwrap_or_default(),
            });
            let advance = force_width.unwrap_or(px(8.0));
            let mut glyphs = if let Some(custom) = self.custom_shape_glyphs {
                custom(&text, font_id)
            } else if text.as_ref() == " \u{0301}" {
                vec![MockGlyph {
                    font_id,
                    id: 0x0301,
                    position: Point::new(px(0.0), px(0.0)),
                    index: 0,
                    is_emoji: false,
                }]
            } else {
                let mut out = Vec::new();
                for (col_idx, (byte_idx, ch)) in text.char_indices().enumerate() {
                    if self.missing_ascii_char == Some(ch) && text.len() == ASCII_PROBE_LEN {
                        continue;
                    }
                    out.push(MockGlyph {
                        font_id,
                        id: ch as u32,
                        position: Point::new(advance * (col_idx as f32), px(0.0)),
                        index: byte_idx,
                        is_emoji: ch == '🚀',
                    });
                }
                out
            };
            if self.reverse_fallback_glyph_order && text.len() != ASCII_PROBE_LEN {
                glyphs.reverse();
            }
            let ascent = if text.as_ref() == "🚀" {
                self.emoji_ascent.unwrap_or(self.ascent)
            } else {
                self.ascent
            };
            MockShapedLine {
                text,
                font_size,
                ascent,
                descent: self.descent,
                glyphs,
            }
        }

        fn paint_layer<R>(&mut self, _bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
            self.layer_count += 1;
            self.layer_depth += 1;
            let result = f(self);
            self.layer_depth -= 1;
            result
        }

        fn paint_quad(&mut self, quad: PaintQuad) {
            if self.layer_depth == 0 {
                self.cursor_quads.push(quad);
            } else {
                self.bg_quad_layers.push(self.layer_count);
            }
        }

        fn paint_glyph(
            &mut self,
            origin: Point<Pixels>,
            _font_id: FontId,
            glyph_id: u32,
            _font_size: Pixels,
            color: Hsla,
        ) -> gpui::Result<()> {
            if self.forbid_space_glyph {
                assert_ne!(glyph_id, ' ' as u32, "space must never invoke paint_glyph");
            }
            if self.layer_depth == 0 {
                self.cursor_glyphs.push((glyph_id, origin, color));
            } else {
                self.glyph_layers.push(self.layer_count);
                self.painted_glyphs.push((glyph_id, origin, color));
            }
            Ok(())
        }

        fn paint_emoji(
            &mut self,
            _origin: Point<Pixels>,
            _font_id: FontId,
            glyph_id: u32,
            _font_size: Pixels,
        ) -> gpui::Result<()> {
            self.emoji_layers.push(self.layer_count);
            self.painted_emojis.push(glyph_id);
            Ok(())
        }

        fn paint_underline(
            &mut self,
            origin: Point<Pixels>,
            width: Pixels,
            style: &UnderlineStyle,
        ) {
            self.underline_layers.push(self.layer_count);
            self.painted_underlines.push((origin, width, *style));
        }
    }

    #[test]
    fn ascii_glyph_table_indexes_4x94_safely_rejects_out_of_range_fallback_and_multi_glyph_slots() {
        assert_eq!(AsciiGlyphTable::<u32>::glyph_slot(' '), None);
        assert_eq!(AsciiGlyphTable::<u32>::glyph_slot('\0'), None);
        assert_eq!(AsciiGlyphTable::<u32>::glyph_slot('!'), Some(0));
        assert_eq!(
            AsciiGlyphTable::<u32>::glyph_slot('~'),
            Some(ASCII_DIRECT_GLYPH_COUNT - 1)
        );
        assert_eq!(AsciiGlyphTable::<u32>::glyph_slot('\x7f'), None);
        assert_eq!(AsciiGlyphTable::<u32>::glyph_slot('é'), None);

        let expected_font = FontId(7);
        let fallback_font = FontId(99);
        let probe_line = MockShapedLine {
            text: SharedString::from(build_ascii_probe_string()),
            font_size: px(13.0),
            ascent: px(10.0),
            descent: px(3.0),
            glyphs: vec![
                MockGlyph {
                    font_id: expected_font,
                    id: 101,
                    position: Point::default(),
                    index: 0,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id: expected_font,
                    id: 999,
                    position: Point::default(),
                    index: 1,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id: expected_font,
                    id: 102,
                    position: Point::default(),
                    index: 2,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id: expected_font,
                    id: 103,
                    position: Point::default(),
                    index: 2,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id: expected_font,
                    id: 104,
                    position: Point::default(),
                    index: 4,
                    is_emoji: true,
                },
                MockGlyph {
                    font_id: expected_font,
                    id: 105,
                    position: Point::default(),
                    index: 999,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id: fallback_font,
                    id: 200,
                    position: Point::default(),
                    index: 6,
                    is_emoji: false,
                },
            ],
        };
        let extracted = extract_ascii_glyphs_from_line(&probe_line, expected_font);
        assert_eq!(extracted[0], Some(101));
        assert_eq!(
            extracted[1], None,
            "decomposed multi-glyph slot must reject"
        );
        assert_eq!(extracted[2], None, "emoji glyph slot must reject");
        assert_eq!(extracted[3], None, "fallback font slot must reject");

        let make_variant = |font_idx: usize, glyph_base: u32| AsciiFontStyleTable {
            font_id: FontId(font_idx),
            ascent: px(10.0 + font_idx as f32),
            descent: px(3.0),
            glyphs: std::array::from_fn(|slot| Some(glyph_base + slot as u32)),
        };
        let family_hash = TerminalRenderConfig::default().font_family_hash();
        let table = AsciiGlyphTable::from_variants(
            family_hash,
            13.0f32.to_bits(),
            2.0f32.to_bits(),
            [
                make_variant(1, 1000),
                make_variant(2, 2000),
                make_variant(3, 3000),
                make_variant(4, 4000),
            ],
        );
        assert!(table.matches_metrics(family_hash, 13.0f32.to_bits(), 2.0f32.to_bits()));
        assert!(!table.matches_metrics(family_hash ^ 1, 13.0f32.to_bits(), 2.0f32.to_bits()));
        assert!(!table.matches_metrics(family_hash, 14.0f32.to_bits(), 2.0f32.to_bits()));
        assert!(!table.matches_metrics(family_hash, 13.0f32.to_bits(), 1.0f32.to_bits()));

        assert_eq!(
            table.lookup(false, false, '!'),
            Some((FontId(1), 1000, px(11.0), px(3.0)))
        );
        assert_eq!(
            table.lookup(false, true, '!'),
            Some((FontId(2), 2000, px(12.0), px(3.0)))
        );
        assert_eq!(
            table.lookup(true, false, '!'),
            Some((FontId(3), 3000, px(13.0), px(3.0)))
        );
        assert_eq!(
            table.lookup(true, true, '~'),
            Some((FontId(4), 4093, px(14.0), px(3.0)))
        );
        assert_eq!(table.lookup(false, false, ' '), None);
        assert_eq!(table.lookup(false, false, '→'), None);
    }

    #[test]
    fn blank_span_trimming_elides_leading_trailing_internal_gaps_and_reuses_scratch() {
        use owo_mux_core::{CellGlyph, TerminalCursor, TerminalRowMeta};

        let mut cells = vec![TerminalCell::blank(); 24];
        let style = TerminalCellStyle::default();
        for (idx, ch) in "hi".chars().enumerate() {
            cells[3 + idx] = TerminalCell::from_char(ch, style, 1);
        }
        cells[6] = TerminalCell::from_char('→', style, 1);
        for (idx, ch) in "ok".chars().enumerate() {
            cells[10 + idx] = TerminalCell::from_char(ch, style, 1);
        }
        cells[13] = TerminalCell::from_char('世', style, 2);
        cells[14] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style,
            display_width: 0,
            semantic_content: owo_mux_core::CellSemanticContent::Output,
        };
        cells[16] = TerminalCell {
            glyph: CellGlyph::from_char('X'),
            style: TerminalCellStyle {
                invisible: true,
                underline: true,
                ..style
            },
            display_width: 1,
            semantic_content: owo_mux_core::CellSemanticContent::Output,
        };
        let snapshot = TerminalSnapshot {
            cols: 24,
            rows: 1,
            cells: cells.clone(),
            row_meta: vec![TerminalRowMeta::default()],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };

        let mut scratch = ShapingScratch::default();
        plan_row_shaping_segments(
            &cells,
            0,
            &snapshot,
            TerminalPalette::default(),
            1.0,
            None,
            &mut scratch,
        );

        let rendered: Vec<(usize, &str, bool)> = scratch
            .planned_segments
            .iter()
            .map(|seg| {
                (
                    seg.start_col,
                    &scratch.text[seg.text_start..seg.text_end],
                    seg.force_monospace,
                )
            })
            .collect();
        assert_eq!(
            rendered,
            vec![(3, "hi →", true), (10, "ok", true), (13, "世", false)]
        );

        let text_cap_before = scratch.text.capacity();
        let runs_cap_before = scratch.planned_runs.capacity();
        let blank_row = vec![TerminalCell::blank(); 24];
        plan_row_shaping_segments(
            &blank_row,
            0,
            &snapshot,
            TerminalPalette::default(),
            1.0,
            None,
            &mut scratch,
        );
        assert!(scratch.planned_segments.is_empty());
        assert!(scratch.text.capacity() >= text_cap_before);
        assert!(scratch.planned_runs.capacity() >= runs_cap_before);
    }

    #[test]
    fn bg_and_underline_coalescing_merges_contiguous_runs_across_wide_cells_and_selection() {
        use owo_mux_core::CellGlyph;

        let red = TerminalRgb {
            r: 0xCC,
            g: 0x22,
            b: 0x22,
        };
        let blue = TerminalRgb {
            r: 0x22,
            g: 0x44,
            b: 0xEE,
        };
        let sel_colors = TerminalSelectionColors {
            background: TerminalRgb {
                r: 0x33,
                g: 0x55,
                b: 0x88,
            },
            foreground: TerminalRgb {
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            },
        };
        let palette = TerminalPalette::default();
        let mut cells = vec![TerminalCell::blank(); 10];
        let red_bg_ul = TerminalCellStyle {
            fg: Some(red),
            bg: Some(blue),
            underline: true,
            ..TerminalCellStyle::default()
        };
        cells[1] = TerminalCell::from_char('a', red_bg_ul, 1);
        cells[2] = TerminalCell::from_char('世', red_bg_ul, 2);
        cells[3] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: red_bg_ul,
            display_width: 0,
            semantic_content: owo_mux_core::CellSemanticContent::Output,
        };
        cells[4] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: red_bg_ul,
            display_width: 1,
            semantic_content: owo_mux_core::CellSemanticContent::Output,
        };
        cells[5] = TerminalCell::from_char(
            'b',
            TerminalCellStyle {
                fg: Some(blue),
                underline: true,
                ..TerminalCellStyle::default()
            },
            1,
        );

        let mut bg_spans = Vec::new();
        for_each_row_bg_span(&cells, palette, Some(((3, 5), sel_colors)), |span| {
            bg_spans.push(span);
        });
        assert_eq!(
            bg_spans,
            vec![
                CoalescedBgSpan {
                    start_col: 1,
                    end_col: 3,
                    color: blue,
                },
                CoalescedBgSpan {
                    start_col: 3,
                    end_col: 6,
                    color: sel_colors.background,
                },
            ]
        );

        let mut ul_spans = Vec::new();
        collect_row_underline_spans(
            &cells,
            0,
            palette,
            1.0,
            Some(((4, 5), sel_colors)),
            &mut ul_spans,
        );
        assert_eq!(
            ul_spans,
            vec![
                CoalescedUnderlineSpan {
                    start_col: 1,
                    end_col: 4,
                    color: red,
                },
                CoalescedUnderlineSpan {
                    start_col: 4,
                    end_col: 6,
                    color: sel_colors.foreground,
                },
            ]
        );
    }

    #[test]
    fn two_pass_single_layer_batching_skips_spaces_avoids_ascii_shaping_and_falls_back_cleanly() {
        use owo_mux_core::{CellGlyph, TerminalCursor, TerminalRowMeta, ThemeColors, ThemePreset};

        let cols = 40u16;
        let rows = 65u16;
        let mut cells = vec![TerminalCell::blank(); usize::from(cols) * usize::from(rows)];
        let mut row_meta = Vec::with_capacity(usize::from(rows));
        let accent_bg = TerminalRgb {
            r: 0x22,
            g: 0x33,
            b: 0x44,
        };
        let ul_style = TerminalCellStyle {
            bg: Some(accent_bg),
            underline: true,
            ..TerminalCellStyle::default()
        };
        for r in 0..usize::from(rows) {
            let base = r * usize::from(cols);
            let mut has_bg = false;
            if r == 0 {
                for (i, ch) in "  hello world   ".chars().enumerate() {
                    cells[base + i] = TerminalCell::from_char(ch, ul_style, 1);
                }
                has_bg = true;
            } else if r == 1 {
                cells[base] = TerminalCell::from_char('❯', TerminalCellStyle::default(), 1);
                cells[base + 2] = TerminalCell::from_char('a', TerminalCellStyle::default(), 1);
                cells[base + 4] = TerminalCell::from_char('🚀', TerminalCellStyle::default(), 2);
                cells[base + 5] = TerminalCell {
                    glyph: CellGlyph::EMPTY,
                    style: TerminalCellStyle::default(),
                    display_width: 0,
                    semantic_content: owo_mux_core::CellSemanticContent::Output,
                };
            } else if r == 2 {
                cells[base] = TerminalCell::from_char('~', TerminalCellStyle::default(), 1);
                cells[base + 1] = TerminalCell::from_char('!', TerminalCellStyle::default(), 1);
            } else {
                for (i, ch) in "abc 123".chars().enumerate() {
                    cells[base + i] = TerminalCell::from_char(ch, TerminalCellStyle::default(), 1);
                }
            }
            row_meta.push(TerminalRowMeta {
                row_id: [1, (r + 1) as u64],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: has_bg,
                has_graphemes: false,
            });
        }
        let mut snapshot = TerminalSnapshot {
            cols,
            rows,
            cells,
            row_meta,
            graphemes: Vec::new(),
            cursor: TerminalCursor::new(2, 0, true),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };

        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(600.0), px(2000.0)),
        );
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let render_config = TerminalRenderConfig::default();
        let cell_width = px(8.0);
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();
        surface.forbid_space_glyph = true;
        surface.missing_ascii_char = Some('~');
        surface.reverse_fallback_glyph_order = true;

        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &render_config,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );

        assert_eq!(
            surface.layer_count, 2,
            "must collapse all rows into 2 layers"
        );
        assert!(surface.bg_quad_layers.iter().all(|&layer| layer == 1));
        assert!(surface.glyph_layers.iter().all(|&layer| layer == 2));
        assert!(surface.emoji_layers.iter().all(|&layer| layer == 2));
        assert!(surface.underline_layers.iter().all(|&layer| layer == 2));
        assert_eq!(surface.cursor_quads.len(), 1);
        assert_eq!(surface.painted_emojis, vec!['🚀' as u32]);
        assert!(
            surface
                .painted_glyphs
                .iter()
                .any(|(id, _, _)| *id == '~' as u32),
            "missing ASCII glyph must fall back to ShapedRowCache and still paint"
        );
        assert_eq!(
            surface.shape_runs.borrow().len(),
            4 + 2 + 1,
            "expected 4 ASCII table builds + 2 segments on row 1 (narrow + emoji) + 1 segment on row 2"
        );
        assert_eq!(
            surface.painted_underlines.len(),
            1,
            "contiguous underlined row 0 must coalesce into 1 paint_underline call"
        );
        assert_eq!(surface.painted_underlines[0].1, px(8.0 * 16.0));

        surface.reset_frame_counters();
        for meta in &mut snapshot.row_meta[3..] {
            meta.row_generation += 1;
        }
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &render_config,
            cell_width,
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(surface.layer_count, 2);
        assert_eq!(
            surface.shape_runs.borrow().len(),
            0,
            "dirty pure-ASCII rows and cached fallback rows must perform 0 shape_line calls"
        );

        surface.reset_frame_counters();
        surface.scale_factor = 1.0;
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &render_config,
            cell_width,
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(
            surface.shape_runs.borrow().len(),
            4 + 2 + 1,
            "scale_factor change must rebuild ASCII table and re-shape fallback rows"
        );
    }

    #[test]
    fn rtl_decoration_cursor_and_split_bg_fg_resolution_preserve_correctness() {
        let palette = TerminalPalette::default();
        for inverse in [false, true] {
            for faint in [false, true] {
                for fg in [None, Some(TerminalRgb::from_u32(0x44AAFF))] {
                    for bg in [None, Some(TerminalRgb::from_u32(0x112233))] {
                        for min_contrast in [1.0, 4.5, 7.0] {
                            let style = TerminalCellStyle {
                                fg,
                                bg,
                                inverse,
                                faint,
                                ..TerminalCellStyle::default()
                            };
                            let (both_bg, both_fg) =
                                resolve_cell_colors_with_min_contrast(style, palette, min_contrast);
                            assert_eq!(resolve_cell_bg(style, palette), both_bg);
                            assert_eq!(resolve_cell_fg(style, palette, min_contrast), both_fg);
                        }
                    }
                }
            }
        }

        let c1 = to_hsla(TerminalRgb {
            r: 0xFF,
            g: 0x00,
            b: 0x00,
        });
        let c2 = to_hsla(TerminalRgb {
            r: 0x00,
            g: 0xFF,
            b: 0x00,
        });
        let c3 = to_hsla(TerminalRgb {
            r: 0x00,
            g: 0x00,
            b: 0xFF,
        });
        let decorations = [
            CachedDecorationRun { len: 3, color: c1 },
            CachedDecorationRun { len: 4, color: c2 },
            CachedDecorationRun { len: 2, color: c3 },
        ];
        let mut cursor = DecorationCursor::new(Hsla::white());
        assert_eq!(cursor.color_for_byte(&decorations, 0), c1);
        assert_eq!(cursor.color_for_byte(&decorations, 2), c1);
        assert_eq!(cursor.color_for_byte(&decorations, 3), c2);
        assert_eq!(cursor.color_for_byte(&decorations, 7), c3);
        assert_eq!(cursor.color_for_byte(&decorations, 1), c1);
        assert_eq!(cursor.color_for_byte(&decorations, 6), c2);
        assert_eq!(cursor.color_for_byte(&decorations, 8), c3);
    }

    #[test]
    fn invisible_wide_cells_preserve_column_alignment_space_graphemes_render_and_direct_matches_fallback()
     {
        use owo_mux_core::{
            CellGlyph, CellSemanticContent, TerminalCursor, TerminalRowMeta, ThemeColors,
            ThemePreset,
        };

        let style = TerminalCellStyle::default();
        let invisible_wide_cells = vec![
            TerminalCell::from_char('a', style, 1),
            TerminalCell::from_char(
                '世',
                TerminalCellStyle {
                    invisible: true,
                    ..style
                },
                2,
            ),
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style,
                display_width: 0,
                semantic_content: CellSemanticContent::Output,
            },
            TerminalCell::from_char('b', style, 1),
        ];
        let invisible_snapshot = TerminalSnapshot {
            cols: 4,
            rows: 1,
            cells: invisible_wide_cells.clone(),
            row_meta: vec![TerminalRowMeta::default()],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let mut scratch = ShapingScratch::default();
        plan_row_shaping_segments(
            &invisible_wide_cells,
            0,
            &invisible_snapshot,
            TerminalPalette::default(),
            1.0,
            None,
            &mut scratch,
        );
        let planned: Vec<(usize, &str)> = scratch
            .planned_segments
            .iter()
            .map(|seg| (seg.start_col, &scratch.text[seg.text_start..seg.text_end]))
            .collect();
        assert_eq!(
            planned,
            vec![(0, "a"), (3, "b")],
            "invisible wide cell must flush open segment so col 3 stays aligned"
        );

        let accent = TerminalRgb {
            r: 0x44,
            g: 0xCC,
            b: 0x88,
        };
        let styled_ul = TerminalCellStyle {
            fg: Some(accent),
            bold: true,
            underline: true,
            ..style
        };
        let mut parity_cells = vec![TerminalCell::blank(); 16];
        for (idx, ch) in "hi ~ok".chars().enumerate() {
            parity_cells[2 + idx] = TerminalCell::from_char(ch, styled_ul, 1);
        }
        let parity_snapshot = TerminalSnapshot {
            cols: 16,
            rows: 1,
            cells: parity_cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [1, 1],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: false,
            }],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(400.0), px(200.0)),
        );
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let render_config = TerminalRenderConfig::default();
        let cell_width = px(8.0);
        let mut direct_cache = ShapedRowCache::<MockShapedLine>::default();
        let mut direct_surface = TestPaintSurface::new();
        direct_surface.emoji_ascent = Some(px(14.0));
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &parity_snapshot,
            theme,
            &render_config,
            cell_width,
            false,
            None,
            None,
            &mut direct_cache,
            &mut direct_surface,
        );

        let mut fallback_cache = ShapedRowCache::<MockShapedLine>::default();
        let mut fallback_surface = TestPaintSurface::new();
        fallback_surface.missing_ascii_char = Some('~');
        fallback_surface.emoji_ascent = Some(px(14.0));
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &parity_snapshot,
            theme,
            &render_config,
            cell_width,
            false,
            None,
            None,
            &mut fallback_cache,
            &mut fallback_surface,
        );
        assert_eq!(
            direct_surface.painted_glyphs, fallback_surface.painted_glyphs,
            "ASCII direct and ShapedRowCache fallback must produce identical glyphs, positions, and colors"
        );
        assert_eq!(
            direct_surface.painted_underlines, fallback_surface.painted_underlines,
            "ASCII direct and ShapedRowCache fallback must produce identical underline geometry"
        );

        let mut grapheme_cells = vec![TerminalCell::blank(); 8];
        let grapheme_glyph = CellGlyph::from_grapheme_index(0).unwrap_or(CellGlyph::EMPTY);
        grapheme_cells[0] = TerminalCell::from_char(
            '🚀',
            TerminalCellStyle {
                underline: true,
                ..style
            },
            2,
        );
        grapheme_cells[1] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style,
            display_width: 0,
            semantic_content: CellSemanticContent::Output,
        };
        grapheme_cells[3] = TerminalCell {
            glyph: grapheme_glyph,
            style,
            display_width: 1,
            semantic_content: CellSemanticContent::Output,
        };
        let grapheme_snapshot = TerminalSnapshot {
            cols: 8,
            rows: 1,
            cells: grapheme_cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [1, 2],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: true,
            }],
            graphemes: vec![" \u{0301}".to_string()],
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let mut grapheme_cache = ShapedRowCache::<MockShapedLine>::default();
        let mut grapheme_surface = TestPaintSurface::new();
        grapheme_surface.emoji_ascent = Some(px(14.0));
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &grapheme_snapshot,
            theme,
            &render_config,
            cell_width,
            false,
            None,
            None,
            &mut grapheme_cache,
            &mut grapheme_surface,
        );
        assert!(
            grapheme_surface
                .painted_glyphs
                .iter()
                .any(|(id, _, _)| *id == 0x0301),
            "space-prefixed combining grapheme cluster must not be skipped"
        );
        assert_eq!(
            grapheme_surface.painted_underlines[0].0.y, direct_surface.painted_underlines[0].0.y,
            "emoji-leading fallback row underline must align vertically with regular Menlo rows"
        );
    }

    #[test]
    fn paint_terminal_cursor_renders_all_four_shapes_wide_tail_blink_opacity_and_opaque_text() {
        use owo_mux_core::{CellGlyph, TerminalCursor, TerminalRowMeta, ThemeColors, ThemePreset};

        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(300.0), px(120.0)),
        );
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let cell_width = px(8.0);
        let mut cells = vec![TerminalCell::blank(); 8];
        cells[1] = TerminalCell::from_char('A', TerminalCellStyle::default(), 1);
        cells[2] = TerminalCell::from_char('漢', TerminalCellStyle::default(), 2);
        cells[3] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: TerminalCellStyle::default(),
            display_width: 0,
            semantic_content: owo_mux_core::CellSemanticContent::Output,
        };
        let mut snapshot = TerminalSnapshot {
            cols: 8,
            rows: 1,
            cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [1, 1],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: false,
            }],
            graphemes: Vec::new(),
            cursor: TerminalCursor::new(1, 0, true),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();

        let opaque_block_cfg = TerminalRenderConfig {
            cursor_opacity: 1.0,
            cursor_color: Some(TerminalRgb::from_u32(0xFFAA00)),
            cursor_text_color: Some(TerminalRgb::from_u32(0x112233)),
            ..TerminalRenderConfig::default()
        };
        snapshot.cursor.style = TerminalCursorStyle::Block;
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &opaque_block_cfg,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(surface.cursor_quads.len(), 1);
        assert_eq!(surface.cursor_quads[0].bounds.size.width, px(8.0));
        assert_eq!(
            surface.cursor_quads[0].bounds.size.height,
            px(TERMINAL_LINE_HEIGHT_PX)
        );
        let expected_block_bg: gpui::Background = to_hsla(TerminalRgb::from_u32(0xFFAA00)).into();
        assert_eq!(surface.cursor_quads[0].background, expected_block_bg);
        assert_eq!(surface.cursor_glyphs.len(), 1);
        assert_eq!(surface.cursor_glyphs[0].0, 'A' as u32);
        assert_eq!(
            surface.cursor_glyphs[0].2,
            to_hsla(TerminalRgb::from_u32(0x112233))
        );

        surface.reset_frame_counters();
        snapshot.cursor.style = TerminalCursorStyle::Bar;
        let bar_cfg = TerminalRenderConfig {
            cursor_opacity: 0.8,
            ..TerminalRenderConfig::default()
        };
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &bar_cfg,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(surface.cursor_quads.len(), 1);
        assert_eq!(surface.cursor_quads[0].bounds.size.width, px(2.0));
        assert_eq!(
            surface.cursor_quads[0].bounds.size.height,
            px(TERMINAL_LINE_HEIGHT_PX)
        );
        assert!(surface.cursor_glyphs.is_empty());

        surface.reset_frame_counters();
        snapshot.cursor.col = 3;
        snapshot.cursor.at_wide_tail = true;
        snapshot.cursor.style = TerminalCursorStyle::Underline;
        let underline_cfg = TerminalRenderConfig::default();
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &underline_cfg,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(surface.cursor_quads.len(), 1);
        assert_eq!(
            surface.cursor_quads[0].bounds.origin.x,
            px(TERMINAL_PADDING_PX + 16.0)
        );
        assert_eq!(
            surface.cursor_quads[0].bounds.size.width,
            px(16.0),
            "at_wide_tail must span 2 full cells starting at the lead cell"
        );
        assert_eq!(surface.cursor_quads[0].bounds.size.height, px(2.0));
        assert_eq!(
            surface.cursor_quads[0].bounds.origin.y,
            px(TERMINAL_PADDING_PX + TERMINAL_LINE_HEIGHT_PX - 2.0)
        );

        surface.reset_frame_counters();
        snapshot.cursor.style = TerminalCursorStyle::BlockHollow;
        let hollow_cfg = TerminalRenderConfig::default();
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &hollow_cfg,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(surface.cursor_quads.len(), 1);
        assert_eq!(surface.cursor_quads[0].border_widths.top, px(1.0));
        assert_eq!(surface.cursor_quads[0].bounds.size.width, px(16.0));
        let expected_transparent: gpui::Background = gpui::transparent_black().into();
        assert_eq!(surface.cursor_quads[0].background, expected_transparent);

        surface.reset_frame_counters();
        let blink_off_cfg = TerminalRenderConfig {
            cursor_blink_visible: false,
            ..hollow_cfg
        };
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &blink_off_cfg,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert!(
            surface.cursor_quads.is_empty(),
            "cursor_blink_visible = false must suppress focused cursor quad"
        );
    }

    #[test]
    fn generalized_minimum_contrast_enforces_ratio_on_both_dark_and_light_backgrounds() {
        let dark_bg = TerminalRgb::from_u32(0x101113);
        let light_bg = TerminalRgb::from_u32(0xFDF6E3);
        let default_dark_fg = TerminalRgb::from_u32(0xECEAE4);
        let default_light_fg = TerminalRgb::from_u32(0x657B83);

        let dark_samples = [
            TerminalRgb::from_u32(0x000000),
            TerminalRgb::from_u32(0x1A1B26),
            TerminalRgb::from_u32(0x000080),
            TerminalRgb::from_u32(0x005500),
            TerminalRgb::from_u32(0x552200),
            TerminalRgb::from_u32(0x444444),
        ];
        for fg in dark_samples {
            assert_eq!(
                resolve_readable_terminal_fg_with_min_contrast(fg, dark_bg, default_dark_fg, 1.0),
                fg,
                "minimum_contrast <= 1.0 must leave dark surface fg untouched"
            );
            let lightened =
                resolve_readable_terminal_fg_with_min_contrast(fg, dark_bg, default_dark_fg, 4.5);
            let ratio = wcag_contrast_ratio(lightened, dark_bg);
            assert!(
                ratio >= 4.5,
                "expected >= 4.5 contrast on dark bg for {fg:?}, got {ratio:.2} ({lightened:?})"
            );
            let high =
                resolve_readable_terminal_fg_with_min_contrast(fg, dark_bg, default_dark_fg, 7.0);
            assert!(
                wcag_contrast_ratio(high, dark_bg) >= 7.0,
                "expected >= 7.0 contrast on dark bg for {fg:?}"
            );
        }

        let light_samples = [
            TerminalRgb::from_u32(0xFFFFFF),
            TerminalRgb::from_u32(0xFFFF55),
            TerminalRgb::from_u32(0x55FFFF),
            TerminalRgb::from_u32(0xFFAA88),
        ];
        for fg in light_samples {
            let default_light =
                resolve_readable_terminal_fg_with_min_contrast(fg, light_bg, default_light_fg, 1.0);
            assert!(
                wcag_contrast_ratio(default_light, light_bg) >= 4.5,
                "minimum_contrast <= 1.0 must preserve light-surface 4.5:1 default readability"
            );
            let strict_light =
                resolve_readable_terminal_fg_with_min_contrast(fg, light_bg, default_light_fg, 7.0);
            assert!(
                wcag_contrast_ratio(strict_light, light_bg) >= 7.0,
                "explicit minimum_contrast = 7.0 must tighten light-surface contrast"
            );
        }

        assert_eq!(
            resolve_readable_terminal_fg_with_min_contrast(
                TerminalRgb::from_u32(0x101010),
                dark_bg,
                default_dark_fg,
                21.0
            ),
            PURE_WHITE_RGB
        );
        assert_eq!(
            resolve_readable_terminal_fg_with_min_contrast(
                TerminalRgb::from_u32(0xEEEEEE),
                light_bg,
                default_light_fg,
                21.0
            ),
            PURE_BLACK_RGB
        );
    }

    #[test]
    fn smooth_scroll_offset_moves_hit_testing_with_the_painted_rows() {
        let snapshot = sample_snapshot();
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(200.0), px(120.0)),
        );
        state.update_geometry_with_padding(bounds, 8.0, 16.0, 24.0, 6.0);
        let pos = Point::new(px(100.0 + 24.0 + 17.0), px(50.0 + 6.0 + 18.0));
        assert_eq!(
            state.hit_test(pos, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 1 })
        );
        state.set_scroll_offset_px(5.0);
        assert_eq!(
            state.hit_test(pos, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 0 })
        );
        state.set_scroll_offset_px(-15.0);
        assert_eq!(
            state.hit_test(pos, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 2 })
        );
        let rows = snapshot.rows;
        let above_row_0 = Point::new(pos.x, px(50.0 + 6.0 - 15.0 - 1.0));
        assert_eq!(
            state.hit_test(above_row_0, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 0 })
        );
        assert!(
            !state.is_on_grid_row(above_row_0, rows),
            "edge row must not resolve links on row 0"
        );
        assert!(state.is_on_grid_row(pos, rows));
        state.set_scroll_offset_px(0.0);
        assert_eq!(
            state.hit_test(pos, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 1 })
        );
    }

    #[test]
    fn smooth_scroll_layout_clips_to_the_grid_and_puts_the_edge_row_past_the_moved_grid() {
        let bounds = Bounds::new(
            Point::new(px(10.0), px(100.0)),
            Size::new(px(300.0), px(200.0)),
        );
        let down = smooth_scroll_layout(bounds, 4, 20.0, 8.0, 5.0);
        assert_eq!(
            down.grid_clip,
            Bounds::new(
                Point::new(px(10.0), px(108.0)),
                Size::new(px(300.0), px(80.0))
            )
        );
        assert_eq!(down.grid.origin, Point::new(px(10.0), px(105.0)));
        assert_eq!(down.grid.size, bounds.size);
        assert_eq!(
            down.edge_row,
            Bounds::new(
                Point::new(px(10.0), px(93.0)),
                Size::new(px(300.0), px(20.0))
            ),
            "row above ends where moved row 0 (113) starts"
        );
        let up = smooth_scroll_layout(bounds, 4, 20.0, 8.0, -5.0);
        assert_eq!(up.grid.origin, Point::new(px(10.0), px(95.0)));
        assert_eq!(
            up.edge_row.origin,
            Point::new(px(10.0), px(183.0)),
            "row below starts where moved row 3 (163..183) ends"
        );
        let short = smooth_scroll_layout(bounds, 50, 20.0, 8.0, 5.0);
        assert_eq!(
            short.grid_clip.size.height,
            px(192.0),
            "clip never runs past the canvas"
        );
    }

    #[test]
    fn independent_xy_padding_drives_layout_hit_testing_and_mouse_surface() {
        let size =
            compute_terminal_size_from_pixels_with_padding(848.0, 512.0, 8.0, 16.0, 24.0, 16.0);
        assert_eq!(size.cols(), 100);
        assert_eq!(size.rows(), 30);

        let snapshot = sample_snapshot();
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(200.0), px(120.0)),
        );
        state.update_geometry_with_padding(bounds, 8.0, 16.0, 24.0, 6.0);

        let hit_pos = Point::new(px(100.0 + 24.0 + 17.0), px(50.0 + 6.0 + 18.0));
        assert_eq!(
            state.hit_test(hit_pos, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 1 })
        );
        let surface_hit = state.mouse_surface_and_position(hit_pos, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, _, _, cell)) = surface_hit {
            assert_eq!(surface.padding_x_px, 24);
            assert_eq!(surface.padding_y_px, 6);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 1 });
        }
    }

    #[test]
    fn ligatures_and_font_features_bypass_ascii_table_preserve_natural_advance_and_cache_by_row_id()
    {
        use owo_mux_core::{TerminalCursor, TerminalRowMeta, ThemeColors, ThemePreset};

        let mut cells = vec![TerminalCell::blank(); 8];
        for (idx, ch) in "a != b".chars().enumerate() {
            cells[idx] = TerminalCell::from_char(ch, TerminalCellStyle::default(), 1);
        }
        let snapshot = TerminalSnapshot {
            cols: 8,
            rows: 1,
            cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [7, 1],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: false,
            }],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let bounds = Bounds::new(Point::new(px(0.0), px(0.0)), Size::new(px(200.0), px(80.0)));
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let cfg = TerminalRenderConfig {
            font_family: SharedString::from("JetBrains Mono"),
            font_ligatures: true,
            font_features: vec![("ss01".to_string(), 1)],
            ..TerminalRenderConfig::default()
        };
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();

        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &cfg,
            px(8.0),
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert_eq!(
            surface.shape_runs.borrow().len(),
            1,
            "ligature mode must bypass AsciiGlyphTable probe and shape the ASCII row once"
        );
        {
            let recorded = surface.shape_runs.borrow();
            assert_eq!(recorded[0].family.as_ref(), "JetBrains Mono");
            assert_eq!(
                recorded[0].force_width, None,
                "ligature mode must pass force_width = None so CoreText ligatures are not collapsed"
            );
            assert!(recorded[0].features.contains(&("calt".to_string(), 1)));
            assert!(recorded[0].features.contains(&("liga".to_string(), 1)));
            assert!(recorded[0].features.contains(&("ss01".to_string(), 1)));
        }

        surface.reset_frame_counters();
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &cfg,
            px(8.0),
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        assert!(
            surface.shape_runs.borrow().is_empty(),
            "second steady-state frame with ligatures must hit RowId ShapedRowCache with 0 shape_line calls"
        );
    }

    #[test]
    fn ligature_shaping_snaps_clusters_to_cell_grid_without_horizontal_drift() {
        use owo_mux_core::{TerminalCursor, TerminalRowMeta, ThemeColors, ThemePreset};

        let mut cells = vec![TerminalCell::blank(); 8];
        for (idx, ch) in "a != b".chars().enumerate() {
            cells[idx] = TerminalCell::from_char(ch, TerminalCellStyle::default(), 1);
        }
        let snapshot = TerminalSnapshot {
            cols: 8,
            rows: 1,
            cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [9, 1],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: false,
            }],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let bounds = Bounds::new(Point::new(px(0.0), px(0.0)), Size::new(px(200.0), px(80.0)));
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let cfg = TerminalRenderConfig {
            font_ligatures: true,
            ..TerminalRenderConfig::default()
        };
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();
        surface.custom_shape_glyphs = Some(|_text, font_id| {
            vec![
                MockGlyph {
                    font_id,
                    id: 'a' as u32,
                    position: Point::new(px(0.0), px(0.0)),
                    index: 0,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id,
                    id: 0x2260,
                    position: Point::new(px(16.4), px(0.0)),
                    index: 2,
                    is_emoji: false,
                },
                MockGlyph {
                    font_id,
                    id: 'b' as u32,
                    position: Point::new(px(36.0), px(0.0)),
                    index: 5,
                    is_emoji: false,
                },
            ]
        });

        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &cfg,
            px(8.0),
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );

        assert_eq!(surface.shape_runs.borrow()[0].force_width, None);
        let origin_x = TERMINAL_PADDING_PX;
        assert_eq!(surface.painted_glyphs.len(), 3);
        assert_eq!(surface.painted_glyphs[0].1.x, px(origin_x));
        assert_eq!(
            surface.painted_glyphs[1].1.x,
            px(origin_x + 16.0),
            "ligature must anchor at col 2"
        );
        assert_eq!(
            surface.painted_glyphs[2].1.x,
            px(origin_x + 40.0),
            "glyph after ligature must snap to col 5 with zero horizontal drift"
        );
    }

    #[test]
    fn custom_shaping_does_not_reuse_stale_ascii_table_underline_metrics() {
        use owo_mux_core::{
            TerminalCursor, TerminalLinkRowSpan, TerminalRowMeta, ThemeColors, ThemePreset,
        };

        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(240.0), px(120.0)),
        );
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();

        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &TerminalSnapshot::blank(8, 1),
            theme,
            &TerminalRenderConfig::default(),
            px(8.0),
            false,
            None,
            None,
            &mut cache,
            &mut surface,
        );

        surface.ascent = px(18.0);
        surface.descent = px(6.0);
        surface.reset_frame_counters();
        let ul_blank_style = TerminalCellStyle {
            underline: true,
            ..TerminalCellStyle::default()
        };
        let mut cells = vec![TerminalCell::blank(); 8];
        cells[0] = TerminalCell::from_char(' ', ul_blank_style, 1);
        cells[1] = TerminalCell::from_char(' ', ul_blank_style, 1);
        let ul_snap = TerminalSnapshot {
            cols: 8,
            rows: 1,
            cells,
            row_meta: vec![TerminalRowMeta {
                row_id: [10, 1],
                row_generation: 1,
                wrapped: false,
                has_bg_or_inverse: false,
                has_graphemes: false,
            }],
            graphemes: Vec::new(),
            cursor: TerminalCursor::hidden(),
            palette: TerminalPalette::default(),
            scrollback: Default::default(),
        };
        let lig_cfg = TerminalRenderConfig {
            font_family: SharedString::from("JetBrains Mono"),
            font_size_px: 22.0,
            line_height_px: 30.0,
            font_ligatures: true,
            ..TerminalRenderConfig::default()
        };
        let hovered = TerminalLinkSpan {
            url: "https://example.com".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 0,
                start_col: 0,
                end_col: 3,
            }],
        };
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &ul_snap,
            theme,
            &lig_cfg,
            px(12.0),
            false,
            None,
            Some(&hovered),
            &mut cache,
            &mut surface,
        );

        let stale_y = underline_y_for_row(px(TERMINAL_PADDING_PX), px(30.0), px(10.0), px(3.0));
        assert_eq!(surface.painted_underlines.len(), 2);
        assert_ne!(
            surface.painted_underlines[0].0.y, stale_y,
            "underlined blank row in custom-shaping mode must not reuse stale AsciiGlyphTable metrics"
        );
        assert_ne!(
            surface.painted_underlines[1].0.y, stale_y,
            "hovered link underline in custom-shaping mode must not reuse stale AsciiGlyphTable metrics"
        );
    }

    #[test]
    fn paint_hovered_link_underlines_renders_accent_strokes_across_wrapped_rows() {
        use owo_mux_core::{TerminalLinkRowSpan, ThemePreset};

        let snapshot = TerminalSnapshot::blank(20, 2);
        let bounds = Bounds::new(Point::new(px(0.0), px(0.0)), Size::new(px(240.0), px(80.0)));
        let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let render_config = TerminalRenderConfig::default();
        let cell_width = px(8.0);
        let hovered_link = TerminalLinkSpan {
            url: "https://www.example.com/wrapped".to_string(),
            segments: vec![
                TerminalLinkRowSpan {
                    row: 0,
                    start_col: 4,
                    end_col: 19,
                },
                TerminalLinkRowSpan {
                    row: 1,
                    start_col: 0,
                    end_col: 5,
                },
                TerminalLinkRowSpan {
                    row: 9,
                    start_col: 0,
                    end_col: 4,
                },
            ],
        };
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();
        surface.ascent = px(11.0);

        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &render_config,
            cell_width,
            true,
            None,
            Some(&hovered_link),
            &mut cache,
            &mut surface,
        );

        assert_eq!(surface.layer_count, 2);
        assert_eq!(surface.painted_underlines.len(), 2);
        let expected_color = Some(to_hsla(rgb_from_u32(theme.border_accent)));
        assert_eq!(
            surface.painted_underlines[0].0.x,
            px(TERMINAL_PADDING_PX + 32.0)
        );
        assert_eq!(surface.painted_underlines[0].1, px(16.0 * 8.0));
        assert_eq!(
            surface.painted_underlines[0].2.thickness,
            px(HOVERED_LINK_UNDERLINE_THICKNESS_PX)
        );
        assert_eq!(surface.painted_underlines[0].2.color, expected_color);
        assert_eq!(surface.painted_underlines[1].0.x, px(TERMINAL_PADDING_PX));
        assert_eq!(surface.painted_underlines[1].1, px(6.0 * 8.0));
        assert_eq!(
            surface.painted_underlines[1].2.thickness,
            px(HOVERED_LINK_UNDERLINE_THICKNESS_PX)
        );
        assert_eq!(surface.painted_underlines[1].2.color, expected_color);
    }

    #[test]
    fn mouse_surface_and_position_clamps_points_outside_canvas_to_nearest_cell() {
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(160.0), px(32.0)),
        );
        state.update_geometry_with_padding(bounds, 8.0, 16.0, 0.0, 0.0);
        let snapshot = TerminalSnapshot::blank(20, 2);
        let resolve = |x: f32, y: f32| {
            state
                .mouse_surface_and_position(Point::new(px(x), px(y)), &snapshot)
                .map(|(_, surface_x, surface_y, cell)| (surface_x, surface_y, cell))
        };
        assert_eq!(
            resolve(400.0, 200.0),
            Some((160.0, 32.0, TerminalCellPoint { col: 19, row: 1 }))
        );
        assert_eq!(
            resolve(90.0, 40.0),
            Some((0.0, 0.0, TerminalCellPoint { col: 0, row: 0 }))
        );
    }

    fn wheel_event(delta: ScrollDelta, touch_phase: TouchPhase) -> ScrollWheelEvent {
        ScrollWheelEvent {
            delta,
            touch_phase,
            ..ScrollWheelEvent::default()
        }
    }

    #[test]
    fn slow_wheel_click_scrolls_at_least_one_line_times_multiplier() {
        let multiplier = f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
        let click = |y: f32| {
            wheel_scroll_lines(
                &wheel_event(ScrollDelta::Lines(Point::new(0.0, y)), TouchPhase::Moved),
                0.0,
                false,
                false,
                multiplier,
                16.0,
            )
        };
        assert_eq!(click(0.1), (3, 0.0));
        assert_eq!(click(-0.1), (-3, 0.0));
        assert_eq!(click(0.0), (0, 0.0));
        assert_eq!(click(2.0), (6, 0.0));
    }

    #[test]
    fn trackpad_gesture_start_drops_the_carried_remainder() {
        let multiplier = f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
        let swipe = |phase: TouchPhase| {
            wheel_scroll_lines(
                &wheel_event(ScrollDelta::Pixels(Point::new(px(0.0), px(4.0))), phase),
                10.0,
                false,
                false,
                multiplier,
                16.0,
            )
        };
        assert_eq!(swipe(TouchPhase::Started), (0, 4.0));
        assert_eq!(swipe(TouchPhase::Moved), (0, 14.0));
    }

    #[test]
    fn painted_remainder_carries_across_gesture_start_and_direction_flip() {
        let multiplier = f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
        let swipe = |y: f32, phase: TouchPhase, painted: bool| {
            wheel_scroll_lines(
                &wheel_event(ScrollDelta::Pixels(Point::new(px(0.0), px(y))), phase),
                10.0,
                painted,
                false,
                multiplier,
                16.0,
            )
        };
        assert_eq!(swipe(4.0, TouchPhase::Started, true), (0, 14.0));
        assert_eq!(swipe(-4.0, TouchPhase::Moved, true), (0, 6.0));
        assert_eq!(swipe(8.0, TouchPhase::Moved, true), (1, 2.0));
        assert_eq!(
            swipe(-4.0, TouchPhase::Moved, false),
            (0, -4.0),
            "hidden remainder still drops on a flip"
        );
        let wheel = wheel_scroll_lines(
            &wheel_event(ScrollDelta::Lines(Point::new(0.0, -0.1)), TouchPhase::Moved),
            10.0,
            true,
            false,
            multiplier,
            16.0,
        );
        assert_eq!(wheel, (-3, 0.0), "wheel clicks stay line-based");
    }

    #[test]
    fn mouse_tracking_trackpad_preserves_remainder_across_gesture_starts_and_responds_to_short_flicks()
     {
        let multiplier = f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
        let line_height_px = 16.0;

        // Two short TouchPhase::Started flicks in the same direction accumulate without a dead-zone.
        let (lines1, rem1) = wheel_scroll_lines(
            &wheel_event(
                ScrollDelta::Pixels(Point::new(px(0.0), px(5.0))),
                TouchPhase::Started,
            ),
            0.0,
            false,
            true,
            multiplier,
            line_height_px,
        );
        assert_eq!((lines1, rem1), (0, 5.0));

        let (lines2, rem2) = wheel_scroll_lines(
            &wheel_event(
                ScrollDelta::Pixels(Point::new(px(0.0), px(5.0))),
                TouchPhase::Started,
            ),
            rem1,
            false,
            true,
            multiplier,
            line_height_px,
        );
        assert_eq!(
            (lines2, rem2),
            (1, 2.0),
            "second short flick carries remainder across TouchPhase::Started and crosses half-line step"
        );

        // A single small intentional gesture (half a line) emits a wheel step immediately.
        let (small_lines, small_rem) = wheel_scroll_lines(
            &wheel_event(
                ScrollDelta::Pixels(Point::new(px(0.0), px(-8.0))),
                TouchPhase::Started,
            ),
            0.0,
            false,
            true,
            multiplier,
            line_height_px,
        );
        assert_eq!((small_lines, small_rem), (-1, 0.0));

        // Direction flip still drops the carried remainder.
        let (flip_lines, flip_rem) = wheel_scroll_lines(
            &wheel_event(
                ScrollDelta::Pixels(Point::new(px(0.0), px(-4.0))),
                TouchPhase::Started,
            ),
            6.0,
            false,
            true,
            multiplier,
            line_height_px,
        );
        assert_eq!((flip_lines, flip_rem), (0, -4.0));

        // Discrete mouse wheel clicks remain line-based (not doubled by half-line pixel step).
        let (click_lines, click_rem) = wheel_scroll_lines(
            &wheel_event(ScrollDelta::Lines(Point::new(0.0, 0.1)), TouchPhase::Moved),
            0.0,
            false,
            true,
            multiplier,
            line_height_px,
        );
        assert_eq!((click_lines, click_rem), (3, 0.0));
    }

    #[test]
    fn non_finite_wheel_delta_scrolls_nothing_and_keeps_remainder() {
        let event = wheel_event(
            ScrollDelta::Lines(Point::new(0.0, f32::NAN)),
            TouchPhase::Started,
        );
        assert_eq!(
            wheel_scroll_lines(&event, 5.0, false, false, 3.0, 16.0),
            (0, 5.0)
        );
    }

    #[test]
    fn ten_tenth_line_wheel_ticks_scroll_exactly_one_line() {
        let line_height_px = 17.0;
        let (total, remainder) = (0..10).fold((0_isize, 0.0_f32), |(total, remainder), _| {
            let (lines, next) =
                accumulate_scroll_lines(remainder, 0.1 * line_height_px, line_height_px);
            (total + lines, next)
        });
        assert_eq!(total, 1);
        assert!(remainder.abs() < 0.01 * line_height_px);
    }

    #[test]
    fn scroll_accumulator_drops_remainder_on_direction_flip_and_clamps() {
        assert_eq!(accumulate_scroll_lines(8.0, -4.0, 16.0), (0, -4.0));
        assert_eq!(
            accumulate_scroll_lines(0.0, 16.0 * 1_000.0, 16.0).0,
            MAX_SCROLL_LINES_PER_EVENT
        );
        assert_eq!(accumulate_scroll_lines(0.0, -48.0, 16.0).0, -3);
    }

    #[test]
    fn single_pass_smooth_scroll_uses_one_begin_frame_two_layers_and_paints_ime_preedit() {
        let mut snapshot = TerminalSnapshot::blank(10, 3);
        snapshot.cells[0] = TerminalCell::from_char('A', TerminalCellStyle::default(), 1);
        snapshot.row_meta[0].row_generation = 1;
        snapshot.cursor = owo_mux_core::TerminalCursor::new(1, 0, true);

        let mut edge = TerminalSnapshot::blank(10, 1);
        edge.cells[0] = TerminalCell::from_char('E', TerminalCellStyle::default(), 1);
        edge.row_meta[0].row_generation = 2;

        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(200.0), px(120.0)),
        );
        let theme = ThemeColors::from_preset(owo_mux_core::ThemePreset::MonochromeDark);
        let config = TerminalRenderConfig::default();
        let mut cache = ShapedRowCache::<MockShapedLine>::default();
        let mut surface = TestPaintSurface::new();
        let clock_before = cache.frame_counter;

        paint_terminal_snapshot_to_surface_with_overlays(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &config,
            px(8.0),
            true,
            None,
            None,
            Some(SmoothScrollFrame {
                offset_px: 5.5,
                edge_row: &edge,
                edge_selection: None,
            }),
            Some("nihon"),
            &mut cache,
            &mut surface,
        );

        assert_eq!(
            cache.frame_counter,
            clock_before + 1,
            "single-pass smooth scroll must advance ShapedRowCache frame_counter exactly once"
        );
        assert_eq!(
            surface.layer_count, 2,
            "single-pass smooth scroll must keep Pass 1 + Pass 2 in 2 Metal layers"
        );
        assert!(
            !surface.underline_layers.is_empty(),
            "inline IME preedit must paint an underline at the cursor cell"
        );
    }
}
