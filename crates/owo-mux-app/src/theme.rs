use owo_mux_core::{RightDrawerTab, SessionStatus, SidebarMode, TerminalRgb, ThemeColors};

/// Fixed Sidebar Panel width in logical pixels (Col 1 of the 3×3 Inset Canvas Grid: `268px`).
pub const SIDEBAR_WIDTH_PX: f32 = 268.0;
/// Fixed Condensed icon-only Sessions rail width in logical pixels (60 px centers 44 px Buddy tiles with 8 px horizontal breathing room).
pub const SIDEBAR_CONDENSED_WIDTH_PX: f32 = 60.0;
/// Fixed width/size in logical pixels of centered Session tiles and stacked footer controls inside the 60 px Condensed rail (44 px fits a 32×32 Retina sprite plus 2 px status border with 8 px side gutters).
pub const SIDEBAR_CONDENSED_TILE_SIZE_PX: f32 = 44.0;
/// Interactive right-edge rail width in logical pixels along the Left Sessions Sidebar for clicking to toggle `Expanded` ↔ `Condensed` (5 px provides a comfortable hit target without cramping Condensed tiles).
pub const SIDEBAR_EDGE_RAIL_WIDTH_PX: f32 = 5.0;
/// Frame interval in milliseconds for sidebar breathing animations (`20 fps` — smooth 2 s cycles with low CPU cost).
pub(crate) const BREATHING_FRAME_INTERVAL_MS: u64 = 50;
/// Full cosine inhale/exhale period in milliseconds for the bottom-left `⌘B` breathing outline when the Context Drawer is hidden.
pub(crate) const CMD_B_BREATH_PERIOD_MS: u64 = 2_400;
/// Maximum logical width in pixels of floating GPUI hover tooltips (240 px wraps descriptive copy into compact 1–2 line bubbles).
pub const TOOLTIP_MAX_WIDTH_PX: f32 = 240.0;
/// Font size in logical pixels for plain unbordered Sidebar Session status and inline telemetry text (11 px meets the ui-kit legibility floor).
pub const SIDEBAR_META_FONT_PX: f32 = 11.0;
/// Line height in logical pixels for plain unbordered Sidebar Session status and inline telemetry text (14 px gives 3 px vertical breathing room).
pub const SIDEBAR_META_LINE_HEIGHT_PX: f32 = 14.0;
/// Border width in logical pixels reserved around each inline Sidebar Buddy button so hover accent borders never shift or shrink the 32×32 Retina sprite.
pub const SIDEBAR_BUDDY_BORDER_PX: f32 = 1.0;
/// Fixed Panel header height in logical pixels shared by Row 1 Brand Card, Ambient Bar, and Right Drawer tiles (`56px`).
pub const PANEL_HEADER_HEIGHT_PX: f32 = 56.0;
/// Fixed height in logical pixels of the optional top-middle native ambient visualization bar (matches `PANEL_HEADER_HEIGHT_PX` so Row 1 cards share one 56 px band).
pub const AMBIENT_SLIVER_HEIGHT_PX: f32 = PANEL_HEADER_HEIGHT_PX;
/// Fixed height in logical pixels of the mirrored Row 2 sub-bars across Col 1, Col 2, and Col 3 (`40px`).
pub const ROW2_SUB_BAR_HEIGHT_PX: f32 = 40.0;
/// Outer canvas padding in logical pixels around the 3×3 Inset Canvas Grid (`8px`).
pub const INSET_CANVAS_PADDING_PX: f32 = 8.0;
/// Uniform gutter gap in logical pixels separating all 3×3 Inset Canvas Grid cards (`8px`).
pub const INSET_CANVAS_GAP_PX: f32 = 8.0;
/// Corner radius in logical pixels applied consistently to all Row 1 and Row 2 inset cards (`10px`).
pub const INSET_CARD_RADIUS_PX: f32 = 10.0;
/// Default collapsible Right Drawer width in logical pixels (Col 3 of the 3×3 Inset Canvas Grid: `304px`).
pub const TICKETS_PANEL_WIDTH_PX: f32 = 304.0;
/// Default collapsible Right Drawer width in logical pixels when showing Artifacts (matches `TICKETS_PANEL_WIDTH_PX` so switching tabs never jumps drawer width).
pub const ARTIFACT_PANEL_WIDTH_PX: f32 = TICKETS_PANEL_WIDTH_PX;
/// Minimum logical width in pixels for the resizable Right Drawer (240 px keeps tab switcher pills, ticket titles, and URL input legible).
pub const MIN_RIGHT_DRAWER_WIDTH_PX: f32 = 240.0;
/// Interactive grab-strip width in logical pixels on the left edge of the Right Drawer (6 px provides an easy col-resize hit target).
pub const RIGHT_DRAWER_DIVIDER_WIDTH_PX: f32 = 6.0;
/// Minimum logical width reserved for the center Terminal Panel when clamping the Right Drawer on narrow windows (320 px preserves ~37 monospace columns at 8 px/cell plus padding).
pub const MIN_TERMINAL_WIDTH_PX: f32 = 320.0;
/// Viewport width threshold in logical pixels below which an Expanded Sidebar auto-condenses when the Right Drawer is open (`268 + 320 + 240 = 828 px`).
pub const NARROW_VIEWPORT_AUTO_CONDENSE_PX: f32 =
    SIDEBAR_WIDTH_PX + MIN_TERMINAL_WIDTH_PX + MIN_RIGHT_DRAWER_WIDTH_PX;
