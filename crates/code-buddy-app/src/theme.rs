/// Deep slate application canvas background.
pub const BG_WINDOW: u32 = 0x0B0E14;
/// Elevated chrome background for Sidebar, Buddies sliver, and Tickets panels.
pub const BG_PANEL: u32 = 0x11151F;
/// Subtle raised surface inside panels.
pub const BG_SURFACE: u32 = 0x181E2C;
/// Active / selected row surface highlight.
pub const BG_SURFACE_ACTIVE: u32 = 0x222C42;
/// Hover surface highlight.
pub const BG_SURFACE_HOVER: u32 = 0x1D2537;
/// Hairline border separating modular panels.
pub const BORDER_SUBTLE: u32 = 0x242D40;
/// Highlight border for active session rows and focused controls.
pub const BORDER_ACCENT: u32 = 0x4C8DFF;
/// Primary readable UI text.
pub const TEXT_PRIMARY: u32 = 0xE6EBF5;
/// Secondary metadata text.
pub const TEXT_SECONDARY: u32 = 0x94A3B8;
/// Muted placeholder / hint text.
pub const TEXT_MUTED: u32 = 0x64748B;
/// Live status ring color for `Running` Sessions.
pub const STATUS_RUNNING: u32 = 0x34D399;
/// Live status ring color for `NeedsAttention` Sessions.
pub const STATUS_ATTENTION: u32 = 0xFBBF24;
/// Live status ring color for `Stopped` Sessions.
pub const STATUS_STOPPED: u32 = 0x64748B;
/// Live status ring color for `Error` Sessions.
pub const STATUS_ERROR: u32 = 0xF87171;
/// Accent pill background for primary interactive buttons.
pub const ACCENT_PRIMARY: u32 = 0x3B82F6;
/// Hover color for primary interactive buttons.
pub const ACCENT_PRIMARY_HOVER: u32 = 0x2563EB;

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
