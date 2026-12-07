use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::bridges::SpeakTabMode;
use crate::host_config::{default_owo_config_dir, load_theme_preset_from_config_dir};
use crate::icon_packs::IconPackId;
use crate::json::{JsonValue, parse_json};
use crate::session_persistence::{
    SidebarMode, legacy_app_support_fallback_path, read_regular_text_file_if_exists,
    write_text_file_atomic,
};
use crate::terminal_settings::{
    TerminalSettings, parse_terminal_settings_json_map, terminal_settings_to_json_map,
};
use crate::theme::{ThemePreset, format_hex_rgb_color, parse_hex_rgb_color};

/// Relative path under `$HOME` for the persisted application settings file on macOS.
pub const DEFAULT_SETTINGS_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/settings.json";
/// Legacy 1-release fallback relative path under `$HOME` for `settings.json`.
pub const LEGACY_SETTINGS_RELATIVE_PATH: &str = "Library/Application Support/owo-mux/settings.json";
/// Current schema version written to and accepted from `settings.json`.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;
/// Default terminal font size in logical pixels (`13 px` standard Retina monospace size).
pub const DEFAULT_TERMINAL_FONT_SIZE_PX: u8 = 13;
/// Minimum allowed terminal font size in logical pixels.
pub const MIN_TERMINAL_FONT_SIZE_PX: u8 = 9;
/// Maximum allowed terminal font size in logical pixels.
pub const MAX_TERMINAL_FONT_SIZE_PX: u8 = 28;
/// Step increment in logical pixels applied by `Cmd+` / `Cmd-` terminal font zoom.
pub const TERMINAL_FONT_SIZE_STEP_PX: u8 = 1;
/// Baseline line height in logical pixels paired with `DEFAULT_TERMINAL_FONT_SIZE_PX` (`13 px -> 19 px`).
pub const DEFAULT_TERMINAL_LINE_HEIGHT_PX: f32 = 19.0;
/// Minimum extra vertical leading in logical pixels above any terminal font size.
const MIN_LINE_HEIGHT_LEAD_PX: f32 = 2.0;
/// Default auto-dismiss timeout in seconds for bottom-right toast notifications (`6 s` balances readability with low clutter).
pub const DEFAULT_TOAST_AUTO_DISMISS_SECS: u64 = 6;
/// Minimum allowed auto-dismiss timeout in seconds so users always have time to read a toast.
pub const MIN_TOAST_AUTO_DISMISS_SECS: u64 = 2;
/// Maximum allowed auto-dismiss timeout in seconds before users should switch to click-to-dismiss mode.
pub const MAX_TOAST_AUTO_DISMISS_SECS: u64 = 60;

/// Computes the next monotonic millisecond deadline for debug-only telemetry or HUD sampling.
///
/// Returns `None` immediately when `debug_mode` is `false` (zero-overhead 0 Hz idle gate) or when
/// `interval_ms` is `0`.
pub const fn debug_overlay_next_deadline_ms(
    debug_mode: bool,
    interval_ms: u64,
    now_ms: u64,
) -> Option<u64> {
    if !debug_mode || interval_ms == 0 {
        return None;
    }
    Some(now_ms.saturating_add(interval_ms))
}

/// Clamps `secs` into the supported `[MIN_TOAST_AUTO_DISMISS_SECS, MAX_TOAST_AUTO_DISMISS_SECS]` range.
pub const fn clamp_toast_auto_dismiss_secs(secs: u64) -> u64 {
    if secs < MIN_TOAST_AUTO_DISMISS_SECS {
        MIN_TOAST_AUTO_DISMISS_SECS
    } else if secs > MAX_TOAST_AUTO_DISMISS_SECS {
        MAX_TOAST_AUTO_DISMISS_SECS
    } else {
        secs
    }
}

/// Adjusts `current_secs` by signed `delta` and clamps the result into `2..=60` seconds without overflow.
pub const fn step_toast_auto_dismiss_secs(current_secs: u64, delta: i64) -> u64 {
    let base = clamp_toast_auto_dismiss_secs(current_secs) as i128;
    let next = base + (delta as i128);
    let min = MIN_TOAST_AUTO_DISMISS_SECS as i128;
    let max = MAX_TOAST_AUTO_DISMISS_SECS as i128;
    if next < min {
        MIN_TOAST_AUTO_DISMISS_SECS
    } else if next > max {
        MAX_TOAST_AUTO_DISMISS_SECS
    } else {
        next as u64
    }
}

/// Clamps `font_size_px` into the supported `[MIN_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX]` range.
pub const fn clamp_terminal_font_size_px(font_size_px: u8) -> u8 {
    if font_size_px < MIN_TERMINAL_FONT_SIZE_PX {
        MIN_TERMINAL_FONT_SIZE_PX
    } else if font_size_px > MAX_TERMINAL_FONT_SIZE_PX {
        MAX_TERMINAL_FONT_SIZE_PX
    } else {
        font_size_px
    }
}

