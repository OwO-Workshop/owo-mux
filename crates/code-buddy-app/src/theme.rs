/// Fixed Sidebar Panel width in logical pixels (fits session title + shortcut badge comfortably).
pub const SIDEBAR_WIDTH_PX: f32 = 248.0;
/// Fixed Top-Middle Animal Buddies sliver height in logical pixels (compact strip matching macOS toolbar).
pub const BUDDIES_SLIVER_HEIGHT_PX: f32 = 56.0;
/// Fixed collapsible Right Tickets Panel width in logical pixels (fits issue titles without cramping center terminal).
pub const TICKETS_PANEL_WIDTH_PX: f32 = 296.0;
/// Default desktop window width in logical pixels (sized for 14-inch MacBook Pro displays).
pub const DEFAULT_WINDOW_WIDTH_PX: f32 = 1360.0;
/// Default desktop window height in logical pixels (sized for 14-inch MacBook Pro displays).
pub const DEFAULT_WINDOW_HEIGHT_PX: f32 = 860.0;
/// Outer diameter of color-coded live status rings inside the Sidebar Panel.
pub const SIDEBAR_STATUS_RING_PX: f32 = 12.0;
/// Inner core dot diameter inside Sidebar live status rings.
pub const SIDEBAR_STATUS_CORE_PX: f32 = 5.0;
/// Full breathing cycle duration for pulsing `NeedsAttention` Sidebar status rings.
pub const ATTENTION_PULSE_DURATION_MS: u64 = 1_200;
/// Lower opacity bound of the pulsing `NeedsAttention` Sidebar status ring.
pub const ATTENTION_PULSE_MIN_OPACITY: f32 = 0.35;
/// Upper opacity bound of the pulsing `NeedsAttention` Sidebar status ring.
pub const ATTENTION_PULSE_MAX_OPACITY: f32 = 1.0;
/// Dimmed opacity applied to `Stopped` Sidebar status rings so finished Sessions recede visually.
pub const STOPPED_RING_OPACITY: f32 = 0.55;
/// Diameter of live status dots inside the Buddies sliver controls.
pub const BUDDY_STATUS_DOT_PX: f32 = 7.0;
