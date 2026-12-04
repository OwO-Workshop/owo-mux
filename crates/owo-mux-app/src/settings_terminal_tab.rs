use std::path::{Path, PathBuf};

use gpui::{
    Context, Font, FontStyle, FontWeight, KeyDownEvent, MouseButton, SharedString, Window, div,
    prelude::*, px, rgb, rgba,
};
use owo_mux_core::{
    ANSI_PALETTE_LEN, DEFAULT_CURSOR_OPACITY_PERCENT, DEFAULT_MINIMUM_CONTRAST_TENTHS,
    DEFAULT_MOUSE_SCROLL_MULTIPLIER, DEFAULT_TERMINAL_FONT_SIZE_PX,
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, DEFAULT_TERMINAL_PADDING_X_PX,
    DEFAULT_TERMINAL_PADDING_Y_PX, GhosttyImportReport, KeyModifiers, MAX_CURSOR_OPACITY_PERCENT,
    MAX_MOUSE_SCROLL_MULTIPLIER, MAX_TERMINAL_FONT_FAMILY_CHARS, MAX_TERMINAL_FONT_SIZE_PX,
    MAX_TERMINAL_LINE_HEIGHT_PERCENT, MAX_TERMINAL_PADDING_PX, MIN_CURSOR_OPACITY_PERCENT,
    MIN_MOUSE_SCROLL_MULTIPLIER, MIN_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_LINE_HEIGHT_PERCENT,
    MIN_TERMINAL_PADDING_PX, TerminalClipboardWritePolicy, TerminalCursorStyle,
    TerminalPalettePreset, TerminalRgb, TerminalSettings, TerminalSettingsUpdate, TerminalVtConfig,
    clamp_cursor_opacity_percent, clamp_line_height_percent, clamp_minimum_contrast_tenths,
    clamp_mouse_scroll_multiplier, clamp_terminal_padding_px, default_ghostty_config_paths,
    format_hex_rgb_color, load_ghostty_config_file, parse_hex_rgb_color, validate_font_family,
};

use crate::panels::simple_tooltip_builder;
use crate::settings_window::{
    SETTINGS_FONT_SIZE_READOUT_WIDTH_PX, SETTINGS_STEPPER_BUTTON_SIZE_PX,
    SETTINGS_TOAST_HEX_INPUT_WIDTH_PX, SettingsSnapshot, SettingsWindow,
    render_notification_toggle_row, section_heading, settings_card, settings_row_label_column,
};
use crate::terminal_canvas::{
    TerminalRenderConfig, resolve_readable_terminal_fg_with_min_contrast,
};

/// Logical height in pixels of the pinned live mini terminal preview card at the top of the Terminal tab.
pub const TERMINAL_PREVIEW_HEIGHT_PX: f32 = 112.0;
/// Curated monospace font families offered as one-click quick presets in the Terminal Typography card.
pub const TERMINAL_FONT_PRESETS: [&str; 7] = [
    "Menlo",
    "SF Mono",
    "JetBrains Mono",
    "Fira Code",
    "Hack",
    "Iosevka",
    "Monaco",
];
/// Human-readable ANSI 0..=15 color slot labels for swatch tooltips and inline override headers.
pub const ANSI_SLOT_NAMES: [&str; ANSI_PALETTE_LEN] = [
    "Black",
    "Red",
    "Green",
    "Yellow",
    "Blue",
    "Magenta",
    "Cyan",
    "White",
    "Bright Black",
    "Bright Red",
    "Bright Green",
    "Bright Yellow",
    "Bright Blue",
    "Bright Magenta",
    "Bright Cyan",
    "Bright White",
];
/// Stepped minimum contrast ratio presets in tenths (`Off / 1.0`, `3.0`, `4.5`, `7.0`, `10.0`).
pub const MINIMUM_CONTRAST_STEPS_TENTHS: [u16; 5] = [10, 30, 45, 70, 100];
/// Segmented scrollback memory cap presets in bytes (`2 MB`, `10 MB`, `25 MB`, `50 MB`, `100 MB`).
pub const SCROLLBACK_PRESETS: [(&str, usize); 5] = [
    ("2 MB", 2 * 1024 * 1024),
    ("10 MB", 10 * 1024 * 1024),
    ("25 MB", 25 * 1024 * 1024),
    ("50 MB", 50 * 1024 * 1024),
    ("100 MB", 100 * 1024 * 1024),
];
/// Step increment in percentage points for the terminal line-height stepper.
const LINE_HEIGHT_STEP_PERCENT: u16 = 5;
/// Step increment in percentage points for the terminal cursor-opacity stepper.
const CURSOR_OPACITY_STEP_PERCENT: u8 = 5;
/// Step increment in logical pixels for horizontal and vertical terminal canvas padding steppers.
const TERMINAL_PADDING_STEP_PX: u16 = 2;
/// Maximum character count accepted in an inline `#RRGGBB` terminal color hex input (`#` + 6 hex digits).
const MAX_TERMINAL_HEX_INPUT_CHARS: usize = 7;
/// Logical width in pixels of the wider numeric readout box (`146%`, `Off (1.0)`, `100%`).
const SETTINGS_WIDE_READOUT_WIDTH_PX: f32 = 58.0;
/// Logical height in pixels of each clickable ANSI-16 palette swatch tile in the 2×8 strip.
const ANSI_SWATCH_TILE_HEIGHT_PX: f32 = 22.0;
/// Logical size in pixels of each small inline surface-color preview square.
const SURFACE_COLOR_SWATCH_PX: f32 = 16.0;
/// Logical width in pixels of each compact terminal palette scheme preset card (124 px fits 4 cards cleanly per row at 580 px).
const PALETTE_PRESET_CARD_WIDTH_PX: f32 = 124.0;
/// Logical height in pixels of the 4-bar miniature palette strip inside each scheme preset card.
const PALETTE_PRESET_STRIP_HEIGHT_PX: f32 = 14.0;

/// Availability status for one curated monospace font preset against installed macOS system fonts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontPresetOption {
    /// Canonical font family name written to `TerminalSettings::font_family`.
    pub family: &'static str,
    /// `true` when CoreText reports this font family as installed on the current Mac.
    pub installed: bool,
}

/// Checks each curated preset in `TERMINAL_FONT_PRESETS` against `installed_fonts` from `window.text_system().all_font_names()`.
pub fn resolve_font_preset_availability(installed_fonts: &[String]) -> Vec<FontPresetOption> {
    TERMINAL_FONT_PRESETS
        .iter()
        .map(|&family| {
            let installed = installed_fonts.iter().any(|candidate| {
                let trimmed = candidate.trim();
                trimmed.eq_ignore_ascii_case(family)
                    || (family == "SF Mono"
                        && (trimmed.eq_ignore_ascii_case(".SF NS Mono")
                            || trimmed.eq_ignore_ascii_case("SFMono-Regular")
                            || trimmed.eq_ignore_ascii_case("SFMono")))
            });
            FontPresetOption { family, installed }
        })
        .collect()
}

/// Pure-Rust inline custom font-family text editor state for the Terminal tab's Typography card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalFontFamilyEditor {
    /// Current draft font family name (for example `"JetBrains Mono"`).
    pub buffer: String,
    /// Inline validation error shown beneath the input if submission failed.
    pub error: Option<String>,
}

impl TerminalFontFamilyEditor {
    /// Starts editing a custom font family seeded with `initial_family`.
    pub fn new(initial_family: &str) -> Self {
        Self {
            buffer: initial_family.to_string(),
            error: None,
        }
    }

    /// Appends non-control characters up to `MAX_TERMINAL_FONT_FAMILY_CHARS`, returning `true` when mutated.
    pub fn insert_text(&mut self, raw: &str) -> bool {
        let existing = self.buffer.chars().count();
        if existing >= MAX_TERMINAL_FONT_FAMILY_CHARS {
            return false;
        }
        let budget = MAX_TERMINAL_FONT_FAMILY_CHARS - existing;
        let before_len = self.buffer.len();
        for ch in raw.chars().filter(|ch| !ch.is_control()).take(budget) {
            self.buffer.push(ch);
        }
        if self.buffer.len() > before_len {
            self.error = None;
            true
        } else {
            false
        }
    }