/// Mouse click count threshold on the Right Drawer resize divider that resets the right drawer back to its default width (2 matches macOS standard double-click).
const RIGHT_DRAWER_RESET_CLICK_COUNT: usize = 2;
/// Default desktop window width in logical pixels (sized for 14-inch laptop displays).
pub const DEFAULT_WINDOW_WIDTH_PX: f32 = 1360.0;
/// Default desktop window height in logical pixels (sized for 14-inch laptop displays).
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
/// Width of the legacy right-click terminal Copy/Paste context menu used in clamping unit tests.
#[cfg(test)]
pub const TERMINAL_CONTEXT_MENU_WIDTH_PX: f32 = 160.0;
/// Approximate height of the two-item terminal Copy/Paste context menu used for viewport edge clamping (two 28 px rows plus 16 px padding/border).
pub const TERMINAL_CONTEXT_MENU_HEIGHT_PX: f32 = 72.0;
/// Width of the smart terminal right-click context menu in logical pixels (252 px fits "Copy Last Output" alongside "(requires OSC 133)" without wrapping).
pub const TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX: f32 = 252.0;
/// Logical height of one compact `py_1` + `text_xs` terminal context menu item row (18 px line box plus 8 px vertical padding).
pub const TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX: f32 = 26.0;
/// Logical height of one horizontal divider (`h_px` + `my_1`) separating context menu sections (1 px rule plus 8 px vertical margin).
pub const TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX: f32 = 9.0;
/// Vertical chrome height (`py_1` padding plus 1 px top/bottom border) around floating context menu items (8 px padding plus 2 px border).
pub const TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX: f32 = 10.0;
/// Width of the floating Left Sessions Sidebar right-click context menu in logical pixels (200 px fits "Create Session in Folder" and "New Folder with Session" without truncation).
pub const SIDEBAR_CONTEXT_MENU_WIDTH_PX: f32 = 200.0;
/// Approximate height of a three-item Sidebar Session context menu used in unit tests for viewport edge clamping.
#[cfg(test)]
pub const SIDEBAR_CONTEXT_MENU_HEIGHT_PX: f32 = 100.0;
/// Minimum margin from window edges when clamping floating terminal context menus (8 px keeps drop shadow visible).
pub const TERMINAL_CONTEXT_MENU_MARGIN_PX: f32 = 8.0;
/// Maximum logical width in pixels of the centered Cmd+K Command Palette modal card (620 px fits file paths + shortcuts without wrapping).
pub const COMMAND_PALETTE_MAX_WIDTH_PX: f32 = 620.0;
/// Maximum logical height in pixels of the centered Cmd+K Command Palette modal card (480 px shows ~9 ranked rows above the viewport midpoint).
pub const COMMAND_PALETTE_MAX_HEIGHT_PX: f32 = 480.0;
/// Top inset in logical pixels positioning the Command Palette card in Spotlight/Raycast upper-third focus.
pub const COMMAND_PALETTE_TOP_OFFSET_PX: f32 = 72.0;
/// Minimum horizontal viewport margin in pixels around the Command Palette card on narrow windows.
pub const COMMAND_PALETTE_EDGE_MARGIN_PX: f32 = 16.0;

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
/// Maximum sRGB 8-bit channel value as `f64` for normalized `[0.0, 1.0]` conversions.
const SRGB_CHANNEL_MAX: f64 = 255.0;
/// Linear segment cutoff in the IEC 61966-2-1 sRGB transfer function (WCAG 2.1).
const SRGB_LINEAR_THRESHOLD: f64 = 0.03928;
/// Inverse linear segment cutoff in the IEC 61966-2-1 sRGB transfer function.
const LINEAR_SRGB_THRESHOLD: f64 = 0.0031308;
/// Slope of the linear dark segment in the sRGB transfer function.
const SRGB_LINEAR_SLOPE: f64 = 12.92;
/// Offset constant in the sRGB power-curve transfer function.
const SRGB_GAMMA_OFFSET: f64 = 0.055;
/// Scale constant (`1.0 + SRGB_GAMMA_OFFSET`) in the sRGB power-curve transfer function.
const SRGB_GAMMA_SCALE: f64 = 1.055;
/// Gamma exponent of the sRGB transfer function.
const SRGB_GAMMA_EXPONENT: f64 = 2.4;
/// WCAG 2.1 linear-sRGB relative luminance weight for the red channel.
const WCAG_RED_WEIGHT: f64 = 0.2126;
/// WCAG 2.1 linear-sRGB relative luminance weight for the green channel.
const WCAG_GREEN_WEIGHT: f64 = 0.7152;
/// WCAG 2.1 linear-sRGB relative luminance weight for the blue channel.
const WCAG_BLUE_WEIGHT: f64 = 0.0722;
/// WCAG 2.1 luminance offset added to numerator and denominator when computing contrast ratios.
pub(crate) const WCAG_LUMINANCE_OFFSET: f64 = 0.05;

/// Maps a live `SessionStatus` to its plain lowercase subtitle label, omitting text for `NeedsAttention` (signaled via border/ring color) (`RULE-027`).
pub const fn session_status_label(status: SessionStatus) -> Option<&'static str> {
    match status {
        SessionStatus::Running => Some("working"),
        SessionStatus::NeedsAttention => None,
        SessionStatus::Stopped => Some("idle"),
        SessionStatus::Error => Some("error"),
    }
}

/// Returns the logical pixel width occupied by the Left Sessions Sidebar in `mode`.
pub const fn sidebar_width_px(mode: SidebarMode) -> f32 {
    match mode {
        SidebarMode::Expanded => SIDEBAR_WIDTH_PX,
        SidebarMode::Condensed => SIDEBAR_CONDENSED_WIDTH_PX,
    }
}

/// Resolves the effective `SidebarMode` for `viewport_width_px`, auto-condensing an `Expanded`
/// Sidebar when `viewport_width_px < NARROW_VIEWPORT_AUTO_CONDENSE_PX` (`824 px`) and the Right
/// Context Drawer is open so the drawer is not crushed before the sidebar condenses.
pub fn effective_sidebar_mode(
    requested: SidebarMode,
    viewport_width_px: f32,
    right_drawer_open: bool,
) -> SidebarMode {
    if right_drawer_open
        && requested == SidebarMode::Expanded
        && viewport_width_px.is_finite()
        && viewport_width_px > 0.0
        && viewport_width_px < NARROW_VIEWPORT_AUTO_CONDENSE_PX
    {
        SidebarMode::Condensed
    } else {
        requested
    }
}

/// Sanitizes a logical Sidebar width in pixels, returning `sidebar_width_px` when finite and `> 0.0`, or `0.0` otherwise (`RULE-027`).
pub fn sanitize_sidebar_width_px(sidebar_width_px: f32) -> f32 {
    if sidebar_width_px.is_finite() && sidebar_width_px > 0.0 {
        sidebar_width_px
    } else {
        0.0
    }
}

/// Returns the default logical width in pixels for a unified Right Drawer `tab`.
pub const fn default_right_drawer_width_px(tab: RightDrawerTab) -> f32 {
    match tab {
        RightDrawerTab::Tickets => TICKETS_PANEL_WIDTH_PX,
        RightDrawerTab::Artifact => ARTIFACT_PANEL_WIDTH_PX,
        RightDrawerTab::Transcripts => TICKETS_PANEL_WIDTH_PX,
    }
}

/// Clamps `desired_width_px` for the unified Right Drawer so neither the drawer (`MIN_RIGHT_DRAWER_WIDTH_PX`)
/// nor the center Terminal (`MIN_TERMINAL_WIDTH_PX`) is crushed below usable bounds.
///
/// Falls back to `default_right_drawer_width_px(fallback_tab)` when `desired_width_px` is non-finite.
/// Non-finite or negative `sidebar_width_px` values are treated as `0.0`.
/// On narrow windows where available space falls below `MIN_RIGHT_DRAWER_WIDTH_PX`, preserves `MIN_TERMINAL_WIDTH_PX`.
pub fn clamp_right_drawer_width_px(
    desired_width_px: f32,
    fallback_tab: RightDrawerTab,
    viewport_width_px: f32,
    sidebar_width_px: f32,
) -> f32 {
    let desired = if desired_width_px.is_finite() {
        desired_width_px
    } else {
        default_right_drawer_width_px(fallback_tab)
    };
    if !viewport_width_px.is_finite() || viewport_width_px <= 0.0 {
        return desired.max(MIN_RIGHT_DRAWER_WIDTH_PX);
    }
    let sidebar_span = sanitize_sidebar_width_px(sidebar_width_px);
    let max_drawer = (viewport_width_px - sidebar_span - MIN_TERMINAL_WIDTH_PX).max(0.0);
    let min_drawer = MIN_RIGHT_DRAWER_WIDTH_PX.min(max_drawer);
    desired.clamp(min_drawer, max_drawer)
}

/// Outcome of a left mouse-down interaction on the Right Drawer vertical resize divider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDividerMouseDownOutcome {
    /// Started an interactive horizontal resize drag anchored to the current drawer width.
    StartedDrag,
    /// Double-click reset the right drawer back to its default width.
    ResetToDefault,
    /// Pointer coordinate was non-finite so no drag started and any stale drag was cleared.
    Ignored,
}

/// Captured pointer anchor while dragging the Right Drawer left-edge resize handle.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ActiveRightPanelDrag {
    /// Horizontal window coordinate in logical pixels where the drag started.
    start_pointer_x_px: f32,
    /// Clamped logical drawer width in pixels at drag start.
    start_width_px: f32,
}

/// Pure state model managing the unified user-resized right-drawer width and active pointer drags.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RightPanelResizeState {
    /// Shared user-dragged right-drawer width override across `Tickets` and `Artifact`, or `None` for the default width (`TICKETS_PANEL_WIDTH_PX`).
    width_override_px: Option<f32>,
    /// Active drag anchor while the user holds the left mouse button on the resize divider.
    active_drag: Option<ActiveRightPanelDrag>,
}