/// Adjusts `current_px` by signed `delta` and clamps the result into `9..=28 px` without overflow.
pub const fn step_terminal_font_size_px(current_px: u8, delta: i8) -> u8 {
    let base = clamp_terminal_font_size_px(current_px) as i16;
    let next = base + (delta as i16);
    let min = MIN_TERMINAL_FONT_SIZE_PX as i16;
    let max = MAX_TERMINAL_FONT_SIZE_PX as i16;
    if next < min {
        MIN_TERMINAL_FONT_SIZE_PX
    } else if next > max {
        MAX_TERMINAL_FONT_SIZE_PX
    } else {
        next as u8
    }
}

/// Derives proportional terminal line height in logical pixels from `font_size_px` (`13.0 -> 19.0`),
/// clamping non-finite or out-of-range inputs cleanly and preserving at least `2.0 px` vertical leading.
pub fn terminal_line_height_for_font_size(font_size_px: f32) -> f32 {
    let safe_font = if font_size_px.is_finite() {
        font_size_px.clamp(
            f32::from(MIN_TERMINAL_FONT_SIZE_PX),
            f32::from(MAX_TERMINAL_FONT_SIZE_PX),
        )
    } else {
        f32::from(DEFAULT_TERMINAL_FONT_SIZE_PX)
    };
    let ratio = DEFAULT_TERMINAL_LINE_HEIGHT_PX / f32::from(DEFAULT_TERMINAL_FONT_SIZE_PX);
    (safe_font * ratio)
        .round()
        .max(safe_font + MIN_LINE_HEIGHT_LEAD_PX)
}

/// Preferred Left Sessions Sidebar layout mode persisted in `settings.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DefaultSidebarMode {
    /// Full-width Sessions rail with titles, metadata, and optional inline Buddies.
    #[default]
    Expanded,
    /// Compact icon-only Sessions rail mode.
    Condensed,
}

impl DefaultSidebarMode {
    /// Canonical ordered list of all selectable default Sidebar modes.
    pub const ALL: [Self; 2] = [Self::Expanded, Self::Condensed];

    /// Stable lowercase wire identifier persisted in `settings.json`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Expanded => "expanded",
            Self::Condensed => "condensed",
        }
    }

    /// Human-readable segmented-control label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Expanded => "Expanded",
            Self::Condensed => "Condensed",
        }
    }

    /// Converts this default preference into the corresponding runtime `SidebarMode`.
    pub const fn to_sidebar_mode(self) -> SidebarMode {
        match self {
            Self::Expanded => SidebarMode::Expanded,
            Self::Condensed => SidebarMode::Condensed,
        }
    }

    /// Parses a case-insensitive persisted Sidebar mode identifier, migrating legacy `"hidden"` to `Condensed`.
    pub fn parse(raw: &str) -> Result<Self, SettingsPersistenceError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "expanded" => Ok(Self::Expanded),
            "condensed" | "hidden" => Ok(Self::Condensed),
            _ => Err(SettingsPersistenceError::Parse(format!(
                "unknown default_sidebar_mode `{raw}` (expected expanded or condensed)"
            ))),
        }
    }
}

/// Persisted toast notification and macOS Bell preferences nested inside `AppSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationSettings {
    /// When `true`, renders bottom-right toast overlays for enabled notification categories.
    pub toast_enabled: bool,
    /// When `true`, triggers a non-blocking macOS system alert chime on `NeedsAttention` and completion events.
    pub bell_enabled: bool,
    /// When `true`, toasts auto-dismiss after `auto_dismiss_secs`; when `false`, toasts stay until clicked or dismissed.
    pub auto_dismiss: bool,
    /// Auto-dismiss lifetime in seconds (`2..=60`, default `6`).
    pub auto_dismiss_secs: u64,
    /// Whether unfocused Session `NeedsAttention` transitions trigger notifications and Bell.
    pub notify_on_attention: bool,
    /// Whether runtime and Host errors trigger Error toasts.
    pub notify_on_error: bool,
    /// Whether informational and Ticket-Done completion alerts trigger notifications.
    pub notify_on_info: bool,
    /// Optional `#RRGGBB` accent override for `Info` toasts (`None` inherits the active theme's `border_accent`).
    pub toast_info_color: Option<u32>,
    /// Optional `#RRGGBB` accent override for `NeedsAttention` toasts (`None` inherits `status_attention`).
    pub toast_attention_color: Option<u32>,
    /// Optional `#RRGGBB` accent override for `Error` toasts (`None` inherits `status_error`).
    pub toast_error_color: Option<u32>,
    /// Optional `#RRGGBB` accent override for `Success` / Ticket-Done toasts (`None` inherits `status_running`).
    pub toast_success_color: Option<u32>,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            toast_enabled: true,
            bell_enabled: true,
            auto_dismiss: true,
            auto_dismiss_secs: DEFAULT_TOAST_AUTO_DISMISS_SECS,
            notify_on_attention: true,
            notify_on_error: true,
            notify_on_info: true,
            toast_info_color: None,
            toast_attention_color: None,
            toast_error_color: None,
            toast_success_color: None,
        }
    }
}