    /// Removes the last Unicode scalar from the font-family draft buffer.
    pub fn backspace(&mut self) {
        self.buffer.pop();
        self.error = None;
    }

    /// Clears the entire font-family draft buffer.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.error = None;
    }

    /// Validates the draft font-family name using `owo_mux_core::validate_font_family`.
    pub fn validate(&self) -> Result<String, String> {
        validate_font_family(&self.buffer).map_err(|err| err.to_string())
    }
}

/// Identifies which terminal color override slot is currently open in the inline `#RRGGBB` hex editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalColorHexTarget {
    /// Terminal canvas background override (`TerminalSettings::background_color`).
    Background,
    /// Terminal default foreground override (`TerminalSettings::foreground_color`).
    Foreground,
    /// Text selection highlight background override (`TerminalSettings::selection_background`).
    SelectionBackground,
    /// Text selection highlight foreground override (`TerminalSettings::selection_foreground`).
    SelectionForeground,
    /// Cursor fill color override (`TerminalSettings::cursor_color`).
    CursorColor,
    /// Text color beneath opaque block cursor (`TerminalSettings::cursor_text_color`).
    CursorTextColor,
    /// Per-slot ANSI 0..=15 palette override (`TerminalSettings::ansi_palette_overrides[slot]`).
    AnsiSlot(usize),
}

impl TerminalColorHexTarget {
    /// Stable lowercase slug used for GPUI element IDs.
    pub fn slug(self) -> String {
        match self {
            Self::Background => "background".to_string(),
            Self::Foreground => "foreground".to_string(),
            Self::SelectionBackground => "selection-bg".to_string(),
            Self::SelectionForeground => "selection-fg".to_string(),
            Self::CursorColor => "cursor-color".to_string(),
            Self::CursorTextColor => "cursor-text-color".to_string(),
            Self::AnsiSlot(slot) => format!("ansi-{slot}"),
        }
    }

    /// Human-readable label shown in inline editor headers and error messages.
    pub fn label(self) -> String {
        match self {
            Self::Background => "Background".to_string(),
            Self::Foreground => "Foreground".to_string(),
            Self::SelectionBackground => "Selection BG".to_string(),
            Self::SelectionForeground => "Selection FG".to_string(),
            Self::CursorColor => "Cursor Color".to_string(),
            Self::CursorTextColor => "Cursor Text Color".to_string(),
            Self::AnsiSlot(slot) => {
                let name = ANSI_SLOT_NAMES.get(slot).copied().unwrap_or("Color");
                format!("ANSI {slot} ({name})")
            }
        }
    }

    /// Builds the `TerminalSettingsUpdate` applying `color` (`None` resets to preset/theme default).
    pub fn to_update(self, color: Option<u32>) -> TerminalSettingsUpdate {
        let mut update = TerminalSettingsUpdate::default();
        match self {
            Self::Background => update.background_color = Some(color),
            Self::Foreground => update.foreground_color = Some(color),
            Self::SelectionBackground => update.selection_background = Some(color),
            Self::SelectionForeground => update.selection_foreground = Some(color),
            Self::CursorColor => update.cursor_color = Some(color),
            Self::CursorTextColor => update.cursor_text_color = Some(color),
            Self::AnsiSlot(slot) => {
                if slot < ANSI_PALETTE_LEN {
                    update.ansi_palette_overrides[slot] = Some(color);
                }
            }
        }
        update
    }
}

/// Pure-Rust inline `#RRGGBB` hex color editor state for any Terminal tab color override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalColorHexEditor {
    /// Terminal color field currently being edited.
    pub target: TerminalColorHexTarget,
    /// Current draft hex text (for example `"#89B4FA"`).
    pub buffer: String,
    /// Inline validation error shown beneath the editor if submission failed.
    pub error: Option<String>,
}

impl TerminalColorHexEditor {
    /// Starts editing `target` seeded with its current `#RRGGBB` override or empty string for default.
    pub fn new(target: TerminalColorHexTarget, initial_color: Option<u32>) -> Self {
        Self {
            target,
            buffer: initial_color.map(format_hex_rgb_color).unwrap_or_default(),
            error: None,
        }
    }

    /// Appends hex-safe ASCII characters (`#` and `0-9`, `A-F`, `a-f`) up to `MAX_TERMINAL_HEX_INPUT_CHARS`.
    pub fn insert_text(&mut self, raw: &str) -> bool {
        let existing = self.buffer.chars().count();
        if existing >= MAX_TERMINAL_HEX_INPUT_CHARS {
            return false;
        }
        let budget = MAX_TERMINAL_HEX_INPUT_CHARS - existing;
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

    /// Validates the draft buffer: empty clears to default (`Ok(None)`), valid `#RRGGBB` returns `Ok(Some(rgb))`.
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

/// Inline status banner shown beneath the Terminal tab's Ghostty import / reset action strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhosttyImportBanner {
    /// Clean import or reset with zero warnings.
    Success(String),
    /// Import completed with parse warnings or zero recognized settings.
    Warning(String),
    /// Config discovery, I/O, symlink check, or apply failed.
    Error(String),
}

impl GhosttyImportBanner {
    /// Returns the human-readable message text rendered inside the banner.
    pub fn message(&self) -> &str {
        match self {
            Self::Success(msg) | Self::Warning(msg) | Self::Error(msg) => msg.as_str(),
        }
    }
}

/// Formats a `GhosttyImportReport` into a concise, non-truncating inline status banner.
pub fn format_ghostty_import_banner(report: &GhosttyImportReport) -> GhosttyImportBanner {
    let applied_count = report.applied_keys.len();
    let ignored_count = report.ignored_keys.len();
    let warning_count = report.warnings.len();

    if applied_count == 0 && ignored_count == 0 && warning_count == 0 {
        return GhosttyImportBanner::Warning(
            "Ghostty config contained no recognized settings".to_string(),
        );
    }

    let setting_word = if applied_count == 1 {
        "setting"
    } else {
        "settings"
    };
    let mut parts = vec![format!("Imported {applied_count} {setting_word}")];
    if ignored_count > 0 {
        parts.push(format!("{ignored_count} unsupported skipped"));
    }
    if warning_count > 0 {
        let warning_word = if warning_count == 1 {
            "warning"
        } else {
            "warnings"
        };
        parts.push(format!("{warning_count} {warning_word}"));
    }
    let summary = parts.join(" · ");
    if applied_count == 0 || warning_count > 0 {
        GhosttyImportBanner::Warning(summary)
    } else {
        GhosttyImportBanner::Success(summary)
    }
}

/// Discovers and loads the user's default macOS Ghostty config file under `home`, returning a user-friendly error when missing.
pub fn load_default_ghostty_config_for_home(
    home: Option<&Path>,
) -> Result<(TerminalSettingsUpdate, GhosttyImportReport), String> {
    let home_dir = home.ok_or_else(|| {
        "Unable to resolve HOME directory for ~/.config/ghostty/config".to_string()
    })?;
    let candidates = default_ghostty_config_paths(home_dir);
    let found = candidates
        .into_iter()
        .find(|candidate| std::fs::symlink_metadata(candidate).is_ok())
        .ok_or_else(|| {
            "No Ghostty config found at ~/.config/ghostty/config or ~/Library/Application Support/com.mitchellh.ghostty/config".to_string()
        })?;
    load_ghostty_config_file(&found).map_err(|err| err.to_string())
}

/// Steps `current` minimum contrast tenths down (`delta < 0`) or up (`delta > 0`) through `MINIMUM_CONTRAST_STEPS_TENTHS`.
pub fn step_minimum_contrast_tenths(current: u16, delta: i8) -> u16 {
    let clamped = clamp_minimum_contrast_tenths(current);
    if delta > 0 {
        MINIMUM_CONTRAST_STEPS_TENTHS
            .iter()
            .copied()
            .find(|&step| step > clamped)
            .unwrap_or(MINIMUM_CONTRAST_STEPS_TENTHS[MINIMUM_CONTRAST_STEPS_TENTHS.len() - 1])
    } else if delta < 0 {
        MINIMUM_CONTRAST_STEPS_TENTHS
            .iter()
            .rev()
            .copied()
            .find(|&step| step < clamped)
            .unwrap_or(MINIMUM_CONTRAST_STEPS_TENTHS[0])
    } else {
        clamped
    }
}

/// Formats `tenths` (`10..=210`) for the Minimum Contrast readout (`Off (1.0)`, `3.0`, `4.5`, `7.0`, `10.0`).
pub fn format_minimum_contrast_label(tenths: u16) -> String {
    let clamped = clamp_minimum_contrast_tenths(tenths);
    if clamped <= DEFAULT_MINIMUM_CONTRAST_TENTHS {
        "Off (1.0)".to_string()
    } else {
        format!("{}.{}", clamped / 10, clamped % 10)
    }
}

/// Resolves one ANSI `0..=15` foreground color for the live preview honoring `bold_is_bright` and `minimum_contrast_tenths`.
pub fn resolve_preview_ansi_color(vt: &TerminalVtConfig, index: usize, bold: bool) -> u32 {
    let promoted = if vt.bold_is_bright && bold && index < 8 {
        index + 8
    } else {
        index.min(ANSI_PALETTE_LEN - 1)
    };
    let raw = vt.ansi_palette[promoted];
    resolve_preview_text_color(
        raw,
        vt.default_bg,
        vt.default_fg,
        vt.minimum_contrast_tenths,
    )
}

/// Resolves `fg` against `bg` using the live terminal canvas's exact WCAG minimum-contrast adjuster.
pub fn resolve_preview_text_color(
    fg: u32,
    bg: u32,
    default_fg: u32,
    minimum_contrast_tenths: u16,
) -> u32 {
    let min_contrast = f64::from(clamp_minimum_contrast_tenths(minimum_contrast_tenths)) / 10.0;
    resolve_readable_terminal_fg_with_min_contrast(
        TerminalRgb::from_u32(fg),
        TerminalRgb::from_u32(bg),
        TerminalRgb::from_u32(default_fg),
        min_contrast,
    )
    .to_u32()
}

/// Packs a 24-bit cursor RGB color and opacity percentage (`10..=100`) into GPUI `0xRRGGBBAA`.
pub const fn cursor_rgba_with_opacity(cursor_rgb: u32, opacity_percent: u8) -> u32 {
    let pct = clamp_cursor_opacity_percent(opacity_percent) as u32;
    let alpha = (pct * 255 + 50) / 100;
    let alpha_clamped = if alpha > 255 { 255 } else { alpha };
    ((cursor_rgb & 0x00FF_FFFF) << 8) | alpha_clamped
}

/// Mutable UI state owned by `SettingsWindow` for the Terminal settings tab.
#[derive(Debug, Default)]
pub struct TerminalTabState {
    /// Cached macOS installed font family names queried once from `window.text_system().all_font_names()`.
    pub installed_fonts: Option<Vec<String>>,
    /// Active inline custom font-family text editor, when focused.
    pub font_editor: Option<TerminalFontFamilyEditor>,
    /// Active inline `#RRGGBB` color override editor (ANSI 0..=15 or surface/cursor color), when focused.
    pub color_editor: Option<TerminalColorHexEditor>,
    /// Latest inline Ghostty import or reset status banner.
    pub import_banner: Option<GhosttyImportBanner>,
}

impl TerminalTabState {
    /// Clears active inline text editors while preserving cached installed font names and status banners.
    pub fn clear_editors(&mut self) {
        self.font_editor = None;
        self.color_editor = None;
    }
}

impl SettingsWindow {
    /// Lazily caches installed macOS font family names once per `SettingsWindow` lifetime.
    pub(crate) fn ensure_installed_fonts_loaded(&mut self, window: &Window) {
        if self.terminal_tab.installed_fonts.is_none() {
            self.terminal_tab.installed_fonts = Some(window.text_system().all_font_names());
        }
    }