impl RightPanelResizeState {
    /// Creates a resize state with the default right-drawer width and no active drag session.
    pub const fn new() -> Self {
        Self {
            width_override_px: None,
            active_drag: None,
        }
    }

    /// Returns whether the user is currently dragging the Right Drawer resize divider.
    pub const fn is_dragging(&self) -> bool {
        self.active_drag.is_some()
    }

    /// Computes the clamped logical unified right-drawer width within `viewport_width_px`.
    ///
    /// Clamps on read without mutating the remembered override so shrinking and re-expanding the
    /// window restores the user's chosen split-screen width automatically across both tabs.
    pub fn resolved_width_px(
        &self,
        tab: RightDrawerTab,
        viewport_width_px: f32,
        sidebar_width_px: f32,
    ) -> f32 {
        let desired = self
            .width_override_px
            .unwrap_or_else(|| default_right_drawer_width_px(tab));
        clamp_right_drawer_width_px(desired, tab, viewport_width_px, sidebar_width_px)
    }

    /// Handles a left mouse-down on the resize divider: double-clicks reset the unified right-drawer
    /// width to default (`TICKETS_PANEL_WIDTH_PX`); single clicks with a finite coordinate begin
    /// dragging from the rendered clamped width.
    pub fn handle_divider_mouse_down(
        &mut self,
        tab: RightDrawerTab,
        pointer_x_px: f32,
        click_count: usize,
        viewport_width_px: f32,
        sidebar_width_px: f32,
    ) -> ResizeDividerMouseDownOutcome {
        if click_count >= RIGHT_DRAWER_RESET_CLICK_COUNT {
            self.active_drag = None;
            self.width_override_px = None;
            return ResizeDividerMouseDownOutcome::ResetToDefault;
        }
        if !pointer_x_px.is_finite() {
            self.active_drag = None;
            return ResizeDividerMouseDownOutcome::Ignored;
        }
        let start_width_px = self.resolved_width_px(tab, viewport_width_px, sidebar_width_px);
        self.active_drag = Some(ActiveRightPanelDrag {
            start_pointer_x_px: pointer_x_px,
            start_width_px,
        });
        ResizeDividerMouseDownOutcome::StartedDrag
    }

    /// Updates the unified right-drawer width override from `pointer_x_px`, returning `true` if
    /// layout or drag-highlight state changed and requires a repaint.
    ///
    /// Preserves any remembered wider override when the viewport is degenerate or a move stays
    /// pinned at the same clamped width.
    pub fn handle_mouse_move(
        &mut self,
        pointer_x_px: f32,
        is_dragging: bool,
        viewport_width_px: f32,
        sidebar_width_px: f32,
    ) -> bool {
        let Some(drag) = self.active_drag else {
            return false;
        };
        if !is_dragging {
            self.active_drag = None;
            return true;
        }
        if !pointer_x_px.is_finite() || !viewport_width_px.is_finite() || viewport_width_px <= 0.0 {
            return false;
        }
        let previous_effective =
            self.resolved_width_px(RightDrawerTab::Tickets, viewport_width_px, sidebar_width_px);
        let delta_px = drag.start_pointer_x_px - pointer_x_px;
        let next_width_px = clamp_right_drawer_width_px(
            drag.start_width_px + delta_px,
            RightDrawerTab::Tickets,
            viewport_width_px,
            sidebar_width_px,
        );
        let changed = (next_width_px - previous_effective).abs() > 0.0;
        if changed {
            self.width_override_px = Some(next_width_px);
        }
        changed
    }

    /// Ends any active drag session, returning `true` if a drag was in progress.
    pub fn end_drag(&mut self) -> bool {
        self.active_drag.take().is_some()
    }

    /// Clears the remembered right-drawer width override and ends any active drag.
    pub fn reset_all(&mut self) {
        *self = Self::new();
    }
}

/// High-contrast background and foreground RGB pair used to paint selected terminal cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelectionColors {
    pub background: TerminalRgb,
    pub foreground: TerminalRgb,
}

/// Computes integer BT.601 perceived luma (`0..=255`) for an RGB color (`RULE-027`).
pub const fn bt601_luma(color: TerminalRgb) -> u32 {
    (BT601_RED_WEIGHT * (color.r as u32)
        + BT601_GREEN_WEIGHT * (color.g as u32)
        + BT601_BLUE_WEIGHT * (color.b as u32))
        / BT601_WEIGHT_DENOMINATOR
}

/// Returns `true` when `color` is a light surface/fill (`bt601_luma >= SELECTION_BRIGHT_LUMA_THRESHOLD`).
pub const fn is_light_rgb(color: TerminalRgb) -> bool {
    bt601_luma(color) >= SELECTION_BRIGHT_LUMA_THRESHOLD
}

/// Converts an 8-bit sRGB channel into linear light (`0.0..=1.0`) per WCAG 2.1 (`RULE-027`).
pub(crate) fn srgb_channel_to_linear(channel: u8) -> f64 {
    let s = f64::from(channel) / SRGB_CHANNEL_MAX;
    if s <= SRGB_LINEAR_THRESHOLD {
        s / SRGB_LINEAR_SLOPE
    } else {
        ((s + SRGB_GAMMA_OFFSET) / SRGB_GAMMA_SCALE).powf(SRGB_GAMMA_EXPONENT)
    }
}

/// Encodes a linear-light channel (`0.0..=1.0`) back into a clamped 8-bit sRGB channel rounding down (`RULE-027`).
pub(crate) fn linear_to_srgb_channel(linear: f64) -> u8 {
    let clamped = linear.clamp(0.0, 1.0);
    let encoded = if clamped <= LINEAR_SRGB_THRESHOLD {
        clamped * SRGB_LINEAR_SLOPE
    } else {
        SRGB_GAMMA_SCALE * clamped.powf(1.0 / SRGB_GAMMA_EXPONENT) - SRGB_GAMMA_OFFSET
    };
    (encoded * SRGB_CHANNEL_MAX)
        .floor()
        .clamp(0.0, SRGB_CHANNEL_MAX) as u8
}

/// Encodes a linear-light channel (`0.0..=1.0`) back into a clamped 8-bit sRGB channel rounding up (`RULE-027`).
pub(crate) fn linear_to_srgb_channel_ceil(linear: f64) -> u8 {
    let clamped = linear.clamp(0.0, 1.0);
    let encoded = if clamped <= LINEAR_SRGB_THRESHOLD {
        clamped * SRGB_LINEAR_SLOPE
    } else {
        SRGB_GAMMA_SCALE * clamped.powf(1.0 / SRGB_GAMMA_EXPONENT) - SRGB_GAMMA_OFFSET
    };
    (encoded * SRGB_CHANNEL_MAX)
        .ceil()
        .clamp(0.0, SRGB_CHANNEL_MAX) as u8
}

/// Computes WCAG 2.1 sRGB relative luminance (`0.0..=1.0`) for `color` (`RULE-027`).
pub(crate) fn relative_luminance(color: TerminalRgb) -> f64 {
    WCAG_RED_WEIGHT * srgb_channel_to_linear(color.r)
        + WCAG_GREEN_WEIGHT * srgb_channel_to_linear(color.g)
        + WCAG_BLUE_WEIGHT * srgb_channel_to_linear(color.b)
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two RGB colors (`RULE-027`).
pub(crate) fn wcag_contrast_ratio(a: TerminalRgb, b: TerminalRgb) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + WCAG_LUMINANCE_OFFSET) / (darker + WCAG_LUMINANCE_OFFSET)
}