/// Persisted Bottom Status Bar visibility and segment toggles nested inside `AppSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusBarSettings {
    /// Master toggle controlling whether the bottom status bar renders and refreshes usage (`true` by default).
    pub visible: bool,
    /// When `true`, shows the active Session context window utilization percentage (`ctx 27%`).
    pub show_context_window: bool,
    /// When `true`, shows the 5-hour rolling plan quota percentage and reset countdown (`5h 32% ⟳3h36m`).
    pub show_5h_quota: bool,
    /// When `true`, shows the 7-day rolling plan quota percentage and reset countdown (`7d 5% ⟳6d8h`).
    pub show_7d_quota: bool,
    /// When `true`, shows the signed 7-day burn-rate pace delta (`pace +4%`).
    pub show_pace: bool,
    /// When `true`, shows the active subagent count (`⚡2`) whenever at least one subagent is running.
    pub show_subagents: bool,
    /// When `true`, shows the active Session folder basename in the center group.
    pub show_folder: bool,
    /// When `true`, shows the Daily Audit button in the center group whenever an audit is due or overdue.
    pub show_audit_button: bool,
    /// When `true`, shows the right-hand clickable System Monitor / Keep Alive pill (`☕ Keep Alive`).
    pub show_system_summary: bool,
}

impl Default for StatusBarSettings {
    fn default() -> Self {
        Self {
            visible: true,
            show_context_window: true,
            show_5h_quota: true,
            show_7d_quota: true,
            show_pace: true,
            show_subagents: true,
            show_folder: true,
            show_audit_button: true,
            show_system_summary: true,
        }
    }
}

impl StatusBarSettings {
    /// Returns `true` when at least one plan-usage cache segment (`5h`, `7d`, or `pace`) is enabled.
    pub const fn needs_usage_cache(self) -> bool {
        self.show_5h_quota || self.show_7d_quota || self.show_pace
    }

    /// Returns `true` when both the bottom status bar and its Daily Audit button are enabled.
    pub const fn allows_audit_button(self) -> bool {
        self.visible && self.show_audit_button
    }
}

/// User-configured application preferences persisted atomically to `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    /// Active workspace-wide Buddy Icon Pack applied to non-overridden Sessions.
    pub icon_pack: IconPackId,
    /// Active cockpit color Theme Preset.
    pub theme_preset: ThemePreset,
    /// Optional `#RRGGBB` override applied to `ThemeColors::status_attention` (`None` uses the active palette default).
    pub attention_color: Option<u32>,
    /// Whether inline animated Buddy sprites are displayed beside Sidebar Session rows.
    pub show_inline_buddies: bool,
    /// Preferred initial Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    pub default_sidebar_mode: DefaultSidebarMode,
    /// Active terminal monospace font size in logical pixels (`9..=28`, default `13`).
    pub terminal_font_size_px: u8,
    /// When `true`, passes each coding agent's skip-permissions CLI flag on launch (off by default).
    pub dangerously_skip_permissions: bool,
    /// When `true`, interactive UI close triggers open a confirmation dialog before closing a Session (on by default).
    pub confirm_close_session: bool,
    /// When `true`, OwO Mux holds an unprivileged macOS Keep Alive idle-sleep assertion while running (on by default).
    pub keep_alive_enabled: bool,
    /// When `true`, unlocks developer diagnostics, the F3 performance HUD, and in-app benchmarks (off by default, zero overhead when disabled).
    pub debug_mode: bool,
    /// Toast overlay and macOS Bell notification preferences.
    pub notifications: NotificationSettings,
    /// Bottom Status Bar visibility and per-segment display toggles.
    pub status_bar: StatusBarSettings,
    /// When `true`, hidden local Buddy sprite packs under `assets/packs/` are unlocked and visible in pickers and Settings.
    pub easter_egg_packs_unlocked: bool,
    /// When `true`, hides the quiet `+` add-ons button in the right drawer for purists (`false` by default).
    pub hide_uninstalled_addons: bool,
    /// When `true`, hides the `OwO Control` Context Tile in the right drawer (`false` by default).
    pub control_tile_hidden: bool,
    /// Visibility mode for the read-only `OwO Speak` `Dictation` right-drawer tab (`Auto` by default).
    pub speak_tab_mode: SpeakTabMode,
    /// Legacy boolean mirror synced with `speak_tab_mode == SpeakTabMode::Always`.
    pub speak_transcripts_tab: bool,
    /// Ghostty-compatible terminal typography, color scheme, cursor, layout, and input preferences.
    pub terminal: TerminalSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            icon_pack: IconPackId::default(),
            theme_preset: ThemePreset::default(),
            attention_color: None,
            show_inline_buddies: true,
            default_sidebar_mode: DefaultSidebarMode::default(),
            terminal_font_size_px: DEFAULT_TERMINAL_FONT_SIZE_PX,
            dangerously_skip_permissions: false,
            confirm_close_session: true,
            keep_alive_enabled: true,
            debug_mode: false,
            notifications: NotificationSettings::default(),
            status_bar: StatusBarSettings::default(),
            easter_egg_packs_unlocked: false,
            hide_uninstalled_addons: false,
            control_tile_hidden: false,
            speak_tab_mode: SpeakTabMode::Auto,
            speak_transcripts_tab: false,
            terminal: TerminalSettings::default(),
        }
    }
}