    /// Applies a `TerminalSettingsUpdate` live on `CockpitShell`, returning any validation error.
    pub(crate) fn apply_terminal_update(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(cockpit) = self.cockpit.upgrade() else {
            return Ok(());
        };
        cockpit.update(cx, |shell, cx| {
            shell.apply_terminal_settings_update(update, cx)
        })
    }

    /// Handles keyboard input while either the Terminal font-family or `#RRGGBB` color editor is focused.
    ///
    /// Returns `true` when the keystroke was consumed by a Terminal tab editor.
    pub(crate) fn handle_terminal_tab_key_down(
        &mut self,
        event: &KeyDownEvent,
        modifiers: KeyModifiers,
        key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(editor) = self.terminal_tab.font_editor.as_mut() {
            if key == "escape" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.terminal_tab.font_editor = None;
                    cx.notify();
                }
                return true;
            }
            if key == "enter" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.submit_terminal_font_editor(cx);
                }
                return true;
            }
            if key == "backspace" {
                cx.stop_propagation();
                if modifiers.platform {
                    editor.clear();
                } else {
                    editor.backspace();
                }
                cx.notify();
                return true;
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
                return true;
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
                    if editor.insert_text(text) {
                        cx.notify();
                    }
                    return true;
                }
            }
            return true;
        }

        if let Some(editor) = self.terminal_tab.color_editor.as_mut() {
            if key == "escape" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.terminal_tab.color_editor = None;
                    cx.notify();
                }
                return true;
            }
            if key == "enter" {
                if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                    cx.stop_propagation();
                    self.submit_terminal_color_editor(cx);
                }
                return true;
            }
            if key == "backspace" {
                cx.stop_propagation();
                if modifiers.platform {
                    editor.clear();
                } else {
                    editor.backspace();
                }
                cx.notify();
                return true;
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
                return true;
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
                    return true;
                }
            }
            return true;
        }

        false
    }

    /// Validates and commits the active inline custom font-family editor onto `CockpitShell`.
    pub(crate) fn submit_terminal_font_editor(&mut self, cx: &mut Context<Self>) {
        let validated = match self.terminal_tab.font_editor.as_ref() {
            Some(editor) => editor.validate(),
            None => return,
        };
        match validated {
            Ok(family) => {
                let update = TerminalSettingsUpdate {
                    font_family: Some(family),
                    ..Default::default()
                };
                match self.apply_terminal_update(update, cx) {
                    Ok(()) => {
                        self.terminal_tab.font_editor = None;
                    }
                    Err(err) => {
                        if let Some(editor) = self.terminal_tab.font_editor.as_mut() {
                            editor.error = Some(err);
                        }
                    }
                }
            }
            Err(err) => {
                if let Some(editor) = self.terminal_tab.font_editor.as_mut() {
                    editor.error = Some(err);
                }
            }
        }
        cx.notify();
    }

    /// Validates and commits the active inline `#RRGGBB` terminal color editor onto `CockpitShell`.
    pub(crate) fn submit_terminal_color_editor(&mut self, cx: &mut Context<Self>) {
        let (target, parsed) = match self.terminal_tab.color_editor.as_ref() {
            Some(editor) => (editor.target, editor.parse_override()),
            None => return,
        };
        match parsed {
            Ok(color_opt) => {
                let update = target.to_update(color_opt);
                match self.apply_terminal_update(update, cx) {
                    Ok(()) => {
                        self.terminal_tab.color_editor = None;
                    }
                    Err(err) => {
                        if let Some(editor) = self.terminal_tab.color_editor.as_mut() {
                            editor.error = Some(err);
                        }
                    }
                }
            }
            Err(err) => {
                if let Some(editor) = self.terminal_tab.color_editor.as_mut() {
                    editor.error = Some(err);
                }
            }
        }
        cx.notify();
    }

    /// Imports the user's macOS Ghostty config file live via `CockpitShell::import_ghostty_config_from_update`.
    fn run_ghostty_import(&mut self, cx: &mut Context<Self>) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match load_default_ghostty_config_for_home(home.as_deref()) {
            Ok((update, report)) => {
                let Some(cockpit) = self.cockpit.upgrade() else {
                    return;
                };
                match cockpit.update(cx, |shell, cx| {
                    shell.import_ghostty_config_from_update(update, cx)
                }) {
                    Ok(()) => {
                        self.terminal_tab.clear_editors();
                        self.terminal_tab.import_banner =
                            Some(format_ghostty_import_banner(&report));
                    }
                    Err(err) => {
                        self.terminal_tab.import_banner = Some(GhosttyImportBanner::Error(err));
                    }
                }
            }
            Err(err) => {
                self.terminal_tab.import_banner = Some(GhosttyImportBanner::Error(err));
            }
        }
        cx.notify();
    }

    /// Renders the pinned Terminal tab top header: Ghostty import / Reset action strip, optional status banner, and live mini terminal preview card.
    pub(crate) fn render_terminal_tab_pinned_header(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let is_default = snapshot.terminal == TerminalSettings::default();

        let action_strip = div()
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
                    .flex_col()
                    .gap_0p5()
                    .child(section_heading("LIVE PREVIEW", colors))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child(format!(
                                "{} · {} px · {}%",
                                snapshot.terminal.font_family,
                                snapshot.terminal.font_size_px,
                                snapshot.terminal.line_height_percent
                            )),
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
                            .id("settings-terminal-import-ghostty")
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_accent))
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_primary))
                            .tooltip(simple_tooltip_builder(
                                "Load ~/.config/ghostty/config or macOS Ghostty Application Support config",
                                colors,
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _window, cx| {
                                    cx.stop_propagation();
                                    view.run_ghostty_import(cx);
                                }),
                            )
                            .child("Import Ghostty Config"),
                    )
                    .child(
                        div()
                            .id("settings-terminal-reset-defaults")
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(if is_default {
                                rgb(colors.border_subtle)
                            } else {
                                rgb(colors.border_accent)
                            })
                            .bg(rgb(colors.bg_surface))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_default {
                                rgb(colors.text_muted)
                            } else {
                                rgb(colors.text_primary)
                            })
                            .when(!is_default, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.reset_terminal_settings(cx);
                                                });
                                            }
                                            view.terminal_tab.clear_editors();
                                            view.terminal_tab.import_banner = Some(
                                                GhosttyImportBanner::Success(
                                                    "Reset terminal settings to defaults"
                                                        .to_string(),
                                                ),
                                            );
                                            cx.notify();
                                        }),
                                    )
                            })
                            .child("Reset Defaults"),
                    ),
            );

        let banner_element = self.terminal_tab.import_banner.as_ref().map(|banner| {
            let (border_rgb, text_rgb) = match banner {
                GhosttyImportBanner::Success(_) => (colors.status_running, colors.status_running),
                GhosttyImportBanner::Warning(_) => {
                    (colors.status_attention, colors.status_attention)
                }
                GhosttyImportBanner::Error(_) => (colors.status_error, colors.status_error),
            };
            div()
                .id("settings-terminal-import-banner")
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(border_rgb))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(text_rgb))
                        .child(banner.message().to_string()),
                )
                .child(
                    div()
                        .id("settings-terminal-import-banner-dismiss")
                        .flex_shrink_0()
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _window, cx| {
                                cx.stop_propagation();
                                view.terminal_tab.import_banner = None;
                                cx.notify();
                            }),
                        )
                        .child("×"),
                )
        });

        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgb(colors.border_subtle))
            .bg(rgb(colors.bg_panel))
            .flex()
            .flex_col()
            .gap_2()
            .child(action_strip)
            .when_some(banner_element, |el, banner| el.child(banner))
            .child(render_live_terminal_preview_card(
                &snapshot.terminal,
                colors,
            ))
    }

    /// Renders all four organized Terminal settings cards inside the scrollable Terminal tab body.
    pub(crate) fn render_terminal_tab_cards(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.render_typography_card(snapshot, cx))
            .child(self.render_cursor_card(snapshot, cx))
            .child(self.render_colors_and_spacing_card(snapshot, cx))
            .child(self.render_behavior_and_input_card(snapshot, cx))
    }

    /// Renders Card 1 (`TYPOGRAPHY`): font presets + custom font input, size stepper, line height %, ligatures.
    fn render_typography_card(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let term = &snapshot.terminal;
        let installed_fonts = self.terminal_tab.installed_fonts.as_deref().unwrap_or(&[]);
        let font_options = resolve_font_preset_availability(installed_fonts);

        let mut preset_buttons = div().w_full().min_w_0().flex().flex_wrap().gap_1p5();
        for option in font_options {
            let is_selected = term.font_family.eq_ignore_ascii_case(option.family);
            let family = option.family;
            let tooltip_text = if option.installed {
                format!("Use {family} (installed)")
            } else {
                format!("{family} (not detected in macOS system fonts)")
            };
            preset_buttons = preset_buttons.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-terminal-font-preset-{}",
                        family.to_ascii_lowercase().replace(' ', "-")
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2()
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
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .tooltip(simple_tooltip_builder(tooltip_text, colors))
                    .text_xs()
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        rgb(colors.text_primary)
                    } else if option.installed {
                        rgb(colors.text_secondary)
                    } else {
                        rgb(colors.text_muted)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            view.terminal_tab.font_editor = None;
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    font_family: Some(family.to_string()),
                                    ..Default::default()
                                },
                                cx,
                            );
                            cx.notify();
                        }),
                    )
                    .child(family),
            );
        }

        let font_editor = self.terminal_tab.font_editor.as_ref();
        let is_editing_font = font_editor.is_some();
        let font_input_display = match font_editor {
            Some(editor) if editor.buffer.is_empty() => "Type font family name…".to_string(),
            Some(editor) => editor.buffer.clone(),
            None => term.font_family.clone(),
        };
        let font_input_error = font_editor.and_then(|editor| editor.error.clone());
        let current_family_for_edit = term.font_family.clone();

        let can_dec_size = term.font_size_px > MIN_TERMINAL_FONT_SIZE_PX;
        let can_inc_size = term.font_size_px < MAX_TERMINAL_FONT_SIZE_PX;
        let can_reset_size = term.font_size_px != DEFAULT_TERMINAL_FONT_SIZE_PX;

        let font_size_stepper = render_stepper_with_reset(
            "settings-terminal-font-decrease",
            "settings-terminal-font-increase",
            "settings-terminal-font-reset",
            format!("{} px", term.font_size_px),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            can_dec_size,
            can_inc_size,
            can_reset_size,
            colors,
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                if let Some(cockpit) = view.cockpit.upgrade() {
                    cockpit.update(cx, |shell, cx| {
                        shell.zoom_out_terminal_font(None, cx);
                    });
                }
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                if let Some(cockpit) = view.cockpit.upgrade() {
                    cockpit.update(cx, |shell, cx| {
                        shell.zoom_in_terminal_font(None, cx);
                    });
                }
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                if let Some(cockpit) = view.cockpit.upgrade() {
                    cockpit.update(cx, |shell, cx| {
                        shell.reset_terminal_font_size(None, cx);
                    });
                }
            }),
        );

        let line_height_pct = term.line_height_percent;
        let can_dec_lh = line_height_pct > MIN_TERMINAL_LINE_HEIGHT_PERCENT;
        let can_inc_lh = line_height_pct < MAX_TERMINAL_LINE_HEIGHT_PERCENT;
        let can_reset_lh = line_height_pct != DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT;

        let line_height_stepper = render_stepper_with_reset(
            "settings-terminal-line-height-decrease",
            "settings-terminal-line-height-increase",
            "settings-terminal-line-height-reset",
            format!("{line_height_pct}%"),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            can_dec_lh,
            can_inc_lh,
            can_reset_lh,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_line_height_percent(
                    line_height_pct.saturating_sub(LINE_HEIGHT_STEP_PERCENT),
                );
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        line_height_percent: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_line_height_percent(
                    line_height_pct.saturating_add(LINE_HEIGHT_STEP_PERCENT),
                );
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        line_height_percent: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        line_height_percent: Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        let ligatures_enabled = term.font_ligatures;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("TYPOGRAPHY", colors))
            .child(
                settings_card(colors)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(settings_row_label_column(
                                "Font Family",
                                "Pick an installed macOS monospace font or enter any custom family",
                                colors.text_primary,
                                colors,
                            ))
                            .child(preset_buttons)
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id("settings-terminal-font-custom-input")
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_md()
                                            .cursor_text()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(if is_editing_font {
                                                rgb(colors.border_accent)
                                            } else {
                                                rgb(colors.border_subtle)
                                            })
                                            .hover(|style| {
                                                style.border_color(rgb(colors.border_accent))
                                            })
                                            .flex()
                                            .items_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |view, _, window, cx| {
                                                    cx.stop_propagation();
                                                    view.clear_all_inline_editors();
                                                    view.terminal_tab.font_editor = Some(
                                                        TerminalFontFamilyEditor::new(
                                                            &current_family_for_edit,
                                                        ),
                                                    );
                                                    view.focus_handle.focus(window);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .text_color(
                                                        if is_editing_font
                                                            && font_editor.is_some_and(|e| {
                                                                e.buffer.is_empty()
                                                            })
                                                        {
                                                            rgb(colors.text_muted)
                                                        } else {
                                                            rgb(colors.text_primary)
                                                        },
                                                    )
                                                    .child(font_input_display),
                                            )
                                            .when(is_editing_font, |el| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .ml_0p5()
                                                        .w(px(1.5))
                                                        .h(px(12.0))
                                                        .bg(rgb(colors.border_accent)),
                                                )
                                            }),
                                    )
                                    .when(is_editing_font, |el| {
                                        el.child(
                                            div()
                                                .id("settings-terminal-font-custom-apply")
                                                .flex_shrink_0()
                                                .whitespace_nowrap()
                                                .px_2p5()
                                                .py_1()
                                                .rounded_md()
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
                                                        view.submit_terminal_font_editor(cx);
                                                    }),
                                                )
                                                .child("Apply"),
                                        )
                                    }),
                            )
                            .when_some(font_input_error, |el, err_msg| {
                                el.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(colors.status_error))
                                        .child(err_msg),
                                )
                            }),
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
                                "Font Size",
                                "Scale terminal text (9–28 px · ⌘+, ⌘−, ⌘0)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(font_size_stepper),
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
                                "Line Height",
                                "Vertical row spacing percentage (100%–200%)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(line_height_stepper),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-terminal-font-ligatures",
                        "Font Ligatures",
                        "Combine multi-character operators like ->, =>, and !== when supported by the font",
                        ligatures_enabled,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    font_ligatures: Some(!ligatures_enabled),
                                    ..Default::default()
                                },
                                cx,
                            );
                        }),
                    )),
            )
    }

    /// Renders Card 2 (`CURSOR`): style segmented buttons, blink 3-way toggle, opacity stepper, and cursor/text color overrides.
    fn render_cursor_card(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let term = &snapshot.terminal;
        let vt = term.to_vt_config(&colors);

        let mut style_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for style in TerminalCursorStyle::ALL {
            let is_selected = term.cursor_style == style;
            let short_label = match style {
                TerminalCursorStyle::Block => "Block",
                TerminalCursorStyle::Bar => "Bar",
                TerminalCursorStyle::Underline => "Underline",
                TerminalCursorStyle::BlockHollow => "Hollow",
            };
            style_buttons = style_buttons.child(render_segment_button(
                SharedString::from(format!("settings-terminal-cursor-style-{}", style.slug())),
                short_label,
                is_selected,
                colors,
                cx.listener(move |view, _, _window, cx| {
                    cx.stop_propagation();
                    let _ = view.apply_terminal_update(
                        TerminalSettingsUpdate {
                            cursor_style: Some(style),
                            ..Default::default()
                        },
                        cx,
                    );
                }),
            ));
        }

        let blink_choices: [(&str, &str, Option<bool>); 3] = [
            ("auto", "Auto", None),
            ("on", "On", Some(true)),
            ("off", "Off", Some(false)),
        ];
        let mut blink_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for (slug, label, blink_val) in blink_choices {
            let is_selected = term.cursor_blink == blink_val;
            blink_buttons = blink_buttons.child(render_segment_button(
                SharedString::from(format!("settings-terminal-cursor-blink-{slug}")),
                label,
                is_selected,
                colors,
                cx.listener(move |view, _, _window, cx| {
                    cx.stop_propagation();
                    let _ = view.apply_terminal_update(
                        TerminalSettingsUpdate {
                            cursor_blink: Some(blink_val),
                            ..Default::default()
                        },
                        cx,
                    );
                }),
            ));
        }

        let opacity_pct = term.cursor_opacity_percent;
        let opacity_stepper = render_stepper_with_reset(
            "settings-terminal-cursor-opacity-decrease",
            "settings-terminal-cursor-opacity-increase",
            "settings-terminal-cursor-opacity-reset",
            format!("{opacity_pct}%"),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            opacity_pct > MIN_CURSOR_OPACITY_PERCENT,
            opacity_pct < MAX_CURSOR_OPACITY_PERCENT,
            opacity_pct != DEFAULT_CURSOR_OPACITY_PERCENT,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_cursor_opacity_percent(
                    opacity_pct.saturating_sub(CURSOR_OPACITY_STEP_PERCENT),
                );
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        cursor_opacity_percent: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_cursor_opacity_percent(
                    opacity_pct.saturating_add(CURSOR_OPACITY_STEP_PERCENT),
                );
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        cursor_opacity_percent: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        cursor_opacity_percent: Some(DEFAULT_CURSOR_OPACITY_PERCENT),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        let effective_cursor_rgb = vt.cursor_color.unwrap_or(colors.terminal_cursor);
        let effective_cursor_text_rgb = vt.cursor_text_color.unwrap_or(vt.default_bg);

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("CURSOR", colors))
            .child(
                settings_card(colors)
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
                                "Cursor Style",
                                "Default cursor geometry in terminal viewports",
                                colors.text_primary,
                                colors,
                            ))
                            .child(style_buttons),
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
                                "Cursor Blink",
                                "Auto defers to shell and program DECSET state",
                                colors.text_primary,
                                colors,
                            ))
                            .child(blink_buttons),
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
                                "Cursor Opacity",
                                "Cursor fill translucency (10%–100%)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(opacity_stepper),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::CursorColor,
                        "Cursor Color",
                        "Override cursor fill color (#RRGGBB)",
                        term.cursor_color,
                        effective_cursor_rgb,
                        colors,
                        cx,
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::CursorTextColor,
                        "Cursor Text Color",
                        "Glyph color rendered under an opaque block cursor",
                        term.cursor_text_color,
                        effective_cursor_text_rgb,
                        colors,
                        cx,
                    )),
            )
    }

    /// Renders Card 3 (`COLORS & SPACING`): 11 Ghostty ANSI-16 presets, 2×8 ANSI swatch strip, surface overrides, bold-is-bright, minimum contrast, and X/Y padding.
    fn render_colors_and_spacing_card(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let term = &snapshot.terminal;
        let vt = term.to_vt_config(&colors);
        let override_count = term
            .ansi_palette_overrides
            .iter()
            .filter(|slot| slot.is_some())
            .count();

        let mut preset_grid = div().w_full().min_w_0().flex().flex_wrap().gap_1p5();
        for preset in TerminalPalettePreset::ALL {
            let is_selected = term.ansi_palette_preset == preset;
            let spec = preset.spec();
            let preview_bg = if preset == TerminalPalettePreset::ThemeDefault {
                colors.terminal_bg
            } else {
                spec.background
            };
            preset_grid = preset_grid.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-terminal-palette-{}",
                        preset.slug()
                    )))
                    .w(px(PALETTE_PRESET_CARD_WIDTH_PX))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_2()
                    .py_1p5()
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
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    ansi_palette_preset: Some(preset),
                                    ..Default::default()
                                },
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(PALETTE_PRESET_STRIP_HEIGHT_PX))
                            .rounded_sm()
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .flex()
                            .flex_row()
                            .child(div().flex_1().h_full().bg(rgb(preview_bg)))
                            .child(div().flex_1().h_full().bg(rgb(spec.ansi[1])))
                            .child(div().flex_1().h_full().bg(rgb(spec.ansi[2])))
                            .child(div().flex_1().h_full().bg(rgb(spec.ansi[4])))
                            .child(div().flex_1().h_full().bg(rgb(spec.ansi[5]))),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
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
                            .child(preset.label()),
                    ),
            );
        }

        let mut ansi_row_std = div().w_full().min_w_0().flex().items_center().gap_1();
        let mut ansi_row_bright = div().w_full().min_w_0().flex().items_center().gap_1();
        let active_ansi_editor =
            self.terminal_tab
                .color_editor
                .as_ref()
                .and_then(|editor| match editor.target {
                    TerminalColorHexTarget::AnsiSlot(slot) => Some((slot, editor)),
                    _ => None,
                });

        for (slot, &slot_name) in ANSI_SLOT_NAMES.iter().enumerate() {
            let resolved_rgb = vt.ansi_palette[slot];
            let override_rgb = term.ansi_palette_overrides[slot];
            let is_overridden = override_rgb.is_some();
            let is_editing =
                active_ansi_editor.is_some_and(|(editing_slot, _)| editing_slot == slot);
            let tooltip_text = if is_overridden {
                format!(
                    "ANSI {slot} ({slot_name}) · {} (override · click to edit)",
                    format_hex_rgb_color(resolved_rgb)
                )
            } else {
                format!(
                    "ANSI {slot} ({slot_name}) · {} (click to override)",
                    format_hex_rgb_color(resolved_rgb)
                )
            };
            let tile = div()
                .id(SharedString::from(format!("settings-terminal-ansi-{slot}")))
                .flex_1()
                .min_w_0()
                .h(px(ANSI_SWATCH_TILE_HEIGHT_PX))
                .rounded_sm()
                .cursor_pointer()
                .bg(rgb(resolved_rgb))
                .border_2()
                .border_color(if is_editing {
                    rgb(colors.border_accent)
                } else if is_overridden {
                    rgb(colors.status_attention)
                } else {
                    rgb(colors.border_subtle)
                })
                .hover(|style| style.border_color(rgb(colors.text_primary)))
                .tooltip(simple_tooltip_builder(tooltip_text, colors))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.clear_all_inline_editors();
                        view.terminal_tab.color_editor = Some(TerminalColorHexEditor::new(
                            TerminalColorHexTarget::AnsiSlot(slot),
                            override_rgb.or(Some(resolved_rgb)),
                        ));
                        view.focus_handle.focus(window);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(crate::theme::contrasting_foreground_for_bg(
                            resolved_rgb,
                        )))
                        .child(format!("{slot}")),
                );
            if slot < 8 {
                ansi_row_std = ansi_row_std.child(tile);
            } else {
                ansi_row_bright = ansi_row_bright.child(tile);
            }
        }

        let ansi_inline_editor = active_ansi_editor.map(|(slot, editor)| {
            let display_text = if editor.buffer.is_empty() {
                "#RRGGBB".to_string()
            } else {
                editor.buffer.clone()
            };
            let editor_err = editor.error.clone();
            div()
                .w_full()
                .min_w_0()
                .p_2()
                .rounded_md()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_accent))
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
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(TerminalColorHexTarget::AnsiSlot(slot).label()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(SETTINGS_TOAST_HEX_INPUT_WIDTH_PX))
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(colors.bg_surface))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .text_xs()
                                        .text_color(if editor.buffer.is_empty() {
                                            rgb(colors.text_muted)
                                        } else {
                                            rgb(colors.text_primary)
                                        })
                                        .child(display_text),
                                )
                                .child(
                                    div()
                                        .id("settings-terminal-ansi-editor-apply")
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(colors.accent_primary))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _window, cx| {
                                                cx.stop_propagation();
                                                view.submit_terminal_color_editor(cx);
                                            }),
                                        )
                                        .child("Apply"),
                                )
                                .child(
                                    div()
                                        .id("settings-terminal-ansi-editor-clear")
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(colors.bg_surface))
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .text_xs()
                                        .text_color(rgb(colors.text_secondary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |view, _, _window, cx| {
                                                cx.stop_propagation();
                                                let _ = view.apply_terminal_update(
                                                    TerminalColorHexTarget::AnsiSlot(slot)
                                                        .to_update(None),
                                                    cx,
                                                );
                                                view.terminal_tab.color_editor = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child("Clear"),
                                )
                                .child(
                                    div()
                                        .id("settings-terminal-ansi-editor-cancel")
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(colors.bg_surface))
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .text_xs()
                                        .text_color(rgb(colors.text_muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _window, cx| {
                                                cx.stop_propagation();
                                                view.terminal_tab.color_editor = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child("×"),
                                ),
                        ),
                )
                .when_some(editor_err, |el, err_msg| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.status_error))
                            .child(err_msg),
                    )
                })
        });

        let bold_is_bright = term.bold_is_bright;
        let min_contrast_tenths = term.minimum_contrast_tenths;
        let contrast_stepper = render_stepper_with_reset(
            "settings-terminal-contrast-decrease",
            "settings-terminal-contrast-increase",
            "settings-terminal-contrast-reset",
            format_minimum_contrast_label(min_contrast_tenths),
            SETTINGS_WIDE_READOUT_WIDTH_PX,
            min_contrast_tenths > MINIMUM_CONTRAST_STEPS_TENTHS[0],
            min_contrast_tenths
                < MINIMUM_CONTRAST_STEPS_TENTHS[MINIMUM_CONTRAST_STEPS_TENTHS.len() - 1],
            min_contrast_tenths != DEFAULT_MINIMUM_CONTRAST_TENTHS,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = step_minimum_contrast_tenths(min_contrast_tenths, -1);
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        minimum_contrast_tenths: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = step_minimum_contrast_tenths(min_contrast_tenths, 1);
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        minimum_contrast_tenths: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        minimum_contrast_tenths: Some(DEFAULT_MINIMUM_CONTRAST_TENTHS),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        let pad_x = term.padding_x_px;
        let pad_x_stepper = render_stepper_with_reset(
            "settings-terminal-padding-x-decrease",
            "settings-terminal-padding-x-increase",
            "settings-terminal-padding-x-reset",
            format!("{pad_x} px"),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            pad_x > MIN_TERMINAL_PADDING_PX,
            pad_x < MAX_TERMINAL_PADDING_PX,
            pad_x != DEFAULT_TERMINAL_PADDING_X_PX,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next =
                    clamp_terminal_padding_px(pad_x.saturating_sub(TERMINAL_PADDING_STEP_PX));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_x_px: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next =
                    clamp_terminal_padding_px(pad_x.saturating_add(TERMINAL_PADDING_STEP_PX));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_x_px: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_x_px: Some(DEFAULT_TERMINAL_PADDING_X_PX),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        let pad_y = term.padding_y_px;
        let pad_y_stepper = render_stepper_with_reset(
            "settings-terminal-padding-y-decrease",
            "settings-terminal-padding-y-increase",
            "settings-terminal-padding-y-reset",
            format!("{pad_y} px"),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            pad_y > MIN_TERMINAL_PADDING_PX,
            pad_y < MAX_TERMINAL_PADDING_PX,
            pad_y != DEFAULT_TERMINAL_PADDING_Y_PX,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next =
                    clamp_terminal_padding_px(pad_y.saturating_sub(TERMINAL_PADDING_STEP_PX));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_y_px: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next =
                    clamp_terminal_padding_px(pad_y.saturating_add(TERMINAL_PADDING_STEP_PX));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_y_px: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        padding_y_px: Some(DEFAULT_TERMINAL_PADDING_Y_PX),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("COLORS & SPACING", colors))
            .child(
                settings_card(colors)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(settings_row_label_column(
                                "ANSI-16 Color Scheme",
                                "Built-in Ghostty-compatible terminal palettes",
                                colors.text_primary,
                                colors,
                            ))
                            .child(preset_grid),
                    )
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
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(settings_row_label_column(
                                        "ANSI-16 Palette Swatches",
                                        "Click any swatch (0–15) to override its #RRGGBB color",
                                        colors.text_primary,
                                        colors,
                                    ))
                                    .when(override_count > 0, |el| {
                                        el.child(
                                            div()
                                                .id("settings-terminal-clear-ansi-overrides")
                                                .flex_shrink_0()
                                                .whitespace_nowrap()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .bg(rgb(colors.bg_window))
                                                .border_1()
                                                .border_color(rgb(colors.border_accent))
                                                .hover(|style| {
                                                    style.bg(rgb(colors.bg_surface_hover))
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(colors.text_primary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|view, _, _window, cx| {
                                                        cx.stop_propagation();
                                                        let _ = view.apply_terminal_update(
                                                            TerminalSettingsUpdate {
                                                                clear_ansi_palette_overrides: true,
                                                                ..Default::default()
                                                            },
                                                            cx,
                                                        );
                                                        view.terminal_tab.color_editor = None;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(format!(
                                                    "Clear Overrides ({override_count})"
                                                )),
                                        )
                                    }),
                            )
                            .child(ansi_row_std)
                            .child(ansi_row_bright)
                            .when_some(ansi_inline_editor, |el, editor_bar| el.child(editor_bar)),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::Background,
                        "Background Color",
                        "Override terminal canvas background (#RRGGBB)",
                        term.background_color,
                        vt.default_bg,
                        colors,
                        cx,
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::Foreground,
                        "Foreground Color",
                        "Override default terminal text color (#RRGGBB)",
                        term.foreground_color,
                        vt.default_fg,
                        colors,
                        cx,
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::SelectionBackground,
                        "Selection Background",
                        "Highlight fill behind selected terminal text",
                        term.selection_background,
                        vt.selection_background,
                        colors,
                        cx,
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(self.render_color_override_row(
                        TerminalColorHexTarget::SelectionForeground,
                        "Selection Foreground",
                        "Text color inside highlighted terminal selections",
                        term.selection_foreground,
                        vt.selection_foreground.unwrap_or(vt.default_fg),
                        colors,
                        cx,
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-terminal-bold-is-bright",
                        "Bold is Bright",
                        "Promote bold ANSI colors 0–7 to bright variants 8–15",
                        bold_is_bright,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    bold_is_bright: Some(!bold_is_bright),
                                    ..Default::default()
                                },
                                cx,
                            );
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
                                "Minimum Contrast",
                                "Enforce WCAG foreground-to-background contrast ratio",
                                colors.text_primary,
                                colors,
                            ))
                            .child(contrast_stepper),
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
                                "Horizontal Padding",
                                "Left and right terminal inner margin (0–48 px)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(pad_x_stepper),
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
                                "Vertical Padding",
                                "Top and bottom terminal inner margin (0–48 px)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(pad_y_stepper),
                    ),
            )
    }

    /// Renders Card 4 (`BEHAVIOR & INPUT`): scrollback presets, mouse scroll multiplier, copy-on-select, Option-as-Alt, hide-mouse-while-typing, and OSC 52 policy.
    fn render_behavior_and_input_card(
        &self,
        snapshot: &SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let term = &snapshot.terminal;

        let mut scrollback_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for (label, bytes) in SCROLLBACK_PRESETS {
            let is_selected = term.scrollback_limit_bytes == bytes;
            scrollback_buttons = scrollback_buttons.child(render_segment_button(
                SharedString::from(format!(
                    "settings-terminal-scrollback-{}",
                    label.to_ascii_lowercase().replace(' ', "-")
                )),
                label,
                is_selected,
                colors,
                cx.listener(move |view, _, _window, cx| {
                    cx.stop_propagation();
                    let _ = view.apply_terminal_update(
                        TerminalSettingsUpdate {
                            scrollback_limit_bytes: Some(bytes),
                            ..Default::default()
                        },
                        cx,
                    );
                }),
            ));
        }

        let scroll_mult = term.mouse_scroll_multiplier;
        let scroll_mult_stepper = render_stepper_with_reset(
            "settings-terminal-scroll-mult-decrease",
            "settings-terminal-scroll-mult-increase",
            "settings-terminal-scroll-mult-reset",
            format!("{scroll_mult}×"),
            SETTINGS_FONT_SIZE_READOUT_WIDTH_PX,
            scroll_mult > MIN_MOUSE_SCROLL_MULTIPLIER,
            scroll_mult < MAX_MOUSE_SCROLL_MULTIPLIER,
            scroll_mult != DEFAULT_MOUSE_SCROLL_MULTIPLIER,
            colors,
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_mouse_scroll_multiplier(scroll_mult.saturating_sub(1));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        mouse_scroll_multiplier: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(move |view, _, _window, cx| {
                cx.stop_propagation();
                let next = clamp_mouse_scroll_multiplier(scroll_mult.saturating_add(1));
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        mouse_scroll_multiplier: Some(next),
                        ..Default::default()
                    },
                    cx,
                );
            }),
            cx.listener(|view, _, _window, cx| {
                cx.stop_propagation();
                let _ = view.apply_terminal_update(
                    TerminalSettingsUpdate {
                        mouse_scroll_multiplier: Some(DEFAULT_MOUSE_SCROLL_MULTIPLIER),
                        ..Default::default()
                    },
                    cx,
                );
            }),
        );

        let mut osc52_buttons = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for policy in TerminalClipboardWritePolicy::ALL {
            let is_selected = term.clipboard_write_policy == policy;
            osc52_buttons = osc52_buttons.child(render_segment_button(
                SharedString::from(format!("settings-terminal-osc52-{}", policy.slug())),
                policy.label(),
                is_selected,
                colors,
                cx.listener(move |view, _, _window, cx| {
                    cx.stop_propagation();
                    let _ = view.apply_terminal_update(
                        TerminalSettingsUpdate {
                            clipboard_write_policy: Some(policy),
                            ..Default::default()
                        },
                        cx,
                    );
                }),
            ));
        }

        let copy_on_select = term.copy_on_select;
        let option_as_alt = term.macos_option_as_alt;
        let hide_mouse = term.mouse_hide_while_typing;

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("BEHAVIOR & INPUT", colors))
            .child(
                settings_card(colors)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(settings_row_label_column(
                                "Scrollback Limit",
                                "Per-terminal memory cap for scrollback history",
                                colors.text_primary,
                                colors,
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_start()
                                    .child(scrollback_buttons),
                            ),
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
                                "Mouse Scroll Multiplier",
                                "Lines scrolled per wheel notch (1×–10×)",
                                colors.text_primary,
                                colors,
                            ))
                            .child(scroll_mult_stepper),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-terminal-copy-on-select",
                        "Copy on Select",
                        "Automatically copy highlighted terminal text to the macOS clipboard",
                        copy_on_select,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    copy_on_select: Some(!copy_on_select),
                                    ..Default::default()
                                },
                                cx,
                            );
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-terminal-option-as-alt",
                        "macOS Option as Alt",
                        "Send Meta/ESC chords instead of composed Option characters",
                        option_as_alt,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    macos_option_as_alt: Some(!option_as_alt),
                                    ..Default::default()
                                },
                                cx,
                            );
                        }),
                    ))
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_notification_toggle_row(
                        "settings-terminal-mouse-hide-while-typing",
                        "Hide Mouse While Typing",
                        "Hide the pointer over active terminals until the mouse moves",
                        hide_mouse,
                        colors,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            let _ = view.apply_terminal_update(
                                TerminalSettingsUpdate {
                                    mouse_hide_while_typing: Some(!hide_mouse),
                                    ..Default::default()
                                },
                                cx,
                            );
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
                                "OSC 52 Clipboard Write",
                                "Control whether terminal apps may copy via OSC 52 escapes",
                                colors.text_primary,
                                colors,
                            ))
                            .child(osc52_buttons),
                    ),
            )
    }

    /// Renders a consistent single-line surface/cursor color override row with live swatch, clickable `#RRGGBB` input, Apply, and Default reset.
    #[allow(clippy::too_many_arguments)]
    fn render_color_override_row(
        &self,
        target: TerminalColorHexTarget,
        title: &'static str,
        subtitle: &'static str,
        current_override: Option<u32>,
        effective_rgb: u32,
        colors: owo_mux_core::ThemeColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_editor = self
            .terminal_tab
            .color_editor
            .as_ref()
            .filter(|editor| editor.target == target);
        let is_editing = active_editor.is_some();
        let hex_display = match active_editor {
            Some(editor) if editor.buffer.is_empty() => "#RRGGBB".to_string(),
            Some(editor) => editor.buffer.clone(),
            None => current_override
                .map(format_hex_rgb_color)
                .unwrap_or_else(|| "Default".to_string()),
        };
        let editor_error = active_editor.and_then(|editor| editor.error.clone());
        let slug = target.slug();

        div()
            .w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(settings_row_label_column(
                        title,
                        subtitle,
                        colors.text_primary,
                        colors,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(SURFACE_COLOR_SWATCH_PX))
                                    .rounded_sm()
                                    .bg(rgb(effective_rgb))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "settings-terminal-color-input-{slug}"
                                    )))
                                    .flex_shrink_0()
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
                                    .hover(|style| style.border_color(rgb(colors.border_accent)))
                                    .tooltip(simple_tooltip_builder(
                                        "Click to enter #RRGGBB hex (Enter to apply, empty to reset to default)",
                                        colors,
                                    ))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |view, _, window, cx| {
                                            cx.stop_propagation();
                                            view.clear_all_inline_editors();
                                            view.terminal_tab.color_editor = Some(
                                                TerminalColorHexEditor::new(
                                                    target,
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
                                                if is_editing || current_override.is_some() {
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
                                            "settings-terminal-color-apply-{slug}"
                                        )))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(colors.accent_primary))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _window, cx| {
                                                cx.stop_propagation();
                                                view.submit_terminal_color_editor(cx);
                                            }),
                                        )
                                        .child("Apply"),
                                )
                            })
                            .when(!is_editing && current_override.is_some(), |el| {
                                el.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "settings-terminal-color-reset-{slug}"
                                        )))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(colors.bg_window))
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .text_xs()
                                        .text_color(rgb(colors.text_secondary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |view, _, _window, cx| {
                                                cx.stop_propagation();
                                                let _ = view.apply_terminal_update(
                                                    target.to_update(None),
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Default"),
                                )
                            }),
                    ),
            )
            .when_some(editor_error, |el, err_msg| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(colors.status_error))
                        .child(err_msg),
                )
            })
    }
}

