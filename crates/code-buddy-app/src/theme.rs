use code_buddy_core::{TerminalRgb, ThemeColors};

/// Fixed Sidebar Panel width in logical pixels (264 px fits 32 px inline Buddy sprite, title, host badge, shortcut, and close button without cramping).
pub const SIDEBAR_WIDTH_PX: f32 = 264.0;
/// Fixed Panel header height in logical pixels shared by Sidebar and Tickets Panel headers (56 px matches macOS toolbar height).
pub const PANEL_HEADER_HEIGHT_PX: f32 = 56.0;
/// Fixed collapsible Right Tickets Panel width in logical pixels (fits issue titles without cramping center terminal).
pub const TICKETS_PANEL_WIDTH_PX: f32 = 296.0;
/// Default desktop window width in logical pixels (sized for 14-inch MacBook Pro displays).
pub const DEFAULT_WINDOW_WIDTH_PX: f32 = 1360.0;
/// Default desktop window height in logical pixels (sized for 14-inch MacBook Pro displays).
pub const DEFAULT_WINDOW_HEIGHT_PX: f32 = 860.0;
/// Outer diameter of color-coded live status rings inside the Sidebar Panel when inline Buddies are hidden (12 px aligns with `text_sm` row height).
pub const SIDEBAR_STATUS_RING_PX: f32 = 12.0;
/// Inner core dot diameter inside Sidebar live status rings (5 px leaves a 2 px border and visible gap inside the 12 px ring).
pub const SIDEBAR_STATUS_CORE_PX: f32 = 5.0;
/// Outer diameter of the compact pulsing status indicator badge anchored to each inline Sidebar Buddy sprite (9 px stays legible at 1x/2x without obscuring the 24x24 pet body).
pub const SIDEBAR_BUDDY_STATUS_DOT_PX: f32 = 9.0;
/// Full breathing cycle duration for pulsing `NeedsAttention` Sidebar status indicators (1.2 s reads as calm urgency without flickering).
pub const ATTENTION_PULSE_DURATION_MS: u64 = 1_200;
/// Lower opacity bound of pulsing `NeedsAttention` Sidebar status indicators (0.35 keeps the badge visible at the dim trough).
pub const ATTENTION_PULSE_MIN_OPACITY: f32 = 0.35;
/// Upper opacity bound of pulsing `NeedsAttention` Sidebar status indicators (1.0 reaches full contrast at the bright peak).
pub const ATTENTION_PULSE_MAX_OPACITY: f32 = 1.0;
/// Dimmed opacity applied to `Stopped` Sidebar status indicators (0.55 recedes finished Sessions without losing legibility).
pub const STOPPED_RING_OPACITY: f32 = 0.55;
/// Diameter of live status dots inside Keep Alive footer controls (7 px balances `text_xs` 12 px button labels).
pub const KEEP_ALIVE_STATUS_DOT_PX: f32 = 7.0;
/// Width of the right-click terminal Copy/Paste context menu in logical pixels (160 px fits "Copy ⌘C" / "Paste ⌘V" with comfortable padding).
pub const TERMINAL_CONTEXT_MENU_WIDTH_PX: f32 = 160.0;
/// Approximate height of the two-item terminal Copy/Paste context menu used for viewport edge clamping (two 28 px rows plus 16 px padding/border).
pub const TERMINAL_CONTEXT_MENU_HEIGHT_PX: f32 = 72.0;
/// Minimum margin from window edges when clamping floating terminal context menus (8 px keeps drop shadow visible).
pub const TERMINAL_CONTEXT_MENU_MARGIN_PX: f32 = 8.0;

/// High-contrast dark ink foreground used over bright terminal selection highlights (matches SlateLight `text_primary`).
const SELECTION_DARK_FG: TerminalRgb = TerminalRgb {
    r: 0x0F,
    g: 0x17,
    b: 0x2A,
};
/// High-contrast light ink foreground used over dark/saturated terminal selection highlights.
const SELECTION_LIGHT_FG: TerminalRgb = TerminalRgb {
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
/// Perceived luma midpoint (`0..=255`) separating light selection backgrounds from dark ones (ITU-R BT.601).
const SELECTION_BRIGHT_LUMA_THRESHOLD: u32 = 148;
/// ITU-R BT.601 red channel weight (0.299 scaled by 1000 for integer arithmetic).
const BT601_RED_WEIGHT: u32 = 299;
/// ITU-R BT.601 green channel weight (0.587 scaled by 1000 for integer arithmetic).
const BT601_GREEN_WEIGHT: u32 = 587;
/// ITU-R BT.601 blue channel weight (0.114 scaled by 1000 for integer arithmetic).
const BT601_BLUE_WEIGHT: u32 = 114;
/// Denominator scaling BT.601 channel weights back into the `0..=255` luma range.
const BT601_WEIGHT_DENOMINATOR: u32 = 1_000;

/// High-contrast background and foreground RGB pair used to paint selected terminal cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelectionColors {
    pub background: TerminalRgb,
    pub foreground: TerminalRgb,
}

/// Computes high-contrast background and foreground RGB colors for terminal text selection from `colors`.
pub const fn terminal_selection_colors(colors: ThemeColors) -> TerminalSelectionColors {
    let background = rgb_from_u32(colors.accent_primary);
    let luma = (BT601_RED_WEIGHT * (background.r as u32)
        + BT601_GREEN_WEIGHT * (background.g as u32)
        + BT601_BLUE_WEIGHT * (background.b as u32))
        / BT601_WEIGHT_DENOMINATOR;
    let foreground = if luma >= SELECTION_BRIGHT_LUMA_THRESHOLD {
        SELECTION_DARK_FG
    } else {
        SELECTION_LIGHT_FG
    };
    TerminalSelectionColors {
        background,
        foreground,
    }
}

const fn rgb_from_u32(packed: u32) -> TerminalRgb {
    TerminalRgb {
        r: ((packed >> 16) & 0xFF) as u8,
        g: ((packed >> 8) & 0xFF) as u8,
        b: (packed & 0xFF) as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use code_buddy_core::ThemePreset;

    fn relative_luminance(rgb: TerminalRgb) -> f64 {
        fn linear(channel: u8) -> f64 {
            let s = f64::from(channel) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }

    fn wcag_contrast_ratio(a: TerminalRgb, b: TerminalRgb) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn terminal_selection_colors_keep_legible_contrast_for_every_preset() {
        let presets = [
            ThemePreset::Midnight,
            ThemePreset::Nord,
            ThemePreset::Gruvbox,
            ThemePreset::Catppuccin,
            ThemePreset::SlateLight,
        ];
        for preset in presets {
            let colors = ThemeColors::from_preset(preset);
            let selection = terminal_selection_colors(colors);
            let ratio = wcag_contrast_ratio(selection.background, selection.foreground);
            assert!(
                ratio >= 3.5,
                "expected high-contrast selection colors for {preset:?}, got ratio {ratio:.2} (colors={selection:?})"
            );
        }
    }
}