/// Returns whichever of `SELECTION_DARK_FG` (`#0F172A`) or `SELECTION_LIGHT_FG` (`#FFFFFF`) maximizes WCAG contrast against `bg_rgb` (`RULE-027`).
pub fn contrasting_foreground_for_bg(bg_rgb: u32) -> u32 {
    let bg = rgb_from_u32(bg_rgb);
    if wcag_contrast_ratio(bg, SELECTION_DARK_FG) >= wcag_contrast_ratio(bg, SELECTION_LIGHT_FG) {
        SELECTION_DARK_FG.to_u32()
    } else {
        SELECTION_LIGHT_FG.to_u32()
    }
}

/// Minimum WCAG AA contrast ratio required for normal-size accent text (`4.5:1`).
const WCAG_AA_TEXT_RATIO: f64 = 4.5;
/// Minimum WCAG AA contrast ratio required for UI icons and borders (`3.0:1`).
const WCAG_AA_UI_RATIO: f64 = 3.0;
/// Satin Brass hairline blend weight on dark top bars (`BRAND-KIT.md` 1 px hairline motif).
const TOP_BAR_HAIRLINE_DARK_BLEND: f32 = 0.34;
/// Accent hairline blend weight on light top bars.
const TOP_BAR_HAIRLINE_LIGHT_BLEND: f32 = 0.45;

/// Resolves an accent foreground text color guaranteed to meet WCAG AA (`>= 4.5:1`) on `bg_rgb`.
pub fn contrasting_accent_fg(colors: ThemeColors, bg_rgb: u32) -> u32 {
    let bg = rgb_from_u32(bg_rgb);
    if wcag_contrast_ratio(rgb_from_u32(colors.accent_primary), bg) >= WCAG_AA_TEXT_RATIO {
        return colors.accent_primary;
    }
    if wcag_contrast_ratio(rgb_from_u32(colors.border_accent), bg) >= WCAG_AA_TEXT_RATIO {
        return colors.border_accent;
    }
    let candidate = contrasting_foreground_for_bg(bg_rgb);
    if wcag_contrast_ratio(rgb_from_u32(candidate), bg) >= WCAG_AA_TEXT_RATIO {
        return candidate;
    }
    let black = rgb_from_u32(0x000000);
    if wcag_contrast_ratio(black, bg) >= wcag_contrast_ratio(SELECTION_LIGHT_FG, bg) {
        0x000000
    } else {
        SELECTION_LIGHT_FG.to_u32()
    }
}

/// Resolves an accent UI icon or border color guaranteed to meet WCAG AA (`>= 3.0:1`) on `bg_rgb`.
pub fn contrasting_accent_ui(colors: ThemeColors, bg_rgb: u32) -> u32 {
    let bg = rgb_from_u32(bg_rgb);
    if wcag_contrast_ratio(rgb_from_u32(colors.border_accent), bg) >= WCAG_AA_UI_RATIO {
        return colors.border_accent;
    }
    if wcag_contrast_ratio(rgb_from_u32(colors.accent_primary), bg) >= WCAG_AA_UI_RATIO {
        return colors.accent_primary;
    }
    contrasting_foreground_for_bg(bg_rgb)
}

/// Alpha byte (`0.36 * 255`) for Row 2 Col 1 `--sidebar-border` derived from `border_accent`.
const SIDEBAR_BORDER_ALPHA: u8 = 0x5C;
/// Alpha byte (`0.42 * 255`) for Row 2 Col 2 `--accent-border` derived from `accent_primary`.
const ACCENT_BORDER_ALPHA: u8 = 0x6B;
/// Alpha byte (`0.44 * 255`) for Row 2 Col 3 `--purple-border` derived from `helper_accent`.
const PURPLE_BORDER_ALPHA: u8 = 0x70;
/// Alpha byte (`0.13 * 255`) for `--accent-soft` derived from `accent_primary`.
const ACCENT_SOFT_ALPHA: u8 = 0x21;
/// Alpha byte (`0.14 * 255`) for `--purple-soft` derived from `helper_accent`.
const PURPLE_SOFT_ALPHA: u8 = 0x24;

/// Packs a 24-bit `0xRRGGBB` color with an 8-bit alpha byte into GPUI's `0xRRGGBBAA` format.
pub const fn rgba_with_alpha(rgb: u32, alpha: u8) -> u32 {
    ((rgb & 0x00FF_FFFF) << 8) | (alpha as u32)
}

/// Computes Row 2 Col 1 Sessions card `--sidebar-border` (`rgba(border_accent, 0.36)`).
pub const fn sidebar_card_border_rgba(colors: ThemeColors) -> u32 {
    rgba_with_alpha(colors.border_accent, SIDEBAR_BORDER_ALPHA)
}

/// Computes Row 2 Col 2 Active Session card `--accent-border` (`rgba(accent_primary, 0.42)`).
pub const fn accent_card_border_rgba(colors: ThemeColors) -> u32 {
    rgba_with_alpha(colors.accent_primary, ACCENT_BORDER_ALPHA)
}

/// Computes Row 2 Col 3 OwO Helper card `--purple-border` (`rgba(helper_accent, 0.44)`).
pub const fn helper_card_border_rgba(colors: ThemeColors) -> u32 {
    rgba_with_alpha(colors.helper_accent, PURPLE_BORDER_ALPHA)
}

/// Computes `--accent-soft` (`rgba(accent_primary, 0.13)`) for active rows and highlighted command buttons.
pub const fn accent_soft_rgba(colors: ThemeColors) -> u32 {
    rgba_with_alpha(colors.accent_primary, ACCENT_SOFT_ALPHA)
}

/// Computes `--purple-soft` (`rgba(helper_accent, 0.14)`) for active OwO Helper tile and primary helper controls.
pub const fn helper_soft_rgba(colors: ThemeColors) -> u32 {
    rgba_with_alpha(colors.helper_accent, PURPLE_SOFT_ALPHA)
}

/// Computes the `BRAND-KIT.md` Satin Brass `1 px` top-bar hairline color for `colors`.
pub fn top_bar_hairline_color(colors: ThemeColors) -> u32 {
    if is_light_rgb(rgb_from_u32(colors.bg_panel)) {
        blend_rgb(
            colors.border_subtle,
            colors.border_accent,
            TOP_BAR_HAIRLINE_LIGHT_BLEND,
        )
    } else {
        blend_rgb(
            colors.border_subtle,
            colors.accent_primary,
            TOP_BAR_HAIRLINE_DARK_BLEND,
        )
    }
}

/// Computes high-contrast background and foreground RGB colors for terminal text selection from `colors`.
pub const fn terminal_selection_colors(colors: ThemeColors) -> TerminalSelectionColors {
    let background = rgb_from_u32(colors.accent_primary);
    let foreground = if is_light_rgb(background) {
        SELECTION_DARK_FG
    } else {
        SELECTION_LIGHT_FG
    };
    TerminalSelectionColors {
        background,
        foreground,
    }
}

/// Computes terminal text selection colors from `colors`, layering optional `#RRGGBB` overrides.
///
/// When `bg_override` is supplied without `fg_override`, automatically selects whichever of
/// dark or light ink maximizes WCAG contrast against the overridden selection background.
pub fn terminal_selection_colors_with_overrides(
    colors: ThemeColors,
    bg_override: Option<u32>,
    fg_override: Option<u32>,
) -> TerminalSelectionColors {
    let base = terminal_selection_colors(colors);
    let background = bg_override.map_or(base.background, rgb_from_u32);
    let foreground = match fg_override {
        Some(fg) => rgb_from_u32(fg),
        None if bg_override.is_some() => {
            rgb_from_u32(contrasting_foreground_for_bg(background.to_u32()))
        }
        None => base.foreground,
    };
    TerminalSelectionColors {
        background,
        foreground,
    }
}