/// Renders the pinned ~112 px live mini terminal preview card reflecting every `TerminalSettings` property immediately.
fn render_live_terminal_preview_card(
    settings: &TerminalSettings,
    colors: owo_mux_core::ThemeColors,
) -> impl IntoElement {
    let vt = settings.to_vt_config(&colors);
    let render_cfg = TerminalRenderConfig::from_terminal_settings(settings, true);
    let preview_font = Font {
        family: render_cfg.effective_font_family(),
        features: render_cfg.gpui_font_features(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    };

    let bg = vt.default_bg;
    let fg =
        resolve_preview_text_color(vt.default_fg, bg, vt.default_fg, vt.minimum_contrast_tenths);
    let green_bold = resolve_preview_ansi_color(&vt, 2, true);
    let blue_bold = resolve_preview_ansi_color(&vt, 4, true);
    let magenta = resolve_preview_ansi_color(&vt, 5, false);
    let yellow_bold = resolve_preview_ansi_color(&vt, 3, true);
    let red_bold = resolve_preview_ansi_color(&vt, 1, true);
    let cyan = resolve_preview_ansi_color(&vt, 6, false);
    let cyan_bold = resolve_preview_ansi_color(&vt, 6, true);
    let bright_black = resolve_preview_ansi_color(&vt, 8, false);
    let green = resolve_preview_ansi_color(&vt, 2, false);
    let blue = resolve_preview_ansi_color(&vt, 4, false);
    let yellow = resolve_preview_ansi_color(&vt, 3, false);
    let red = resolve_preview_ansi_color(&vt, 1, false);

    let sel_bg = vt.selection_background;
    let sel_fg = resolve_preview_text_color(
        vt.selection_foreground.unwrap_or(vt.default_fg),
        sel_bg,
        vt.default_fg,
        vt.minimum_contrast_tenths,
    );

    let cursor_rgb = vt.cursor_color.unwrap_or(colors.terminal_cursor);
    let cursor_rgba = cursor_rgba_with_opacity(cursor_rgb, settings.cursor_opacity_percent);
    let cursor_block_fg = vt.cursor_text_color.unwrap_or_else(|| {
        if settings.cursor_opacity_percent >= 55 {
            crate::theme::contrasting_foreground_for_bg(cursor_rgb)
        } else {
            fg
        }
    });
    let line_height_px = settings.effective_line_height_px();
    let font_size_px = f32::from(settings.font_size_px);

    let cursor_cell = match settings.cursor_style {
        TerminalCursorStyle::Block => div()
            .flex_shrink_0()
            .bg(rgba(cursor_rgba))
            .text_color(rgb(cursor_block_fg))
            .child("s"),
        TerminalCursorStyle::Bar => div()
            .flex_shrink_0()
            .border_l_2()
            .border_color(rgba(cursor_rgba))
            .text_color(rgb(fg))
            .child("s"),
        TerminalCursorStyle::Underline => div()
            .flex_shrink_0()
            .border_b_2()
            .border_color(rgba(cursor_rgba))
            .text_color(rgb(fg))
            .child("s"),
        TerminalCursorStyle::BlockHollow => div()
            .flex_shrink_0()
            .border_1()
            .border_color(rgba(cursor_rgba))
            .text_color(rgb(fg))
            .child("s"),
    };

    div()
        .id("settings-terminal-live-preview")
        .w_full()
        .min_w_0()
        .h(px(TERMINAL_PREVIEW_HEIGHT_PX))
        .rounded_lg()
        .overflow_hidden()
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(bg))
        .px(px(f32::from(settings.padding_x_px)))
        .py(px(f32::from(settings.padding_y_px)))
        .font(preview_font)
        .text_size(px(font_size_px))
        .line_height(px(line_height_px))
        .text_color(rgb(fg))
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(green_bold))
                        .child("owo@mac"),
                )
                .child(div().child(" "))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(blue_bold))
                        .child("~/owo-mux"),
                )
                .child(div().child(" "))
                .child(div().text_color(rgb(magenta)).child("(main)"))
                .child(div().child(" $ cargo test")),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(green_bold))
                        .child("ok"),
                )
                .child(div().child(" 42 passed · "))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(yellow_bold))
                        .child("warn"),
                )
                .child(div().text_color(rgb(cyan)).child(" 1 skipped"))
                .child(div().child(" · "))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(red_bold))
                        .child("err"),
                )
                .child(div().child(" 0")),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .child(div().text_color(rgb(magenta)).child("fn"))
                .child(div().child(" "))
                .child(div().text_color(rgb(blue)).child("sync"))
                .child(div().child("(a) "))
                .child(div().text_color(rgb(cyan)).child("->"))
                .child(div().child(" Result "))
                .child(div().text_color(rgb(yellow)).child("=>"))
                .child(div().child(" x "))
                .child(div().text_color(rgb(red)).child("!=="))
                .child(div().child(" "))
                .child(div().text_color(rgb(green)).child("0")),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .child(div().child("select "))
                .child(
                    div()
                        .px_1()
                        .bg(rgb(sel_bg))
                        .text_color(rgb(sel_fg))
                        .child("highlighted selection"),
                )
                .child(div().text_color(rgb(bright_black)).child(" #ansi")),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(cyan_bold))
                        .child("❯ "),
                )
                .child(div().child("git statu"))
                .child(cursor_cell),
        )
}

