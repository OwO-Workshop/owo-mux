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
/// Outer diameter of color-coded live status rings inside the Sidebar Panel when inline Buddies are hidden.
pub const SIDEBAR_STATUS_RING_PX: f32 = 12.0;
/// Inner core dot diameter inside Sidebar live status rings.
pub const SIDEBAR_STATUS_CORE_PX: f32 = 5.0;
/// Outer diameter of the compact pulsing status indicator badge anchored to each inline Sidebar Buddy sprite (9 px stays legible at 1x/2x without obscuring the 24x24 pet body).
pub const SIDEBAR_BUDDY_STATUS_DOT_PX: f32 = 9.0;
/// Full breathing cycle duration for pulsing `NeedsAttention` Sidebar status indicators.
pub const ATTENTION_PULSE_DURATION_MS: u64 = 1_200;
/// Lower opacity bound of pulsing `NeedsAttention` Sidebar status indicators.
pub const ATTENTION_PULSE_MIN_OPACITY: f32 = 0.35;
/// Upper opacity bound of pulsing `NeedsAttention` Sidebar status indicators.
pub const ATTENTION_PULSE_MAX_OPACITY: f32 = 1.0;
/// Dimmed opacity applied to `Stopped` Sidebar status indicators so finished Sessions recede visually.
pub const STOPPED_RING_OPACITY: f32 = 0.55;
/// Diameter of live status dots inside Keep Alive footer controls (7 px balances `text_xs` 12 px button labels).
pub const KEEP_ALIVE_STATUS_DOT_PX: f32 = 7.0;