/// Unpacks a 24-bit `0xRRGGBB` integer into a `TerminalRgb` struct (`RULE-027`).
pub const fn rgb_from_u32(packed: u32) -> TerminalRgb {
    TerminalRgb {
        r: ((packed >> 16) & 0xFF) as u8,
        g: ((packed >> 8) & 0xFF) as u8,
        b: (packed & 0xFF) as u8,
    }
}

/// Fixed slot window in milliseconds for O(1) staggered organic `NeedsAttention` breath scheduling (`5.4 s`).
const ATTENTION_BREATH_SLOT_MS: u64 = 5_400;
/// Minimum active inhale/exhale breath duration in milliseconds (`1.6 s`).
const ATTENTION_BREATH_MIN_DURATION_MS: u64 = 1_600;
/// Inclusive duration spread above `ATTENTION_BREATH_MIN_DURATION_MS` (`1_600..=2_600 ms`).
const ATTENTION_BREATH_DURATION_SPAN_MS: u64 = 1_001;
/// Initial per-session phase offset spread in milliseconds (`0..3_000 ms`) preventing multi-agent lockstep.
const ATTENTION_BREATH_INITIAL_OFFSET_SPAN_MS: u64 = 3_000;
/// SplitMix64 golden-ratio Weyl increment constant.
const SPLITMIX64_GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
/// SplitMix64 first avalanche mixing multiplier.
const SPLITMIX64_MIX_A: u64 = 0xBF58_476D_1CE4_E5B9;
/// SplitMix64 second avalanche mixing multiplier.
const SPLITMIX64_MIX_B: u64 = 0x94D0_49BB_1331_11EB;

/// Pure SplitMix64 avalanche hash for deterministic per-session organic breath timing (`RULE-024`).
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SPLITMIX64_GOLDEN_GAMMA);
    x = (x ^ (x >> 30)).wrapping_mul(SPLITMIX64_MIX_A);
    x = (x ^ (x >> 27)).wrapping_mul(SPLITMIX64_MIX_B);
    x ^ (x >> 31)
}

/// Linearly interpolates two 24-bit `0xRRGGBB` colors with `t` clamped to `0.0..=1.0` (non-finite `t` yields `from`) (`RULE-024`, `RULE-027`).
pub(crate) fn blend_rgb(from: u32, to: u32, t: f32) -> u32 {
    let clamped = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let a = rgb_from_u32(from);
    let b = rgb_from_u32(to);
    let lerp = |start: u8, end: u8| -> u32 {
        let s = f32::from(start);
        let e = f32::from(end);
        (s + (e - s) * clamped).round().clamp(0.0, 255.0) as u32
    };
    (lerp(a.r, b.r) << 16) | (lerp(a.g, b.g) << 8) | lerp(a.b, b.b)
}

/// Computes a smooth cosine breathing intensity (`0.0 -> 1.0 -> 0.0`) over `period_ms`, returning `0.0` when `period_ms == 0` (`RULE-024`).
pub(crate) fn smooth_breathing_intensity(now_ms: u64, period_ms: u64) -> f32 {
    if period_ms == 0 {
        return 0.0;
    }
    let phase = ((now_ms % period_ms) as f64) / (period_ms as f64);
    let intensity = 0.5 * (1.0 - (std::f64::consts::TAU * phase).cos());
    (intensity as f32).clamp(0.0, 1.0)
}