/// Typed domain errors returned while loading, parsing, or atomically saving `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsPersistenceError {
    /// Input JSON was malformed or violated the `settings.json` schema.
    Parse(String),
    /// Schema `version` number is not supported by this build.
    UnsupportedVersion(u64),
    /// Filesystem I/O failed while reading or atomically writing `settings.json`.
    Io {
        /// Short operation label identifying which filesystem step failed.
        context: String,
        /// Underlying OS error string captured for user/log display.
        message: String,
    },
}

impl SettingsPersistenceError {
    /// Constructs an `Io` error from a step label and underlying `std::io::Error`.
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for SettingsPersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(message) => write!(f, "invalid settings.json: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported settings.json schema version {version}")
            }
            Self::Io { context, message } => {
                write!(f, "settings.json I/O failed ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for SettingsPersistenceError {}

/// Computes the canonical macOS Application Support path for `settings.json` under `home_dir`.
pub fn default_settings_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_SETTINGS_RELATIVE_PATH)
}

/// Serializes `settings` into compact RFC 8259 JSON with a trailing newline.
pub fn serialize_app_settings(settings: &AppSettings) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "version".into(),
        JsonValue::Integer(i64::from(SETTINGS_SCHEMA_VERSION)),
    );
    root.insert(
        "icon_pack".into(),
        JsonValue::String(settings.icon_pack.slug().to_string()),
    );
    root.insert(
        "theme_preset".into(),
        JsonValue::String(settings.theme_preset.as_str().to_string()),
    );
    root.insert(
        "attention_color".into(),
        match settings.attention_color {
            Some(rgb) => JsonValue::String(format_hex_rgb_color(rgb)),
            None => JsonValue::Null,
        },
    );
    root.insert(
        "show_inline_buddies".into(),
        JsonValue::Bool(settings.show_inline_buddies),
    );
    root.insert(
        "default_sidebar_mode".into(),
        JsonValue::String(settings.default_sidebar_mode.slug().to_string()),
    );
    let synced_font_size_px = resolve_synced_terminal_font_size(
        settings.terminal_font_size_px,
        settings.terminal.font_size_px,
    );
    let mut synced_terminal = settings.terminal.sanitized();
    synced_terminal.font_size_px = synced_font_size_px;

    root.insert(
        "terminal_font_size_px".into(),
        JsonValue::Integer(i64::from(synced_font_size_px)),
    );
    root.insert(
        "dangerously_skip_permissions".into(),
        JsonValue::Bool(settings.dangerously_skip_permissions),
    );
    root.insert(
        "confirm_close_session".into(),
        JsonValue::Bool(settings.confirm_close_session),
    );
    root.insert(
        "keep_alive_enabled".into(),
        JsonValue::Bool(settings.keep_alive_enabled),
    );
    root.insert("debug_mode".into(), JsonValue::Bool(settings.debug_mode));
    root.insert(
        "notifications".into(),
        JsonValue::Object(notification_settings_to_json_map(&settings.notifications)),
    );
    root.insert(
        "status_bar".into(),
        JsonValue::Object(status_bar_settings_to_json_map(&settings.status_bar)),
    );
    root.insert(
        "easter_egg_packs_unlocked".into(),
        JsonValue::Bool(settings.easter_egg_packs_unlocked),
    );
    root.insert(
        "hide_uninstalled_addons".into(),
        JsonValue::Bool(settings.hide_uninstalled_addons),
    );
    root.insert(
        "control_tile_hidden".into(),
        JsonValue::Bool(settings.control_tile_hidden),
    );
    let synced_speak_mode =
        resolve_synced_speak_tab_mode(settings.speak_tab_mode, settings.speak_transcripts_tab);
    root.insert(
        "speak_tab_mode".into(),
        JsonValue::String(synced_speak_mode.slug().to_string()),
    );
    root.insert(
        "speak_transcripts_tab".into(),
        JsonValue::Bool(matches!(synced_speak_mode, SpeakTabMode::Always)),
    );
    root.insert(
        "terminal".into(),
        JsonValue::Object(terminal_settings_to_json_map(&synced_terminal)),
    );
    let mut serialized = JsonValue::Object(root).to_json_string();
    serialized.push('\n');
    serialized
}

/// Resolves the canonical `SpeakTabMode` mirrored between `speak_tab_mode` and legacy `speak_transcripts_tab` on save (`RULE-027`).
const fn resolve_synced_speak_tab_mode(mode: SpeakTabMode, legacy_flag: bool) -> SpeakTabMode {
    match mode {
        SpeakTabMode::Auto if legacy_flag => SpeakTabMode::Always,
        other => other,
    }
}

/// Resolves the canonical font size mirrored between legacy top-level `terminal_font_size_px`
/// and nested `terminal.font_size_px` on save (`RULE-027`).
const fn resolve_synced_terminal_font_size(top_level: u8, nested: u8) -> u8 {
    let clamped_top = clamp_terminal_font_size_px(top_level);
    let clamped_nested = clamp_terminal_font_size_px(nested);
    if clamped_nested != DEFAULT_TERMINAL_FONT_SIZE_PX {
        clamped_nested
    } else {
        clamped_top
    }
}