/// Renders one compact segmented button (`rounded_sm`, `flex_shrink_0`, never `rounded_full` or `truncate`).
fn render_segment_button(
    id: SharedString,
    label: &'static str,
    selected: bool,
    colors: owo_mux_core::ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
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
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}

/// Renders a consistent `−` / `{value}` / `+` / `Reset` numeric stepper with `.flex_shrink_0()`.
#[allow(clippy::too_many_arguments)]
fn render_stepper_with_reset(
    dec_id: &'static str,
    inc_id: &'static str,
    reset_id: &'static str,
    readout: String,
    readout_width_px: f32,
    can_decrease: bool,
    can_increase: bool,
    can_reset: bool,
    colors: owo_mux_core::ThemeColors,
    on_decrease: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    on_increase: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    on_reset: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_shrink_0()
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
                        .id(dec_id)
                        .flex_shrink_0()
                        .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_decrease {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_muted)
                        })
                        .when(can_decrease, |el| {
                            el.cursor_pointer()
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .on_mouse_down(MouseButton::Left, on_decrease)
                        })
                        .child("−"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(readout_width_px))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(readout),
                )
                .child(
                    div()
                        .id(inc_id)
                        .flex_shrink_0()
                        .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_increase {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_muted)
                        })
                        .when(can_increase, |el| {
                            el.cursor_pointer()
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .on_mouse_down(MouseButton::Left, on_increase)
                        })
                        .child("+"),
                ),
        )
        .child(
            div()
                .id(reset_id)
                .flex_shrink_0()
                .whitespace_nowrap()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if can_reset {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(rgb(colors.bg_window))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_reset {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_muted)
                })
                .when(can_reset, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .on_mouse_down(MouseButton::Left, on_reset)
                })
                .child("Reset"),
        )
}