/// Computes an O(1) deterministic organic breathing intensity (`0.0..=1.0`) for a `NeedsAttention` Session.
///
/// Each `session_seed` receives a distinct initial phase offset plus per-slot varied breath duration (`1.6–2.6 s`)
/// and placement inside a `5.4 s` window, producing natural rest pauses between smooth inhale/exhale pulses without lockstep (`RULE-024`).
pub(crate) fn organic_attention_breath_intensity(now_ms: u64, session_seed: u64) -> f32 {
    let initial_offset_ms = splitmix64(session_seed ^ SPLITMIX64_GOLDEN_GAMMA)
        % ATTENTION_BREATH_INITIAL_OFFSET_SPAN_MS;
    let shifted = now_ms.wrapping_add(initial_offset_ms);
    let slot_idx = shifted / ATTENTION_BREATH_SLOT_MS;
    let slot_pos = shifted % ATTENTION_BREATH_SLOT_MS;
    let hash = splitmix64(session_seed ^ slot_idx.wrapping_mul(SPLITMIX64_GOLDEN_GAMMA));
    let breath_duration_ms =
        ATTENTION_BREATH_MIN_DURATION_MS + (hash % ATTENTION_BREATH_DURATION_SPAN_MS);
    let max_start_ms = ATTENTION_BREATH_SLOT_MS - breath_duration_ms;
    let breath_start_ms = (hash >> 16) % (max_start_ms + 1);
    if slot_pos >= breath_start_ms && slot_pos < breath_start_ms + breath_duration_ms {
        smooth_breathing_intensity(slot_pos - breath_start_ms, breath_duration_ms)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_mux_core::{RightDrawerTab, SidebarMode, ThemePreset};

    #[test]
    fn terminal_selection_colors_keep_legible_contrast_for_every_preset() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            let selection = terminal_selection_colors(colors);
            let ratio = wcag_contrast_ratio(selection.background, selection.foreground);
            assert!(
                ratio >= 3.5,
                "expected high-contrast selection colors for {preset:?}, got ratio {ratio:.2} (colors={selection:?})"
            );
            let badge_fg = rgb_from_u32(contrasting_foreground_for_bg(colors.status_attention));
            let badge_bg = rgb_from_u32(colors.status_attention);
            let badge_ratio = wcag_contrast_ratio(badge_bg, badge_fg);
            assert!(
                badge_ratio >= 4.5,
                "expected high-contrast badge foreground for {preset:?} status_attention, got ratio {badge_ratio:.2}"
            );
        }

        for custom_bg in [
            0xFBBF24, 0x22D3EE, 0xA78BFA, 0x34D399, 0xFF7A59, 0xF5F5F5, 0x18181B,
        ] {
            let fg = rgb_from_u32(contrasting_foreground_for_bg(custom_bg));
            let bg = rgb_from_u32(custom_bg);
            let ratio = wcag_contrast_ratio(bg, fg);
            assert!(
                ratio >= 4.5,
                "expected WCAG AA contrast for custom attention color #{custom_bg:06X}, got {ratio:.2}"
            );
        }

        let dark_theme = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            terminal_selection_colors_with_overrides(dark_theme, None, None),
            terminal_selection_colors(dark_theme)
        );
        let light_bg_override =
            terminal_selection_colors_with_overrides(dark_theme, Some(0xF5E0DC), None);
        assert_eq!(light_bg_override.background, rgb_from_u32(0xF5E0DC));
        assert!(
            wcag_contrast_ratio(light_bg_override.background, light_bg_override.foreground) >= 4.5
        );
        let dark_bg_override =
            terminal_selection_colors_with_overrides(dark_theme, Some(0x1E1E2E), None);
        assert_eq!(dark_bg_override.background, rgb_from_u32(0x1E1E2E));
        assert!(
            wcag_contrast_ratio(dark_bg_override.background, dark_bg_override.foreground) >= 4.5
        );
        let explicit_both =
            terminal_selection_colors_with_overrides(dark_theme, Some(0x283457), Some(0xC0CAF5));
        assert_eq!(explicit_both.background, rgb_from_u32(0x283457));
        assert_eq!(explicit_both.foreground, rgb_from_u32(0xC0CAF5));
    }

    #[test]
    fn sidebar_width_px_maps_expanded_and_condensed_sidebar_modes() {
        assert_eq!(SIDEBAR_WIDTH_PX, 268.0);
        assert_eq!(SIDEBAR_CONDENSED_WIDTH_PX, 60.0);
        assert_eq!(SIDEBAR_CONDENSED_TILE_SIZE_PX, 44.0);
        assert_eq!(SIDEBAR_EDGE_RAIL_WIDTH_PX, 5.0);
        assert_eq!(sidebar_width_px(SidebarMode::Expanded), 268.0);
        assert_eq!(sidebar_width_px(SidebarMode::Condensed), 60.0);
        assert_eq!(sanitize_sidebar_width_px(SIDEBAR_WIDTH_PX), 268.0);
        assert_eq!(sanitize_sidebar_width_px(SIDEBAR_CONDENSED_WIDTH_PX), 60.0);
        for invalid in [0.0, -0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(sanitize_sidebar_width_px(invalid), 0.0);
        }
    }

    #[test]
    fn right_drawer_width_matches_across_tabs_and_clamps_on_narrow_windows() {
        let default_resize = RightPanelResizeState::new();
        assert_eq!(TICKETS_PANEL_WIDTH_PX, 304.0);
        assert_eq!(ARTIFACT_PANEL_WIDTH_PX, TICKETS_PANEL_WIDTH_PX);
        assert_eq!(
            default_right_drawer_width_px(RightDrawerTab::Artifact),
            default_right_drawer_width_px(RightDrawerTab::Tickets)
        );
        assert_eq!(
            default_resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );
        assert_eq!(
            default_resize.resolved_width_px(
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );

        let narrow_viewport = 640.0;
        let clamped_artifact = default_resize.resolved_width_px(
            RightDrawerTab::Artifact,
            narrow_viewport,
            SIDEBAR_WIDTH_PX,
        );
        assert_eq!(
            clamped_artifact,
            narrow_viewport - SIDEBAR_WIDTH_PX - MIN_TERMINAL_WIDTH_PX
        );
        let condensed_clamped_artifact = default_resize.resolved_width_px(
            RightDrawerTab::Artifact,
            narrow_viewport,
            SIDEBAR_CONDENSED_WIDTH_PX,
        );
        assert_eq!(
            condensed_clamped_artifact,
            narrow_viewport - SIDEBAR_CONDENSED_WIDTH_PX - MIN_TERMINAL_WIDTH_PX
        );
        assert_eq!(
            condensed_clamped_artifact - clamped_artifact,
            SIDEBAR_WIDTH_PX - SIDEBAR_CONDENSED_WIDTH_PX
        );

        let clamp_zero_boundary = SIDEBAR_WIDTH_PX + MIN_TERMINAL_WIDTH_PX;
        assert_eq!(
            default_resize.resolved_width_px(
                RightDrawerTab::Artifact,
                clamp_zero_boundary,
                SIDEBAR_WIDTH_PX,
            ),
            0.0
        );
        assert_eq!(
            default_resize.resolved_width_px(
                RightDrawerTab::Artifact,
                clamp_zero_boundary + 1.0,
                SIDEBAR_WIDTH_PX,
            ),
            1.0
        );
        assert_eq!(
            default_resize.resolved_width_px(
                RightDrawerTab::Artifact,
                clamp_zero_boundary - 50.0,
                SIDEBAR_WIDTH_PX,
            ),
            0.0
        );

        let no_sidebar_exact = ARTIFACT_PANEL_WIDTH_PX + MIN_TERMINAL_WIDTH_PX;
        assert_eq!(
            default_resize.resolved_width_px(RightDrawerTab::Artifact, no_sidebar_exact, 0.0),
            ARTIFACT_PANEL_WIDTH_PX
        );
        assert_eq!(
            default_resize.resolved_width_px(RightDrawerTab::Artifact, no_sidebar_exact - 1.0, 0.0),
            ARTIFACT_PANEL_WIDTH_PX - 1.0
        );

        assert_eq!(
            default_resize.resolved_width_px(RightDrawerTab::Artifact, 0.0, SIDEBAR_WIDTH_PX),
            ARTIFACT_PANEL_WIDTH_PX
        );
    }

    #[test]
    fn right_drawer_clamping_enforces_drawer_min_and_terminal_min_across_viewports() {
        assert_eq!(MIN_RIGHT_DRAWER_WIDTH_PX, 240.0);
        assert_eq!(MIN_TERMINAL_WIDTH_PX, 320.0);

        let wide_max_with_sidebar =
            DEFAULT_WINDOW_WIDTH_PX - SIDEBAR_WIDTH_PX - MIN_TERMINAL_WIDTH_PX;
        let wide_max_condensed =
            DEFAULT_WINDOW_WIDTH_PX - SIDEBAR_CONDENSED_WIDTH_PX - MIN_TERMINAL_WIDTH_PX;
        let wide_max_no_sidebar = DEFAULT_WINDOW_WIDTH_PX - MIN_TERMINAL_WIDTH_PX;
        assert!(wide_max_with_sidebar >= DEFAULT_WINDOW_WIDTH_PX * 0.5);
        assert!(wide_max_condensed > wide_max_with_sidebar);
        assert!(wide_max_no_sidebar >= DEFAULT_WINDOW_WIDTH_PX * 0.5);

        assert_eq!(
            clamp_right_drawer_width_px(
                MIN_RIGHT_DRAWER_WIDTH_PX - 1.0,
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                MIN_RIGHT_DRAWER_WIDTH_PX,
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                MIN_RIGHT_DRAWER_WIDTH_PX + 1.0,
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            MIN_RIGHT_DRAWER_WIDTH_PX + 1.0
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_with_sidebar - 1.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            wide_max_with_sidebar - 1.0
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_with_sidebar,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            wide_max_with_sidebar
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_with_sidebar + 1.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            wide_max_with_sidebar
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_condensed - 1.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_CONDENSED_WIDTH_PX,
            ),
            wide_max_condensed - 1.0
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_condensed,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_CONDENSED_WIDTH_PX,
            ),
            wide_max_condensed
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_condensed + 1.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_CONDENSED_WIDTH_PX,
            ),
            wide_max_condensed
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                wide_max_condensed + 50.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_CONDENSED_WIDTH_PX,
            ),
            wide_max_condensed
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                DEFAULT_WINDOW_WIDTH_PX * 0.5,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                0.0,
            ),
            DEFAULT_WINDOW_WIDTH_PX * 0.5
        );

        let narrow_viewport = 700.0;
        let narrow_max = narrow_viewport - SIDEBAR_WIDTH_PX - MIN_TERMINAL_WIDTH_PX;
        assert!(narrow_max < MIN_RIGHT_DRAWER_WIDTH_PX);
        assert_eq!(
            clamp_right_drawer_width_px(
                ARTIFACT_PANEL_WIDTH_PX,
                RightDrawerTab::Artifact,
                narrow_viewport,
                SIDEBAR_WIDTH_PX,
            ),
            narrow_max
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                100.0,
                RightDrawerTab::Tickets,
                narrow_viewport,
                SIDEBAR_WIDTH_PX,
            ),
            narrow_max
        );

        assert_eq!(
            clamp_right_drawer_width_px(
                -50.0,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                0.0,
            ),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                0.0,
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        assert_eq!(
            clamp_right_drawer_width_px(
                f32::NAN,
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            ARTIFACT_PANEL_WIDTH_PX
        );
        assert_eq!(
            clamp_right_drawer_width_px(600.0, RightDrawerTab::Artifact, f32::NAN, 0.0),
            600.0
        );
        assert_eq!(
            clamp_right_drawer_width_px(100.0, RightDrawerTab::Tickets, 0.0, SIDEBAR_WIDTH_PX),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        for invalid_sidebar in [-20.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                clamp_right_drawer_width_px(
                    DEFAULT_WINDOW_WIDTH_PX,
                    RightDrawerTab::Artifact,
                    DEFAULT_WINDOW_WIDTH_PX,
                    invalid_sidebar,
                ),
                wide_max_no_sidebar
            );
        }
    }

    #[test]
    fn right_panel_resize_state_shares_width_across_tabs_and_resets_on_double_click() {
        let mut resize = RightPanelResizeState::new();
        assert!(!resize.is_dragging());
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            TICKETS_PANEL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            TICKETS_PANEL_WIDTH_PX
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Artifact,
                1064.0,
                1,
                DEFAULT_WINDOW_WIDTH_PX,
                0.0,
            ),
            ResizeDividerMouseDownOutcome::StartedDrag
        );
        assert!(resize.is_dragging());

        let half_split_width = DEFAULT_WINDOW_WIDTH_PX * 0.5;
        let drag_left_delta = half_split_width - ARTIFACT_PANEL_WIDTH_PX;
        assert!(resize.handle_mouse_move(
            1064.0 - drag_left_delta,
            true,
            DEFAULT_WINDOW_WIDTH_PX,
            0.0,
        ));
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            half_split_width
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            half_split_width
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            half_split_width
        );

        assert!(resize.handle_mouse_move(0.0, true, DEFAULT_WINDOW_WIDTH_PX, 0.0));
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            DEFAULT_WINDOW_WIDTH_PX - MIN_TERMINAL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            DEFAULT_WINDOW_WIDTH_PX - MIN_TERMINAL_WIDTH_PX
        );

        assert!(resize.handle_mouse_move(1400.0, true, DEFAULT_WINDOW_WIDTH_PX, 0.0));
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            MIN_RIGHT_DRAWER_WIDTH_PX
        );

        assert!(resize.handle_mouse_move(
            1064.0 - drag_left_delta,
            true,
            DEFAULT_WINDOW_WIDTH_PX,
            0.0,
        ));
        assert!(resize.end_drag());
        assert!(!resize.is_dragging());
        assert!(!resize.end_drag());

        let shrunken_viewport = 800.0;
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, shrunken_viewport, 0.0),
            shrunken_viewport - MIN_TERMINAL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, shrunken_viewport, 0.0),
            shrunken_viewport - MIN_TERMINAL_WIDTH_PX
        );
        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Artifact,
                320.0,
                1,
                shrunken_viewport,
                0.0,
            ),
            ResizeDividerMouseDownOutcome::StartedDrag
        );
        assert!(!resize.handle_mouse_move(280.0, true, shrunken_viewport, 0.0));
        assert!(!resize.handle_mouse_move(f32::NAN, true, shrunken_viewport, 0.0));
        assert!(!resize.handle_mouse_move(280.0, true, 0.0, 0.0));
        assert!(resize.end_drag());
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            half_split_width
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            half_split_width
        );

        assert!(!resize.handle_mouse_move(500.0, true, DEFAULT_WINDOW_WIDTH_PX, 0.0));
        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Artifact,
                f32::NAN,
                1,
                DEFAULT_WINDOW_WIDTH_PX,
                0.0,
            ),
            ResizeDividerMouseDownOutcome::Ignored
        );
        assert!(!resize.is_dragging());

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Artifact,
                680.0,
                2,
                DEFAULT_WINDOW_WIDTH_PX,
                0.0,
            ),
            ResizeDividerMouseDownOutcome::ResetToDefault
        );
        assert!(!resize.is_dragging());
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Artifact, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            TICKETS_PANEL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(RightDrawerTab::Tickets, DEFAULT_WINDOW_WIDTH_PX, 0.0),
            TICKETS_PANEL_WIDTH_PX
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Tickets,
                1064.0,
                1,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            ResizeDividerMouseDownOutcome::StartedDrag
        );
        assert!(resize.handle_mouse_move(1000.0, true, DEFAULT_WINDOW_WIDTH_PX, SIDEBAR_WIDTH_PX,));
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX + 64.0
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX + 64.0
        );
        assert!(resize.handle_mouse_move(950.0, false, DEFAULT_WINDOW_WIDTH_PX, SIDEBAR_WIDTH_PX,));
        assert!(!resize.is_dragging());
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX + 64.0
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX + 64.0
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Tickets,
                1000.0,
                2,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            ResizeDividerMouseDownOutcome::ResetToDefault
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Tickets,
                1064.0,
                1,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            ResizeDividerMouseDownOutcome::StartedDrag
        );
        assert!(resize.handle_mouse_move(1024.0, true, DEFAULT_WINDOW_WIDTH_PX, SIDEBAR_WIDTH_PX,));
        assert!(resize.end_drag());
        resize.reset_all();
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Tickets,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );
        assert_eq!(
            resize.resolved_width_px(
                RightDrawerTab::Artifact,
                DEFAULT_WINDOW_WIDTH_PX,
                SIDEBAR_WIDTH_PX,
            ),
            TICKETS_PANEL_WIDTH_PX
        );
    }

    #[test]
    fn ambient_sliver_height_matches_standardized_panel_header_height() {
        assert_eq!(AMBIENT_SLIVER_HEIGHT_PX, PANEL_HEADER_HEIGHT_PX);
        assert_eq!(AMBIENT_SLIVER_HEIGHT_PX, 56.0);
    }

    #[test]
    fn blend_rgb_clamps_bounds_handles_non_finite_and_interpolates_channels() {
        assert_eq!(blend_rgb(0x000000, 0xFFFFFF, 0.0), 0x000000);
        assert_eq!(blend_rgb(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert_eq!(blend_rgb(0x102030, 0x506070, 0.5), 0x304050);
        assert_eq!(blend_rgb(0xFF00AA, 0x00FF55, -2.5), 0xFF00AA);
        assert_eq!(blend_rgb(0xFF00AA, 0x00FF55, 4.2), 0x00FF55);
        assert_eq!(blend_rgb(0x123456, 0xABCDEF, f32::NAN), 0x123456);
        assert_eq!(blend_rgb(0x123456, 0xABCDEF, f32::INFINITY), 0x123456);
        assert_eq!(blend_rgb(0x123456, 0xABCDEF, f32::NEG_INFINITY), 0x123456);
    }

    #[test]
    fn smooth_breathing_intensity_follows_cosine_envelope_and_handles_zero_period() {
        assert_eq!(BREATHING_FRAME_INTERVAL_MS, 50);
        assert_eq!(CMD_B_BREATH_PERIOD_MS, 2_400);
        assert_eq!(smooth_breathing_intensity(1_200, 0), 0.0);
        assert!(smooth_breathing_intensity(0, CMD_B_BREATH_PERIOD_MS).abs() < 1e-6);
        assert!((smooth_breathing_intensity(1_200, CMD_B_BREATH_PERIOD_MS) - 1.0).abs() < 1e-6);
        assert!((smooth_breathing_intensity(600, CMD_B_BREATH_PERIOD_MS) - 0.5).abs() < 1e-5);
        assert!((smooth_breathing_intensity(1_800, CMD_B_BREATH_PERIOD_MS) - 0.5).abs() < 1e-5);
        assert!(smooth_breathing_intensity(2_400, CMD_B_BREATH_PERIOD_MS).abs() < 1e-6);
        for sample in (0..=4_800).step_by(50) {
            let value = smooth_breathing_intensity(sample, CMD_B_BREATH_PERIOD_MS);
            assert!(
                (0.0..=1.0).contains(&value) && value.is_finite(),
                "intensity out of bounds at {sample}ms: {value}"
            );
        }
    }

    #[test]
    fn organic_attention_breath_intensity_varies_per_session_has_rest_gaps_and_handles_huge_uptime()
    {
        let samples_ms: Vec<u64> = (0..20_000).step_by(50).collect();
        let mut traces = Vec::new();
        for seed in [1u64, 2, 3, 42] {
            let trace: Vec<f32> = samples_ms
                .iter()
                .map(|&t| organic_attention_breath_intensity(t, seed))
                .collect();
            assert!(
                trace
                    .iter()
                    .all(|v| (0.0..=1.0).contains(v) && v.is_finite()),
                "all intensities must stay in 0.0..=1.0 for seed {seed}"
            );
            let peak = trace.iter().copied().fold(0.0f32, f32::max);
            let rest_count = trace.iter().filter(|&&v| v == 0.0).count();
            let active_count = trace.iter().filter(|&&v| v > 0.5).count();
            assert!(
                peak > 0.9,
                "expected smooth bright breath peak (>0.9) for seed {seed}, got {peak}"
            );
            assert!(
                rest_count > 50,
                "expected organic rest pauses between breaths for seed {seed}, got {rest_count}"
            );
            assert!(
                active_count > 10,
                "expected multiple active breath frames for seed {seed}, got {active_count}"
            );
            traces.push(trace);
        }

        for i in 0..traces.len() {
            for j in (i + 1)..traces.len() {
                let differs = traces[i]
                    .iter()
                    .zip(&traces[j])
                    .any(|(a, b)| (a - b).abs() > 0.25);
                assert!(
                    differs,
                    "distinct sessions ({i}, {j}) must not breathe in lockstep"
                );
            }
        }

        for huge_ms in [360_000_000u64, u64::MAX - 5_000, u64::MAX] {
            let value = organic_attention_breath_intensity(huge_ms, 7);
            assert!(
                (0.0..=1.0).contains(&value) && value.is_finite(),
                "huge uptime {huge_ms} must stay bounded and finite, got {value}"
            );
        }
    }

    #[test]
    fn effective_sidebar_mode_auto_condenses_below_828px_when_right_drawer_open() {
        assert_eq!(NARROW_VIEWPORT_AUTO_CONDENSE_PX, 828.0);
        assert_eq!(
            effective_sidebar_mode(SidebarMode::Expanded, 828.0, true),
            SidebarMode::Expanded
        );
        assert_eq!(
            effective_sidebar_mode(SidebarMode::Expanded, 827.0, true),
            SidebarMode::Condensed
        );
        assert_eq!(
            effective_sidebar_mode(SidebarMode::Expanded, 700.0, false),
            SidebarMode::Expanded
        );
        assert_eq!(
            effective_sidebar_mode(SidebarMode::Condensed, 1360.0, true),
            SidebarMode::Condensed
        );
        for invalid in [0.0, -100.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                effective_sidebar_mode(SidebarMode::Expanded, invalid, true),
                SidebarMode::Expanded
            );
        }
    }

    #[test]
    fn contrast_helpers_and_top_bar_hairline_hold_across_all_nine_presets() {
        const {
            assert!(PANEL_HEADER_HEIGHT_PX == 56.0);
            assert!(AMBIENT_SLIVER_HEIGHT_PX == 56.0);
            assert!(SIDEBAR_META_FONT_PX >= 11.0);
            assert!(SIDEBAR_META_LINE_HEIGHT_PX >= 14.0);
        }

        for preset in owo_mux_core::ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            for bg in [
                colors.bg_window,
                colors.bg_panel,
                colors.bg_surface,
                colors.bg_surface_active,
            ] {
                let fg = contrasting_accent_fg(colors, bg);
                let fg_ratio = wcag_contrast_ratio(rgb_from_u32(fg), rgb_from_u32(bg));
                assert!(
                    fg_ratio >= 4.5,
                    "{preset:?} contrasting_accent_fg ratio {fg_ratio:.2}:1 < 4.5:1"
                );
                let ui = contrasting_accent_ui(colors, bg);
                let ui_ratio = wcag_contrast_ratio(rgb_from_u32(ui), rgb_from_u32(bg));
                assert!(
                    ui_ratio >= 3.0,
                    "{preset:?} contrasting_accent_ui ratio {ui_ratio:.2}:1 < 3.0:1"
                );
            }
            let filled_fg = contrasting_foreground_for_bg(colors.accent_primary);
            let filled_ratio = wcag_contrast_ratio(
                rgb_from_u32(filled_fg),
                rgb_from_u32(colors.accent_primary),
            );
            assert!(
                filled_ratio >= 4.5,
                "{preset:?} filled accent_primary fg contrast {filled_ratio:.2}:1 < 4.5:1"
            );
            let hairline = top_bar_hairline_color(colors);
            assert_ne!(
                hairline, colors.border_subtle,
                "{preset:?} top_bar_hairline_color should blend accent into border_subtle"
            );
        }

        // Adversarial low-contrast custom palette fallback
        let bad_custom = ThemeColors {
            accent_primary: 0x1A1A1A,
            border_accent: 0x1B1B1B,
            bg_surface: 0x181818,
            ..ThemeColors::default()
        };
        let fallback_fg = contrasting_accent_fg(bad_custom, bad_custom.bg_surface);
        assert!(
            wcag_contrast_ratio(
                rgb_from_u32(fallback_fg),
                rgb_from_u32(bad_custom.bg_surface)
            ) >= 4.5
        );
    }

    #[test]
    fn inset_canvas_grid_invariants_and_role_tinted_borders_match_all_nine_themes() {
        assert_eq!(SIDEBAR_WIDTH_PX, 268.0);
        assert_eq!(TICKETS_PANEL_WIDTH_PX, 304.0);
        assert_eq!(ARTIFACT_PANEL_WIDTH_PX, 304.0);
        assert_eq!(PANEL_HEADER_HEIGHT_PX, 56.0);
        assert_eq!(ROW2_SUB_BAR_HEIGHT_PX, 40.0);
        assert_eq!(INSET_CANVAS_PADDING_PX, 8.0);
        assert_eq!(INSET_CANVAS_GAP_PX, 8.0);
        assert_eq!(INSET_CARD_RADIUS_PX, 10.0);

        let brass = ThemeColors::from_preset(ThemePreset::OwoBrass);
        assert_eq!(brass.canvas_bg, 0x090A0D);
        assert_eq!(brass.helper_accent, 0x9B6BFF);
        assert_eq!(brass.helper_text, 0xC9B2FF);
        assert_eq!(sidebar_card_border_rgba(brass), 0x8DB4FF5C);
        assert_eq!(accent_card_border_rgba(brass), 0xC8A86B6B);
        assert_eq!(helper_card_border_rgba(brass), 0x9B6BFF70);

        let light = ThemeColors::from_preset(ThemePreset::SlateLight);
        assert_eq!(light.canvas_bg, 0xE2E8F0);
        assert_ne!(sidebar_card_border_rgba(light), sidebar_card_border_rgba(brass));
        assert_ne!(accent_card_border_rgba(light), accent_card_border_rgba(brass));
        assert_ne!(helper_card_border_rgba(light), helper_card_border_rgba(brass));

        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            assert_eq!(sidebar_card_border_rgba(colors) & 0xFF, 0x5C);
            assert_eq!(accent_card_border_rgba(colors) & 0xFF, 0x6B);
            assert_eq!(helper_card_border_rgba(colors) & 0xFF, 0x70);
        }
    }
}