/// Serializes `StatusBarSettings` into a JSON field map shared by `settings.json` and MCP/CLI snapshots (`RULE-027`).
pub(crate) fn status_bar_settings_to_json_map(
    status_bar: &StatusBarSettings,
) -> BTreeMap<String, JsonValue> {
    let mut obj = BTreeMap::new();
    obj.insert("visible".into(), JsonValue::Bool(status_bar.visible));
    obj.insert(
        "show_context_window".into(),
        JsonValue::Bool(status_bar.show_context_window),
    );
    obj.insert(
        "show_5h_quota".into(),
        JsonValue::Bool(status_bar.show_5h_quota),
    );
    obj.insert(
        "show_7d_quota".into(),
        JsonValue::Bool(status_bar.show_7d_quota),
    );
    obj.insert("show_pace".into(), JsonValue::Bool(status_bar.show_pace));
    obj.insert(
        "show_subagents".into(),
        JsonValue::Bool(status_bar.show_subagents),
    );
    obj.insert(
        "show_folder".into(),
        JsonValue::Bool(status_bar.show_folder),
    );
    obj.insert(
        "show_audit_button".into(),
        JsonValue::Bool(status_bar.show_audit_button),
    );
    obj.insert(
        "show_system_summary".into(),
        JsonValue::Bool(status_bar.show_system_summary),
    );
    obj
}

/// Serializes `NotificationSettings` into a JSON field map shared by `settings.json` and MCP/CLI snapshots (`RULE-027`).
pub(crate) fn notification_settings_to_json_map(
    notifications: &NotificationSettings,
) -> BTreeMap<String, JsonValue> {
    let mut obj = BTreeMap::new();
    obj.insert(
        "toast_enabled".into(),
        JsonValue::Bool(notifications.toast_enabled),
    );
    obj.insert(
        "bell_enabled".into(),
        JsonValue::Bool(notifications.bell_enabled),
    );
    obj.insert(
        "auto_dismiss".into(),
        JsonValue::Bool(notifications.auto_dismiss),
    );
    obj.insert(
        "auto_dismiss_secs".into(),
        JsonValue::Integer(clamp_toast_auto_dismiss_secs(notifications.auto_dismiss_secs) as i64),
    );
    obj.insert(
        "notify_on_attention".into(),
        JsonValue::Bool(notifications.notify_on_attention),
    );
    obj.insert(
        "notify_on_error".into(),
        JsonValue::Bool(notifications.notify_on_error),
    );
    obj.insert(
        "notify_on_info".into(),
        JsonValue::Bool(notifications.notify_on_info),
    );
    obj.insert(
        "toast_info_color".into(),
        optional_hex_color_json(notifications.toast_info_color),
    );
    obj.insert(
        "toast_attention_color".into(),
        optional_hex_color_json(notifications.toast_attention_color),
    );
    obj.insert(
        "toast_error_color".into(),
        optional_hex_color_json(notifications.toast_error_color),
    );
    obj.insert(
        "toast_success_color".into(),
        optional_hex_color_json(notifications.toast_success_color),
    );
    obj
}

/// Encodes an optional 24-bit RGB override as `#RRGGBB` or JSON `null` (`RULE-027`).
fn optional_hex_color_json(color: Option<u32>) -> JsonValue {
    match color {
        Some(rgb) => JsonValue::String(format_hex_rgb_color(rgb)),
        None => JsonValue::Null,
    }
}

/// Parses an optional boolean field inside a `settings.json` object, falling back to `default` when omitted or `null`.
fn parse_optional_bool_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    default: bool,
) -> Result<bool, SettingsPersistenceError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::Bool(flag)) => Ok(*flag),
        Some(_) => Err(SettingsPersistenceError::Parse(format!(
            "`{key}` must be a boolean or null"
        ))),
    }
}

/// Parses an optional `#RRGGBB` hex color field inside a `settings.json` object, falling back to `default` when omitted or `null`.
fn parse_optional_hex_color_field(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    default: Option<u32>,
) -> Result<Option<u32>, SettingsPersistenceError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::String(raw)) => Ok(Some(parse_hex_rgb_color(raw).ok_or_else(|| {
            SettingsPersistenceError::Parse(format!("invalid `{key}` `{raw}` (expected #RRGGBB)"))
        })?)),
        Some(_) => Err(SettingsPersistenceError::Parse(format!(
            "`{key}` must be a #RRGGBB string or null"
        ))),
    }
}

/// Parses and validates the optional nested `notifications` object from `settings.json`.
fn parse_notification_settings(
    value: Option<&JsonValue>,
) -> Result<NotificationSettings, SettingsPersistenceError> {
    let defaults = NotificationSettings::default();
    let obj = match value {
        None | Some(JsonValue::Null) => return Ok(defaults),
        Some(JsonValue::Object(map)) => map,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`notifications` must be a JSON object or null".into(),
            ));
        }
    };

    let auto_dismiss_secs = match obj.get("auto_dismiss_secs") {
        None | Some(JsonValue::Null) => defaults.auto_dismiss_secs,
        Some(JsonValue::Integer(raw)) => {
            let clamped = (*raw).clamp(
                MIN_TOAST_AUTO_DISMISS_SECS as i64,
                MAX_TOAST_AUTO_DISMISS_SECS as i64,
            );
            clamped as u64
        }
        Some(JsonValue::Float(raw)) if raw.is_finite() => {
            let clamped = raw.round().clamp(
                MIN_TOAST_AUTO_DISMISS_SECS as f64,
                MAX_TOAST_AUTO_DISMISS_SECS as f64,
            );
            clamped as u64
        }
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`notifications.auto_dismiss_secs` must be a number or null".into(),
            ));
        }
    };

    Ok(NotificationSettings {
        toast_enabled: parse_optional_bool_field(obj, "toast_enabled", defaults.toast_enabled)?,
        bell_enabled: parse_optional_bool_field(obj, "bell_enabled", defaults.bell_enabled)?,
        auto_dismiss: parse_optional_bool_field(obj, "auto_dismiss", defaults.auto_dismiss)?,
        auto_dismiss_secs,
        notify_on_attention: parse_optional_bool_field(
            obj,
            "notify_on_attention",
            defaults.notify_on_attention,
        )?,
        notify_on_error: parse_optional_bool_field(
            obj,
            "notify_on_error",
            defaults.notify_on_error,
        )?,
        notify_on_info: parse_optional_bool_field(obj, "notify_on_info", defaults.notify_on_info)?,
        toast_info_color: parse_optional_hex_color_field(
            obj,
            "toast_info_color",
            defaults.toast_info_color,
        )?,
        toast_attention_color: parse_optional_hex_color_field(
            obj,
            "toast_attention_color",
            defaults.toast_attention_color,
        )?,
        toast_error_color: parse_optional_hex_color_field(
            obj,
            "toast_error_color",
            defaults.toast_error_color,
        )?,
        toast_success_color: parse_optional_hex_color_field(
            obj,
            "toast_success_color",
            defaults.toast_success_color,
        )?,
    })
}

/// Parses and validates the optional nested `status_bar` object from `settings.json`.
fn parse_status_bar_settings(
    value: Option<&JsonValue>,
) -> Result<StatusBarSettings, SettingsPersistenceError> {
    let defaults = StatusBarSettings::default();
    let obj = match value {
        None | Some(JsonValue::Null) => return Ok(defaults),
        Some(JsonValue::Object(map)) => map,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`status_bar` must be a JSON object or null".into(),
            ));
        }
    };

    Ok(StatusBarSettings {
        visible: parse_optional_bool_field(obj, "visible", defaults.visible)?,
        show_context_window: parse_optional_bool_field(
            obj,
            "show_context_window",
            defaults.show_context_window,
        )?,
        show_5h_quota: parse_optional_bool_field(obj, "show_5h_quota", defaults.show_5h_quota)?,
        show_7d_quota: parse_optional_bool_field(obj, "show_7d_quota", defaults.show_7d_quota)?,
        show_pace: parse_optional_bool_field(obj, "show_pace", defaults.show_pace)?,
        show_subagents: parse_optional_bool_field(obj, "show_subagents", defaults.show_subagents)?,
        show_folder: parse_optional_bool_field(obj, "show_folder", defaults.show_folder)?,
        show_audit_button: parse_optional_bool_field(
            obj,
            "show_audit_button",
            defaults.show_audit_button,
        )?,
        show_system_summary: parse_optional_bool_field(
            obj,
            "show_system_summary",
            defaults.show_system_summary,
        )?,
    })
}

/// Parses and validates a `settings.json` document into `AppSettings`.
///
/// Unknown root keys are ignored for forward compatibility and omitted or `null` fields fall back
/// to `AppSettings::default()`, while wrong types or unrecognized values return typed errors.
pub fn parse_app_settings(input: &str) -> Result<AppSettings, SettingsPersistenceError> {
    let parsed =
        parse_json(input).map_err(|err| SettingsPersistenceError::Parse(err.to_string()))?;
    let Some(root) = parsed.as_object() else {
        return Err(SettingsPersistenceError::Parse(
            "root value must be a JSON object".into(),
        ));
    };

    let version = root
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| {
            SettingsPersistenceError::Parse("missing or invalid integer `version` field".into())
        })?;
    if version != u64::from(SETTINGS_SCHEMA_VERSION) {
        return Err(SettingsPersistenceError::UnsupportedVersion(version));
    }

    let defaults = AppSettings::default();

    let icon_pack = match root.get("icon_pack") {
        None | Some(JsonValue::Null) => defaults.icon_pack,
        Some(JsonValue::String(raw)) => IconPackId::parse(raw)
            .map_err(|err| SettingsPersistenceError::Parse(err.to_string()))?,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`icon_pack` must be a string or null".into(),
            ));
        }
    };

    let theme_preset = match root.get("theme_preset") {
        None | Some(JsonValue::Null) => defaults.theme_preset,
        Some(JsonValue::String(raw)) => ThemePreset::parse(raw)
            .map_err(|err| SettingsPersistenceError::Parse(err.to_string()))?,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`theme_preset` must be a string or null".into(),
            ));
        }
    };

    let attention_color = match root.get("attention_color") {
        None | Some(JsonValue::Null) => defaults.attention_color,
        Some(JsonValue::String(raw)) => Some(parse_hex_rgb_color(raw).ok_or_else(|| {
            SettingsPersistenceError::Parse(format!(
                "invalid `attention_color` `{raw}` (expected #RRGGBB)"
            ))
        })?),
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`attention_color` must be a #RRGGBB string or null".into(),
            ));
        }
    };

    let show_inline_buddies = match root.get("show_inline_buddies") {
        None | Some(JsonValue::Null) => defaults.show_inline_buddies,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`show_inline_buddies` must be a boolean or null".into(),
            ));
        }
    };

    let default_sidebar_mode = match root.get("default_sidebar_mode") {
        None | Some(JsonValue::Null) => defaults.default_sidebar_mode,
        Some(JsonValue::String(raw)) => DefaultSidebarMode::parse(raw)?,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`default_sidebar_mode` must be a string or null".into(),
            ));
        }
    };

    let top_level_terminal_font_size_px = match root.get("terminal_font_size_px") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Integer(raw)) => {
            let min = i64::from(MIN_TERMINAL_FONT_SIZE_PX);
            let max = i64::from(MAX_TERMINAL_FONT_SIZE_PX);
            Some((*raw).clamp(min, max) as u8)
        }
        Some(JsonValue::Float(raw)) if raw.is_finite() => {
            let min = f64::from(MIN_TERMINAL_FONT_SIZE_PX);
            let max = f64::from(MAX_TERMINAL_FONT_SIZE_PX);
            Some(raw.round().clamp(min, max) as u8)
        }
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`terminal_font_size_px` must be a number or null".into(),
            ));
        }
    };

    let (mut terminal, nested_has_font_size) = match root.get("terminal") {
        None | Some(JsonValue::Null) => (TerminalSettings::default(), false),
        Some(JsonValue::Object(map)) => {
            let has_explicit_size = map
                .get("font_size_px")
                .is_some_and(|val| !matches!(val, JsonValue::Null));
            (parse_terminal_settings_json_map(map)?, has_explicit_size)
        }
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`terminal` must be a JSON object or null".into(),
            ));
        }
    };

    let terminal_font_size_px = if nested_has_font_size {
        terminal.font_size_px
    } else if let Some(legacy_size) = top_level_terminal_font_size_px {
        terminal.font_size_px = legacy_size;
        legacy_size
    } else {
        defaults.terminal_font_size_px
    };

    let dangerously_skip_permissions = match root.get("dangerously_skip_permissions") {
        None | Some(JsonValue::Null) => defaults.dangerously_skip_permissions,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`dangerously_skip_permissions` must be a boolean or null".into(),
            ));
        }
    };

    let confirm_close_session = match root.get("confirm_close_session") {
        None | Some(JsonValue::Null) => defaults.confirm_close_session,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`confirm_close_session` must be a boolean or null".into(),
            ));
        }
    };

    let keep_alive_enabled = match root.get("keep_alive_enabled") {
        None | Some(JsonValue::Null) => defaults.keep_alive_enabled,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`keep_alive_enabled` must be a boolean or null".into(),
            ));
        }
    };
    let debug_mode = parse_optional_bool_field(root, "debug_mode", defaults.debug_mode)?;
    let notifications = parse_notification_settings(root.get("notifications"))?;
    let status_bar = parse_status_bar_settings(root.get("status_bar"))?;
    let easter_egg_packs_unlocked = parse_optional_bool_field(
        root,
        "easter_egg_packs_unlocked",
        defaults.easter_egg_packs_unlocked,
    )?;
    let hide_uninstalled_addons = parse_optional_bool_field(
        root,
        "hide_uninstalled_addons",
        defaults.hide_uninstalled_addons,
    )?;
    let control_tile_hidden =
        parse_optional_bool_field(root, "control_tile_hidden", defaults.control_tile_hidden)?;
    let explicit_speak_tab_mode = match root.get("speak_tab_mode") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(raw)) => Some(
            SpeakTabMode::parse(raw)
                .map_err(|err| SettingsPersistenceError::Parse(err.to_string()))?,
        ),
        Some(_) => {
            return Err(SettingsPersistenceError::Parse(
                "`speak_tab_mode` must be a string or null".into(),
            ));
        }
    };
    let legacy_speak_transcripts_tab = parse_optional_bool_field(
        root,
        "speak_transcripts_tab",
        defaults.speak_transcripts_tab,
    )?;
    let speak_tab_mode = match explicit_speak_tab_mode {
        Some(mode) => mode,
        None if legacy_speak_transcripts_tab => SpeakTabMode::Always,
        None => SpeakTabMode::Auto,
    };
    let speak_transcripts_tab = matches!(speak_tab_mode, SpeakTabMode::Always);

    Ok(AppSettings {
        icon_pack,
        theme_preset,
        attention_color,
        show_inline_buddies,
        default_sidebar_mode,
        terminal_font_size_px,
        dangerously_skip_permissions,
        confirm_close_session,
        keep_alive_enabled,
        debug_mode,
        notifications,
        status_bar,
        easter_egg_packs_unlocked,
        hide_uninstalled_addons,
        control_tile_hidden,
        speak_tab_mode,
        speak_transcripts_tab,
        terminal,
    })
}

/// Loads and parses `settings.json` from `path`, falling back for 1 release to
/// `~/Library/Application Support/owo-mux/settings.json` when `path` is canonical and absent (`PROG-074`).
pub fn load_app_settings(path: &Path) -> Result<Option<AppSettings>, SettingsPersistenceError> {
    match load_app_settings_exact(path)? {
        Some(settings) => Ok(Some(settings)),
        None => match legacy_app_support_fallback_path(path) {
            Some(legacy_path) => load_app_settings_exact(&legacy_path),
            None => Ok(None),
        },
    }
}

/// Loads and parses `settings.json` from an exact `path`, rejecting symlinks and non-regular files.
fn load_app_settings_exact(path: &Path) -> Result<Option<AppSettings>, SettingsPersistenceError> {
    let Some(raw) = read_regular_text_file_if_exists(path, "settings.json")
        .map_err(|(context, err)| SettingsPersistenceError::io(context, &err))?
    else {
        return Ok(None);
    };
    parse_app_settings(&raw).map(Some)
}

/// Infers the OwO config directory paired with `settings_path`, honoring `$OWO_CONFIG_DIR` / `$XDG_CONFIG_HOME` for the active `$HOME` while keeping arbitrary test paths isolated.
fn infer_owo_config_dir_for_settings_path(settings_path: &Path) -> Option<PathBuf> {
    if let Ok(env_home) = std::env::var("HOME") {
        let trimmed = env_home.trim();
        if !trimmed.is_empty() {
            let home = Path::new(trimmed);
            if default_settings_path(home) == settings_path
                || home.join(LEGACY_SETTINGS_RELATIVE_PATH) == settings_path
            {
                return default_owo_config_dir();
            }
        }
    }
    for rel_path in [
        DEFAULT_SETTINGS_RELATIVE_PATH,
        LEGACY_SETTINGS_RELATIVE_PATH,
    ] {
        let rel_components = Path::new(rel_path).components().count();
        if settings_path.ends_with(rel_path) {
            let mut base = settings_path;
            for _ in 0..rel_components {
                base = base.parent()?;
            }
            if base.is_absolute()
                && base != Path::new("/")
                && !base
                    .components()
                    .any(|component| matches!(component, Component::ParentDir))
            {
                return Some(base.join(".config").join("owo"));
            }
        }
    }
    None
}

/// Loads `settings.json` with graceful fallback and overlays `[theme].preset` from `owo_config_dir/owo.toml` -> `mux.toml` -> `settings.json` -> `ThemePreset::OwoBrass`.
pub fn load_app_settings_or_default_with_config_dir(
    path: &Path,
    owo_config_dir: Option<&Path>,
) -> (AppSettings, Option<SettingsPersistenceError>) {
    let (mut settings, err) = match load_app_settings(path) {
        Ok(Some(settings)) => (settings, None),
        Ok(None) => (AppSettings::default(), None),
        Err(err) => (AppSettings::default(), Some(err)),
    };
    if let Some(config_dir) = owo_config_dir {
        let (shared_preset, shared_err) = load_theme_preset_from_config_dir(config_dir);
        if let Some(shared_err) = shared_err {
            eprintln!(
                "owo-mux: failed to load shared theme preset from {}: {shared_err}; falling back",
                config_dir.display()
            );
        }
        if let Some(preset) = shared_preset {
            settings.theme_preset = preset;
        }
    }
    (settings, err)
}

/// Loads `settings.json` with graceful fallback to `AppSettings::default()` on missing or corrupt files (`PROG-074`).
///
/// When `path` targets a standard `<home>/Library/Application Support/owo/mux/settings.json` location,
/// also honors `[theme].preset` from `~/.config/owo/owo.toml` (`$OWO_CONFIG_DIR` / `$XDG_CONFIG_HOME/owo`)
/// with graceful fallback to `mux.toml`, `settings.json`, and `ThemePreset::OwoBrass`.
pub fn load_app_settings_or_default(
    path: &Path,
) -> (AppSettings, Option<SettingsPersistenceError>) {
    let config_dir = infer_owo_config_dir_for_settings_path(path);
    load_app_settings_or_default_with_config_dir(path, config_dir.as_deref())
}

/// Writes `settings` atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub fn save_app_settings_atomic(
    path: &Path,
    settings: &AppSettings,
) -> Result<(), SettingsPersistenceError> {
    let payload = serialize_app_settings(settings);
    write_text_file_atomic(path, &payload)
        .map_err(|(context, err)| SettingsPersistenceError::io(context, &err))
}
