//! Pure-Rust OwO Terminal S1-Audio (V3) hardware state bridge configuration, aggregate state
//! mapping, Wire Protocol v1 COBS + CRC-16/CCITT-FALSE codec, and port trait seam (`MUX-06`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::domain::{Session, SessionId, SessionStatus};
use crate::error::CoreError;
use crate::host_config::{
    OwoMuxConfig, read_default_config_with_fallback, warn_legacy_config_once,
};
use crate::json::{JsonValue, parse_json};
use crate::tickets::{parse_toml_key, parse_toml_string, split_toml_key_value, strip_toml_comment};

/// Wire Protocol v1 version byte matching `owo-terminal/docs/PROTOCOL.md`.
pub const OWO_PROTOCOL_VERSION_V1: u8 = 0x01;
/// Fixed header length in bytes (`version`, `frame_type`, big-endian `seq`).
pub const OWO_PROTOCOL_HEADER_BYTES: usize = 4;
/// Trailing big-endian `CRC-16/CCITT-FALSE` length in bytes.
pub const OWO_PROTOCOL_CRC_BYTES: usize = 2;
/// Minimum unencoded raw frame size (`4`-byte header + `2`-byte CRC).
pub const OWO_PROTOCOL_MIN_RAW_FRAME_BYTES: usize =
    OWO_PROTOCOL_HEADER_BYTES + OWO_PROTOCOL_CRC_BYTES;
/// Maximum unencoded raw frame size (`4096` bytes per `PROTOCOL.md` §2).
pub const OWO_PROTOCOL_MAX_RAW_FRAME_BYTES: usize = 4096;
/// Maximum JSON or binary payload bytes inside a single raw frame (`4096 - 6 = 4090`).
pub const OWO_PROTOCOL_MAX_PAYLOAD_BYTES: usize =
    OWO_PROTOCOL_MAX_RAW_FRAME_BYTES - OWO_PROTOCOL_MIN_RAW_FRAME_BYTES;
/// Canonical COBS worst-case wire length excluding the trailing `0x00` delimiter (`4096 + ceil(4096 / 254)`).
pub const OWO_PROTOCOL_MAX_COBS_BYTES: usize =
    OWO_PROTOCOL_MAX_RAW_FRAME_BYTES + OWO_PROTOCOL_MAX_RAW_FRAME_BYTES.div_ceil(254);
/// Wire packet delimiter byte (`0x00`) terminating every COBS frame.
pub const OWO_PROTOCOL_FRAME_DELIMITER: u8 = 0x00;

/// CRC-16/CCITT-FALSE polynomial (`0x1021`).
pub const OWO_CRC16_POLYNOMIAL: u16 = 0x1021;
/// CRC-16/CCITT-FALSE initial register value (`0xFFFF`).
pub const OWO_CRC16_INITIAL_VALUE: u16 = 0xFFFF;

/// Maximum UTF-8 byte length allowed for `avatar.set` `subtitle` (`PROTOCOL.md` §5.2).
pub const OWO_AVATAR_SUBTITLE_MAX_BYTES: usize = 64;
/// Maximum `avatar.set` `duration_ms` value accepted by firmware (`0..=2_147_483_647` per `PROTOCOL.md` §5.2).
pub const OWO_TIMER_MAX_DURATION_MS: u32 = i32::MAX as u32;
/// Maximum `audio_volume`, `rgb_brightness`, and `rgb_speed` percentage value (`0..=100`).
pub const OWO_PROTOCOL_MAX_PERCENT: u8 = 100;

/// Espressif native USB CDC Vendor ID (`Hub Port 2`, Wire Protocol v1 runtime port).
pub const OWO_USB_ESPRESSIF_VENDOR_ID: u16 = 0x303A;
/// Silicon Labs CP2102N Vendor ID (`Hub Port 3`, UART0 flashing port — excluded from auto-discovery).
pub const OWO_USB_SILABS_CP2102N_VENDOR_ID: u16 = 0x10C4;
/// Nominal baud rate accepted for API compatibility on native USB CDC (`115200 8N1`).
pub const OWO_USB_DEFAULT_BAUD_RATE: u32 = 115_200;

/// Default idle timeout in seconds before transitioning from `idle` to `sleeping` (`10` minutes).
pub const DEFAULT_BRIDGE_SLEEP_AFTER_SECS: u64 = 600;
/// Minimum allowed `sleep_after_secs` value (`1` second).
pub const MIN_BRIDGE_SLEEP_AFTER_SECS: u64 = 1;
/// Maximum allowed `sleep_after_secs` value (`24` hours).
pub const MAX_BRIDGE_SLEEP_AFTER_SECS: u64 = 86_400;

/// Default worker coalesce debounce window in milliseconds (`150 ms`).
pub const DEFAULT_BRIDGE_DEBOUNCE_MS: u64 = 150;
/// Maximum allowed worker coalesce debounce window in milliseconds (`5 s`).
pub const MAX_BRIDGE_DEBOUNCE_MS: u64 = 5_000;

/// Default initial USB reconnect backoff in milliseconds (`1 s`).
pub const DEFAULT_BRIDGE_RECONNECT_INITIAL_MS: u64 = 1_000;
/// Minimum allowed initial USB reconnect backoff in milliseconds (`100 ms`).
pub const MIN_BRIDGE_RECONNECT_INITIAL_MS: u64 = 100;
/// Maximum allowed initial USB reconnect backoff in milliseconds (`60 s`).
pub const MAX_BRIDGE_RECONNECT_INITIAL_MS: u64 = 60_000;

/// Default maximum USB reconnect backoff in milliseconds (`30 s`).
pub const DEFAULT_BRIDGE_RECONNECT_MAX_MS: u64 = 30_000;
/// Maximum allowed upper reconnect backoff ceiling in milliseconds (`5` minutes).
pub const MAX_BRIDGE_RECONNECT_MAX_MS: u64 = 300_000;

/// Transient `happy` avatar duration in milliseconds after a clean `Running -> Stopped` transition.
pub const HAPPY_TRANSIENT_DURATION_MS: u64 = 4_000;

/// Maximum UTF-8 byte length allowed for a configured `serial_port` path.
const MAX_SERIAL_PORT_PATH_BYTES: usize = 256;

/// `tokens.json` `states.idle` accent hex (`Idle Violet`).
pub const OWO_TOKEN_IDLE_HEX: &str = "#7C5CFF";
/// `tokens.json` `states.thinking` accent hex (`Telemetry Cyan`).
pub const OWO_TOKEN_THINKING_HEX: &str = "#39C5CF";
/// `tokens.json` `states.working` accent hex (`Working Amber`).
pub const OWO_TOKEN_WORKING_HEX: &str = "#E3B341";
/// `tokens.json` `states.happy` accent hex (`Status Green`).
pub const OWO_TOKEN_HAPPY_HEX: &str = "#56D364";
/// `tokens.json` `states.alert` accent hex (`Alert Coral`).
pub const OWO_TOKEN_ALERT_HEX: &str = "#FF6A5C";
/// `tokens.json` `states.sleeping` accent hex (`Sleeping Indigo`).
pub const OWO_TOKEN_SLEEPING_HEX: &str = "#282A5C";

/// Optional `[terminal_bridge]` configuration parsed from `~/.config/owo/mux.toml`.
///
/// Fails closed by default (`enabled = false`) so unconfigured installations spawn zero threads,
/// perform zero IOKit/serial probes, and add zero idle wakeups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBridgeConfig {
    /// Explicit opt-in flag (`false` by default).
    pub enabled: bool,
    /// Optional explicit POSIX serial device path; when `None`, auto-discovers Espressif `VID 0x303A`.
    pub serial_port: Option<String>,
    /// Whether state-edge updates trigger built-in OwO Terminal Foley audio cues (`true` by default).
    pub foley_enabled: bool,
    /// Whether state-edge updates sync the coplanar SK6812MINI-E RGB accent (`true` by default).
    pub rgb_sync: bool,
    /// Seconds of cockpit inactivity before transitioning from `idle` to `sleeping` (`600` default).
    pub sleep_after_secs: u64,
    /// Coalescing debounce interval in milliseconds for non-urgent updates on the background worker.
    pub debounce_ms: u64,
    /// Initial reconnect backoff delay in milliseconds when the USB device is disconnected.
    pub reconnect_initial_ms: u64,
    /// Maximum exponential reconnect backoff delay in milliseconds when disconnected.
    pub reconnect_max_ms: u64,
}

impl Default for TerminalBridgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            serial_port: None,
            foley_enabled: true,
            rgb_sync: true,
            sleep_after_secs: DEFAULT_BRIDGE_SLEEP_AFTER_SECS,
            debounce_ms: DEFAULT_BRIDGE_DEBOUNCE_MS,
            reconnect_initial_ms: DEFAULT_BRIDGE_RECONNECT_INITIAL_MS,
            reconnect_max_ms: DEFAULT_BRIDGE_RECONNECT_MAX_MS,
        }
    }
}

impl TerminalBridgeConfig {
    /// Resolves the canonical config path via `OwoMuxConfig::default_path()` (`RULE-027`).
    pub fn default_config_path() -> Option<PathBuf> {
        OwoMuxConfig::default_path()
    }

    /// Loads `[terminal_bridge]` from the unified OwO Mux config path with 1-release fallback to the legacy path.
    pub fn load_default() -> Result<Self, CoreError> {
        let Some(primary) = Self::default_config_path() else {
            return Ok(Self::default());
        };
        let legacy = OwoMuxConfig::legacy_default_path();
        let (config, used_legacy) = Self::load_from_paths(&primary, legacy.as_deref())?;
        if used_legacy {
            warn_legacy_config_once();
        }
        Ok(config)
    }

    /// Loads `[terminal_bridge]` from `primary` with optional fallback to `legacy` (`RULE-027`).
    pub fn load_from_paths(
        primary: &Path,
        legacy: Option<&Path>,
    ) -> Result<(Self, bool), CoreError> {
        match read_default_config_with_fallback(primary, legacy) {
            Ok(Some(loaded)) => {
                let parsed = Self::parse_toml(&loaded.content)?;
                Ok((parsed, loaded.used_legacy))
            }
            Ok(None) => Ok((Self::default(), false)),
            Err((path, err)) => Err(CoreError::backend(
                "load terminal_bridge config",
                format!("failed to read {}: {err}", path.display()),
            )),
        }
    }

    /// Parses and strictly validates the optional `[terminal_bridge]` table from `toml_source` (`PROG-075`).
    pub fn parse_toml(toml_source: &str) -> Result<Self, CoreError> {
        let mut config = Self::default();
        let mut in_section = false;
        let mut seen_section = false;
        let mut seen_keys: HashSet<String> = HashSet::new();

        for (index, raw_line) in toml_source.lines().enumerate() {
            let line_number = index + 1;
            let stripped = strip_toml_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }

            if let Some(after_open) = stripped.strip_prefix('[') {
                if !in_section && stripped.ends_with(',') {
                    continue;
                }
                if let Some(after_double) = after_open.strip_prefix('[') {
                    let Some(array_inner) = after_double.strip_suffix("]]") else {
                        if in_section
                            || is_terminal_bridge_header(
                                after_double.trim().trim_end_matches(']').trim(),
                            )
                        {
                            return Err(CoreError::InvalidConfig {
                                key: format!("line {line_number}"),
                                message: format!(
                                    "unclosed array table header at line {line_number}"
                                ),
                            });
                        }
                        continue;
                    };
                    if is_terminal_bridge_header(array_inner.trim()) {
                        return Err(CoreError::InvalidConfig {
                            key: "terminal_bridge".to_string(),
                            message: format!(
                                "`[[terminal_bridge]]` is not valid; use `[terminal_bridge]` at line {line_number}"
                            ),
                        });
                    }
                    in_section = false;
                    continue;
                }

                let Some(section_inner) = after_open.strip_suffix(']') else {
                    if in_section || is_terminal_bridge_header(after_open.trim()) {
                        return Err(CoreError::InvalidConfig {
                            key: format!("line {line_number}"),
                            message: format!("unclosed table header at line {line_number}"),
                        });
                    }
                    continue;
                };

                if is_terminal_bridge_header(section_inner.trim()) {
                    if seen_section {
                        return Err(CoreError::InvalidConfig {
                            key: "terminal_bridge".to_string(),
                            message: format!(
                                "duplicate `[terminal_bridge]` section at line {line_number}"
                            ),
                        });
                    }
                    seen_section = true;
                    in_section = true;
                } else {
                    in_section = false;
                }
                continue;
            }

            if !in_section {
                continue;
            }

            let Some((raw_key, raw_value)) = split_toml_key_value(stripped) else {
                return Err(CoreError::InvalidConfig {
                    key: "terminal_bridge".to_string(),
                    message: format!("expected `key = value` entry at line {line_number}"),
                });
            };
            let key = parse_toml_key(raw_key, line_number)?;
            if !seen_keys.insert(key.clone()) {
                return Err(CoreError::InvalidConfig {
                    key: format!("terminal_bridge.{key}"),
                    message: format!(
                        "duplicate key `{key}` in [terminal_bridge] at line {line_number}"
                    ),
                });
            }

            match key.as_str() {
                "enabled" => {
                    config.enabled =
                        parse_bool_value(raw_value, "terminal_bridge.enabled", line_number)?;
                }
                "serial_port" => {
                    let parsed =
                        parse_toml_string(raw_value, "terminal_bridge.serial_port", line_number)?;
                    validate_serial_port_path(&parsed)?;
                    config.serial_port = Some(parsed);
                }
                "foley_enabled" => {
                    config.foley_enabled =
                        parse_bool_value(raw_value, "terminal_bridge.foley_enabled", line_number)?;
                }
                "rgb_sync" => {
                    config.rgb_sync =
                        parse_bool_value(raw_value, "terminal_bridge.rgb_sync", line_number)?;
                }
                "sleep_after_secs" => {
                    config.sleep_after_secs = parse_u64_value(
                        raw_value,
                        "terminal_bridge.sleep_after_secs",
                        line_number,
                    )?;
                }
                "debounce_ms" => {
                    config.debounce_ms =
                        parse_u64_value(raw_value, "terminal_bridge.debounce_ms", line_number)?;
                }
                "reconnect_initial_ms" => {
                    config.reconnect_initial_ms = parse_u64_value(
                        raw_value,
                        "terminal_bridge.reconnect_initial_ms",
                        line_number,
                    )?;
                }
                "reconnect_max_ms" => {
                    config.reconnect_max_ms = parse_u64_value(
                        raw_value,
                        "terminal_bridge.reconnect_max_ms",
                        line_number,
                    )?;
                }
                other => {
                    return Err(CoreError::InvalidConfig {
                        key: format!("terminal_bridge.{other}"),
                        message: format!(
                            "unknown key `{other}` in [terminal_bridge] at line {line_number}"
                        ),
                    });
                }
            }
        }

        config.validate()?;
        Ok(config)
    }

    /// Validates all numeric bounds and optional `serial_port` safety invariants (`PROG-075`).
    pub fn validate(&self) -> Result<(), CoreError> {
        if let Some(ref port) = self.serial_port {
            validate_serial_port_path(port)?;
        }
        if !(MIN_BRIDGE_SLEEP_AFTER_SECS..=MAX_BRIDGE_SLEEP_AFTER_SECS)
            .contains(&self.sleep_after_secs)
        {
            return Err(CoreError::InvalidConfig {
                key: "terminal_bridge.sleep_after_secs".to_string(),
                message: format!(
                    "must be in {MIN_BRIDGE_SLEEP_AFTER_SECS}..={MAX_BRIDGE_SLEEP_AFTER_SECS}"
                ),
            });
        }
        if self.debounce_ms > MAX_BRIDGE_DEBOUNCE_MS {
            return Err(CoreError::InvalidConfig {
                key: "terminal_bridge.debounce_ms".to_string(),
                message: format!("must be <= {MAX_BRIDGE_DEBOUNCE_MS}"),
            });
        }
        if !(MIN_BRIDGE_RECONNECT_INITIAL_MS..=MAX_BRIDGE_RECONNECT_INITIAL_MS)
            .contains(&self.reconnect_initial_ms)
        {
            return Err(CoreError::InvalidConfig {
                key: "terminal_bridge.reconnect_initial_ms".to_string(),
                message: format!(
                    "must be in {MIN_BRIDGE_RECONNECT_INITIAL_MS}..={MAX_BRIDGE_RECONNECT_INITIAL_MS}"
                ),
            });
        }
        if self.reconnect_max_ms < self.reconnect_initial_ms
            || self.reconnect_max_ms > MAX_BRIDGE_RECONNECT_MAX_MS
        {
            return Err(CoreError::InvalidConfig {
                key: "terminal_bridge.reconnect_max_ms".to_string(),
                message: format!(
                    "must be in {}..={MAX_BRIDGE_RECONNECT_MAX_MS}",
                    self.reconnect_initial_ms
                ),
            });
        }
        Ok(())
    }
}

/// Returns `true` when `header` identifies the `[terminal_bridge]` TOML table.
fn is_terminal_bridge_header(header: &str) -> bool {
    matches!(
        header,
        "terminal_bridge" | "\"terminal_bridge\"" | "'terminal_bridge'"
    )
}

/// Parses a strict TOML boolean (`true` or `false`).
fn parse_bool_value(raw: &str, key: &str, line_number: usize) -> Result<bool, CoreError> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!(
                "expected boolean (`true` or `false`), got `{other}` at line {line_number}"
            ),
        }),
    }
}

/// Parses a strict non-negative base-10 TOML integer (supporting optional `_` separators).
fn parse_u64_value(raw: &str, key: &str, line_number: usize) -> Result<u64, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('_')
        || trimmed.ends_with('_')
        || trimmed.contains("__")
    {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("invalid unsigned integer `{trimmed}` at line {line_number}"),
        });
    }
    let normalized: String = trimmed.chars().filter(|ch| *ch != '_').collect();
    if normalized.is_empty() || !normalized.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("expected unsigned integer, got `{trimmed}` at line {line_number}"),
        });
    }
    normalized
        .parse::<u64>()
        .map_err(|err| CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("invalid unsigned integer `{trimmed}` at line {line_number}: {err}"),
        })
}

/// Validates an explicit `serial_port` path against traversal, control chars, and non-absolute paths.
fn validate_serial_port_path(port: &str) -> Result<(), CoreError> {
    if port.is_empty() || port.len() > MAX_SERIAL_PORT_PATH_BYTES {
        return Err(CoreError::InvalidConfig {
            key: "terminal_bridge.serial_port".to_string(),
            message: format!("must be 1..={MAX_SERIAL_PORT_PATH_BYTES} bytes"),
        });
    }
    if port.trim() != port || port.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(CoreError::InvalidConfig {
            key: "terminal_bridge.serial_port".to_string(),
            message: "must not contain leading/trailing whitespace or control characters"
                .to_string(),
        });
    }
    if !port.starts_with('/') {
        return Err(CoreError::InvalidConfig {
            key: "terminal_bridge.serial_port".to_string(),
            message: "must be an absolute POSIX device path starting with '/'".to_string(),
        });
    }
    if Path::new(port)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CoreError::InvalidConfig {
            key: "terminal_bridge.serial_port".to_string(),
            message: "must not contain '..' path traversal components".to_string(),
        });
    }
    Ok(())
}

/// Canonical 6 OwO Terminal S1-Audio avatar states (`owo-terminal/docs/PROTOCOL.md` §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwOAvatarState {
    Idle,
    Thinking,
    Working,
    Happy,
    Alert,
    Sleeping,
}

impl OwOAvatarState {
    /// Wire string identifier accepted by `avatar.set`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Thinking => "thinking",
            Self::Working => "working",
            Self::Happy => "happy",
            Self::Alert => "alert",
            Self::Sleeping => "sleeping",
        }
    }
}

/// Built-in stock Foley audio clip IDs supported by OwO Terminal S1-Audio (`PROTOCOL.md` §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwOFoleyClip {
    ClickConfirm,
    ChimeSoft,
    PulseThink,
    DingHappy,
    ToneAlert,
    WhooshSleep,
}

impl OwOFoleyClip {
    /// Wire string identifier accepted by `foley.play` and `avatar.set`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClickConfirm => "click_confirm",
            Self::ChimeSoft => "chime_soft",
            Self::PulseThink => "pulse_think",
            Self::DingHappy => "ding_happy",
            Self::ToneAlert => "tone_alert",
            Self::WhooshSleep => "whoosh_sleep",
        }
    }
}

/// Ambient SK6812MINI-E RGB animation modes supported by `rgb.set` (`PROTOCOL.md` §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwORgbMode {
    FollowAvatar,
    Breathe,
    Pulse,
    Solid,
    PadSync,
    UwuMatch,
    Off,
}

impl OwORgbMode {
    /// Wire string identifier accepted by `rgb.set`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FollowAvatar => "follow_avatar",
            Self::Breathe => "breathe",
            Self::Pulse => "pulse",
            Self::Solid => "solid",
            Self::PadSync => "pad_sync",
            Self::UwuMatch => "uwu_match",
            Self::Off => "off",
        }
    }
}

/// Distinguishes active post-Enter LLM thinking grace from active streaming work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveRunningPhase {
    /// Active `Running` session is emitting output or running tools.
    #[default]
    Working,
    /// Active `Running` session is inside post-Enter grace awaiting the first token burst.
    Thinking,
}

/// One aggregated, privacy-preserving hardware update ready for Wire Protocol v1 encoding.
///
/// Strictly contains aggregate OwO state enum, aggregate count subtitle (`<= 64` UTF-8 bytes),
/// optional built-in Foley cue, and `tokens.json` RGB hex accent — never terminal output, prompts,
/// repo names, or filenames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBridgeUpdate {
    /// Aggregate OwO Terminal avatar state.
    pub state: OwOAvatarState,
    /// Compact aggregate-only UTF-8 subtitle (`<= 64` bytes).
    pub subtitle: String,
    /// Persistence duration in milliseconds (`0` = persistent, `> 0` = auto-revert timer).
    pub duration_ms: u32,
    /// Optional built-in Foley clip fired on this edge transition.
    pub foley: Option<OwOFoleyClip>,
    /// Matching `tokens.json` `#RRGGBB` accent color for coplanar SK6812MINI-E RGB sync.
    pub rgb_hex: &'static str,
}

impl TerminalBridgeUpdate {
    /// Returns `true` when steady-state visual fields match `other` (ignoring edge-only Foley cues).
    fn visual_eq(&self, other: &Self) -> bool {
        self.state == other.state
            && self.subtitle == other.subtitle
            && self.duration_ms == other.duration_ms
            && self.rgb_hex == other.rgb_hex
    }
}

/// Pure immutable snapshot tracking prior bridge state for edge detection, transient `happy`
/// expiry, `sleep_after_secs` idle timeout, and zero-frame steady-state deduplication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBridgeSnapshot {
    /// Configured idle-to-sleeping threshold in seconds.
    pub sleep_after_secs: u64,
    /// Last emitted hardware update used for steady-state deduplication.
    pub last_update: Option<TerminalBridgeUpdate>,
    /// Previous per-session statuses used to detect clean `Running -> Stopped` completions.
    pub previous_statuses: BTreeMap<SessionId, SessionStatus>,
    /// Monotonic timestamp (ms) of the last non-idle cockpit activity.
    pub last_activity_ms: Option<u64>,
    /// Monotonic expiry timestamp (ms) for a transient `happy` completion celebration.
    pub happy_until_ms: Option<u64>,
    /// Active `Running` session phase hint used by `derive_terminal_bridge_state`.
    pub active_running_phase: ActiveRunningPhase,
}

impl Default for TerminalBridgeSnapshot {
    fn default() -> Self {
        Self::with_sleep_after_secs(DEFAULT_BRIDGE_SLEEP_AFTER_SECS)
    }
}

impl TerminalBridgeSnapshot {
    /// Creates an initial empty snapshot configured with `sleep_after_secs`.
    pub fn with_sleep_after_secs(sleep_after_secs: u64) -> Self {
        Self {
            sleep_after_secs: sleep_after_secs.max(MIN_BRIDGE_SLEEP_AFTER_SECS),
            last_update: None,
            previous_statuses: BTreeMap::new(),
            last_activity_ms: None,
            happy_until_ms: None,
            active_running_phase: ActiveRunningPhase::Working,
        }
    }

    /// Returns the next monotonic millisecond deadline when time-based bridge state (`happy` expiry
    /// or `idle -> sleeping`) can transition, or `None` when no future wakeup is needed.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        if let Some(until) = self.happy_until_ms {
            return Some(until);
        }
        let is_idle = self
            .last_update
            .as_ref()
            .is_some_and(|update| update.state == OwOAvatarState::Idle);
        if is_idle {
            return self
                .last_activity_ms
                .map(|last| last.saturating_add(self.sleep_after_secs.saturating_mul(1_000)));
        }
        None
    }
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes without splitting any Unicode scalar value.
pub fn truncate_subtitle_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = 0;
    for (idx, ch) in text.char_indices() {
        let next_end = idx + ch.len_utf8();
        if next_end > max_bytes {
            break;
        }
        end = next_end;
    }
    text[..end].to_string()
}

/// Pure aggregate state transition returning `(next_snapshot, Option<TerminalBridgeUpdate>)`.
///
/// Priority order (`MUX-06`):
/// 1. Any `Error` -> `alert` (`tone_alert`, `#FF6A5C`)
/// 2. Any `NeedsAttention` -> `alert` (`chime_soft`, `#E3B341`)
/// 3. Active `Running` in post-Enter grace (without recent burst) -> `thinking` (`pulse_think`, `#39C5CF`);
///    any other `Running` -> `working` (silent, `#E3B341`)
/// 4. Clean `Running -> Stopped` transition -> transient `happy` (`4 s`, `ding_happy`, `#56D364`)
/// 5. Idle within `sleep_after_secs` -> `idle` (silent, `#7C5CFF`)
/// 6. Idle past `sleep_after_secs` -> `sleeping` (`whoosh_sleep`, `#282A5C`)
pub fn advance_terminal_bridge_state(
    sessions: &[Session],
    active_id: Option<SessionId>,
    active_running_phase: ActiveRunningPhase,
    now_ms: u64,
    prev: &TerminalBridgeSnapshot,
) -> (TerminalBridgeSnapshot, Option<TerminalBridgeUpdate>) {
    let mut error_count: usize = 0;
    let mut attention_count: usize = 0;
    let mut running_count: usize = 0;
    let mut active_is_running = false;
    let mut clean_running_to_stopped = false;
    let mut next_statuses = BTreeMap::new();

    for session in sessions {
        next_statuses.insert(session.id, session.status);
        match session.status {
            SessionStatus::Error => error_count += 1,
            SessionStatus::NeedsAttention => attention_count += 1,
            SessionStatus::Running => {
                running_count += 1;
                if active_id == Some(session.id) {
                    active_is_running = true;
                }
            }
            SessionStatus::Stopped => {
                if prev.previous_statuses.get(&session.id) == Some(&SessionStatus::Running) {
                    clean_running_to_stopped = true;
                }
            }
        }
    }

    let mut next_last_activity_ms = prev.last_activity_ms;
    let mut next_happy_until_ms = prev.happy_until_ms;

    let mut candidate = if error_count > 0 {
        next_last_activity_ms = Some(now_ms);
        next_happy_until_ms = None;
        let subtitle = format_error_subtitle(error_count, attention_count, running_count);
        TerminalBridgeUpdate {
            state: OwOAvatarState::Alert,
            subtitle,
            duration_ms: 0,
            foley: Some(OwOFoleyClip::ToneAlert),
            rgb_hex: OWO_TOKEN_ALERT_HEX,
        }
    } else if attention_count > 0 {
        next_last_activity_ms = Some(now_ms);
        next_happy_until_ms = None;
        let subtitle = format_attention_subtitle(attention_count, running_count);
        TerminalBridgeUpdate {
            state: OwOAvatarState::Alert,
            subtitle,
            duration_ms: 0,
            foley: Some(OwOFoleyClip::ChimeSoft),
            rgb_hex: OWO_TOKEN_WORKING_HEX,
        }
    } else if running_count > 0 {
        next_last_activity_ms = Some(now_ms);
        next_happy_until_ms = None;
        if active_is_running && active_running_phase == ActiveRunningPhase::Thinking {
            let subtitle = if running_count > 1 {
                format!("Thinking · {running_count} running")
            } else {
                "Thinking".to_string()
            };
            TerminalBridgeUpdate {
                state: OwOAvatarState::Thinking,
                subtitle: truncate_subtitle_utf8(&subtitle, OWO_AVATAR_SUBTITLE_MAX_BYTES),
                duration_ms: 0,
                foley: Some(OwOFoleyClip::PulseThink),
                rgb_hex: OWO_TOKEN_THINKING_HEX,
            }
        } else {
            let subtitle = format!("{running_count} working");
            TerminalBridgeUpdate {
                state: OwOAvatarState::Working,
                subtitle: truncate_subtitle_utf8(&subtitle, OWO_AVATAR_SUBTITLE_MAX_BYTES),
                duration_ms: 0,
                foley: None,
                rgb_hex: OWO_TOKEN_WORKING_HEX,
            }
        }
    } else if clean_running_to_stopped {
        next_last_activity_ms = Some(now_ms);
        next_happy_until_ms = Some(now_ms.saturating_add(HAPPY_TRANSIENT_DURATION_MS));
        TerminalBridgeUpdate {
            state: OwOAvatarState::Happy,
            subtitle: "Session complete".to_string(),
            duration_ms: HAPPY_TRANSIENT_DURATION_MS as u32,
            foley: Some(OwOFoleyClip::DingHappy),
            rgb_hex: OWO_TOKEN_HAPPY_HEX,
        }
    } else if next_happy_until_ms.is_some_and(|until| now_ms < until) {
        TerminalBridgeUpdate {
            state: OwOAvatarState::Happy,
            subtitle: "Session complete".to_string(),
            duration_ms: HAPPY_TRANSIENT_DURATION_MS as u32,
            foley: Some(OwOFoleyClip::DingHappy),
            rgb_hex: OWO_TOKEN_HAPPY_HEX,
        }
    } else {
        next_happy_until_ms = None;
        let baseline_ms = match next_last_activity_ms {
            Some(ts) => ts,
            None => {
                next_last_activity_ms = Some(now_ms);
                now_ms
            }
        };
        let sleep_threshold_ms = prev.sleep_after_secs.saturating_mul(1_000);
        if now_ms.saturating_sub(baseline_ms) >= sleep_threshold_ms {
            TerminalBridgeUpdate {
                state: OwOAvatarState::Sleeping,
                subtitle: "Sleeping".to_string(),
                duration_ms: 0,
                foley: Some(OwOFoleyClip::WhooshSleep),
                rgb_hex: OWO_TOKEN_SLEEPING_HEX,
            }
        } else {
            TerminalBridgeUpdate {
                state: OwOAvatarState::Idle,
                subtitle: "Ready".to_string(),
                duration_ms: 0,
                foley: None,
                rgb_hex: OWO_TOKEN_IDLE_HEX,
            }
        }
    };

    let emitted = match &prev.last_update {
        Some(previous) if previous.visual_eq(&candidate) => None,
        Some(previous) => {
            if previous.state == candidate.state && previous.rgb_hex == candidate.rgb_hex {
                candidate.foley = None;
            }
            Some(candidate)
        }
        None => Some(candidate),
    };

    let next_last_update = emitted.clone().or_else(|| prev.last_update.clone());
    let next_snapshot = TerminalBridgeSnapshot {
        sleep_after_secs: prev.sleep_after_secs,
        last_update: next_last_update,
        previous_statuses: next_statuses,
        last_activity_ms: next_last_activity_ms,
        happy_until_ms: next_happy_until_ms,
        active_running_phase,
    };
    (next_snapshot, emitted)
}

/// Pure aggregate state derivation matching the canonical `MUX-06` signature.
pub fn derive_terminal_bridge_state(
    sessions: &[Session],
    active_id: Option<SessionId>,
    now_ms: u64,
    prev: &TerminalBridgeSnapshot,
) -> Option<TerminalBridgeUpdate> {
    advance_terminal_bridge_state(sessions, active_id, prev.active_running_phase, now_ms, prev).1
}

/// Formats an aggregate-only error subtitle bounded to `OWO_AVATAR_SUBTITLE_MAX_BYTES`.
fn format_error_subtitle(
    error_count: usize,
    attention_count: usize,
    running_count: usize,
) -> String {
    let err_word = if error_count == 1 { "error" } else { "errors" };
    let text = if attention_count > 0 {
        format!("{error_count} {err_word} · {attention_count} needs attention")
    } else if running_count > 0 {
        format!("{error_count} {err_word} · {running_count} working")
    } else {
        format!("{error_count} {err_word}")
    };
    truncate_subtitle_utf8(&text, OWO_AVATAR_SUBTITLE_MAX_BYTES)
}

/// Formats an aggregate-only attention subtitle bounded to `OWO_AVATAR_SUBTITLE_MAX_BYTES`.
fn format_attention_subtitle(attention_count: usize, running_count: usize) -> String {
    let text = if running_count > 0 {
        format!("{running_count} working · {attention_count} needs attention")
    } else {
        format!("{attention_count} needs attention")
    };
    truncate_subtitle_utf8(&text, OWO_AVATAR_SUBTITLE_MAX_BYTES)
}

/// Wire Protocol v1 frame types (`owo-terminal/docs/PROTOCOL.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OwoWireFrameType {
    Command = 0x01,
    BinaryPixel = 0x02,
    Response = 0x03,
    Event = 0x04,
}

impl OwoWireFrameType {
    /// Decodes a raw wire frame type byte.
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::Command),
            0x02 => Some(Self::BinaryPixel),
            0x03 => Some(Self::Response),
            0x04 => Some(Self::Event),
            _ => None,
        }
    }
}

/// Typed Wire Protocol v1 framing, validation, and handshake errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalBridgeProtocolError {
    /// Malformed COBS byte stream, truncated frame, invalid frame type, or malformed JSON.
    Framing,
    /// `CRC-16/CCITT-FALSE` mismatch between computed and received checksums.
    CrcMismatch,
    /// Frame protocol version byte is not `0x01`.
    UnsupportedVersion(u8),
    /// Encoded or decoded frame exceeds `4096` raw / `4113` COBS wire ceilings.
    PayloadTooLarge,
    /// Out-of-range or invalid command argument (for example volume `> 100` or invalid hex color).
    InvalidArg(String),
}

impl fmt::Display for TerminalBridgeProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Framing => write!(f, "malformed OwO Wire Protocol v1 frame"),
            Self::CrcMismatch => write!(f, "OwO Wire Protocol v1 CRC-16 mismatch"),
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported OwO Wire Protocol version 0x{v:02x}")
            }
            Self::PayloadTooLarge => write!(
                f,
                "OwO Wire Protocol v1 frame exceeds {OWO_PROTOCOL_MAX_RAW_FRAME_BYTES}-byte limit"
            ),
            Self::InvalidArg(msg) => write!(f, "invalid OwO Wire Protocol v1 argument: {msg}"),
        }
    }
}

impl std::error::Error for TerminalBridgeProtocolError {}

impl From<TerminalBridgeProtocolError> for CoreError {
    fn from(value: TerminalBridgeProtocolError) -> Self {
        CoreError::backend("terminal_bridge_protocol", value.to_string())
    }
}

/// Decoded Wire Protocol v1 frame after canonical COBS decoding and CRC-16 verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedWireFrame {
    /// Protocol version byte (`0x01`).
    pub version: u8,
    /// Decoded frame kind (`Command`, `BinaryPixel`, `Response`, or `Event`).
    pub frame_type: OwoWireFrameType,
    /// Big-endian 16-bit request correlation sequence identifier.
    pub sequence_id: u16,
    /// Raw payload bytes (UTF-8 JSON for control/response/event frames).
    pub payload: Vec<u8>,
}

/// Computes `CRC-16/CCITT-FALSE` (poly `0x1021`, init `0xFFFF`, unreflected, xorout `0x0000`).
pub fn compute_crc16_ccitt_false(bytes: &[u8]) -> u16 {
    let mut crc = OWO_CRC16_INITIAL_VALUE;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ OWO_CRC16_POLYNOMIAL;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Canonical COBS encoder matching `owo-terminal/host/protocol/src/cobs-crc.ts` byte-for-byte.
///
/// Exact 254-byte non-zero runs omit any trailing `0x01` code byte; does NOT append the `0x00` delimiter.
pub fn encode_canonical_cobs(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        return vec![0x01];
    }

    let max_output_len = input.len() + input.len().div_ceil(254) + 1;
    let mut output = vec![0_u8; max_output_len];
    let mut code_index: usize = 0;
    let mut write_index: usize = 1;
    let mut code: u8 = 1;

    for (read_index, &byte_value) in input.iter().enumerate() {
        let has_next_byte = read_index + 1 < input.len();
        if byte_value == 0x00 {
            output[code_index] = code;
            code = 1;
            code_index = write_index;
            write_index += 1;
        } else {
            output[write_index] = byte_value;
            write_index += 1;
            code += 1;
            if code == 0xFF {
                output[code_index] = code;
                code = 1;
                code_index = write_index;
                if has_next_byte {
                    write_index += 1;
                }
            }
        }
    }

    if code_index < write_index {
        output[code_index] = code;
    }
    output.truncate(write_index);
    output
}

/// Decodes one canonical COBS frame (excluding the trailing `0x00` delimiter) with strict bounds.
pub fn decode_canonical_cobs(
    input: &[u8],
    max_output_bytes: usize,
) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    if input.is_empty() {
        return Err(TerminalBridgeProtocolError::Framing);
    }

    let mut output = Vec::with_capacity(input.len().min(max_output_bytes));
    let mut read_index: usize = 0;

    while read_index < input.len() {
        let code = input[read_index];
        read_index += 1;
        if code == 0x00 {
            return Err(TerminalBridgeProtocolError::Framing);
        }

        let copy_count = usize::from(code - 1);
        if read_index + copy_count > input.len() {
            return Err(TerminalBridgeProtocolError::Framing);
        }
        if output.len() + copy_count > max_output_bytes {
            return Err(TerminalBridgeProtocolError::PayloadTooLarge);
        }

        for _ in 0..copy_count {
            let byte_value = input[read_index];
            read_index += 1;
            if byte_value == 0x00 {
                return Err(TerminalBridgeProtocolError::Framing);
            }
            output.push(byte_value);
        }

        if code < 0xFF && read_index < input.len() {
            if output.len() >= max_output_bytes {
                return Err(TerminalBridgeProtocolError::PayloadTooLarge);
            }
            output.push(0x00);
        }
    }

    Ok(output)
}

/// Packs header + payload + big-endian CRC-16, canonical COBS-encodes, and appends trailing `0x00`.
pub fn pack_wire_frame(
    frame_type: OwoWireFrameType,
    sequence_id: u16,
    payload: &[u8],
) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    if payload.len() > OWO_PROTOCOL_MAX_PAYLOAD_BYTES {
        return Err(TerminalBridgeProtocolError::PayloadTooLarge);
    }

    let raw_len = OWO_PROTOCOL_HEADER_BYTES + payload.len() + OWO_PROTOCOL_CRC_BYTES;
    let mut raw_frame = Vec::with_capacity(raw_len);
    raw_frame.push(OWO_PROTOCOL_VERSION_V1);
    raw_frame.push(frame_type as u8);
    raw_frame.extend_from_slice(&sequence_id.to_be_bytes());
    raw_frame.extend_from_slice(payload);
    let crc = compute_crc16_ccitt_false(&raw_frame);
    raw_frame.extend_from_slice(&crc.to_be_bytes());

    let mut wire = encode_canonical_cobs(&raw_frame);
    if wire.len() > OWO_PROTOCOL_MAX_COBS_BYTES {
        return Err(TerminalBridgeProtocolError::PayloadTooLarge);
    }
    wire.push(OWO_PROTOCOL_FRAME_DELIMITER);
    Ok(wire)
}

/// Unpacks one COBS frame (WITHOUT trailing `0x00` delimiter), verifying CRC-16, version, and frame type.
pub fn unpack_wire_frame(
    cobs_without_delimiter: &[u8],
) -> Result<DecodedWireFrame, TerminalBridgeProtocolError> {
    if cobs_without_delimiter.is_empty() {
        return Err(TerminalBridgeProtocolError::Framing);
    }
    if cobs_without_delimiter.len() > OWO_PROTOCOL_MAX_COBS_BYTES {
        return Err(TerminalBridgeProtocolError::PayloadTooLarge);
    }

    let raw_frame =
        decode_canonical_cobs(cobs_without_delimiter, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES)?;
    if raw_frame.len() < OWO_PROTOCOL_MIN_RAW_FRAME_BYTES {
        return Err(TerminalBridgeProtocolError::Framing);
    }

    let crc_offset = raw_frame.len() - OWO_PROTOCOL_CRC_BYTES;
    let expected_crc = compute_crc16_ccitt_false(&raw_frame[..crc_offset]);
    let received_crc = u16::from_be_bytes([raw_frame[crc_offset], raw_frame[crc_offset + 1]]);
    if expected_crc != received_crc {
        return Err(TerminalBridgeProtocolError::CrcMismatch);
    }

    let version = raw_frame[0];
    if version != OWO_PROTOCOL_VERSION_V1 {
        return Err(TerminalBridgeProtocolError::UnsupportedVersion(version));
    }
    let Some(frame_type) = OwoWireFrameType::from_byte(raw_frame[1]) else {
        return Err(TerminalBridgeProtocolError::Framing);
    };
    let sequence_id = u16::from_be_bytes([raw_frame[2], raw_frame[3]]);
    let payload = raw_frame[OWO_PROTOCOL_HEADER_BYTES..crc_offset].to_vec();

    Ok(DecodedWireFrame {
        version,
        frame_type,
        sequence_id,
        payload,
    })
}

/// Resync-safe streaming accumulator for USB CDC byte chunks matching `WireFrameStreamDecoder`.
#[derive(Debug, Clone, Default)]
pub struct WireFrameStreamDecoder {
    accumulator: Vec<u8>,
    overflowed: bool,
}

impl WireFrameStreamDecoder {
    /// Creates an empty stream decoder with pre-allocated wire frame capacity.
    pub fn new() -> Self {
        Self {
            accumulator: Vec::with_capacity(256),
            overflowed: false,
        }
    }

    /// Feeds raw USB CDC bytes and returns every decoded frame or framing/overflow error encountered.
    pub fn feed(
        &mut self,
        chunk: &[u8],
    ) -> Vec<Result<DecodedWireFrame, TerminalBridgeProtocolError>> {
        let mut results = Vec::new();
        for &byte_value in chunk {
            if byte_value == OWO_PROTOCOL_FRAME_DELIMITER {
                if self.overflowed {
                    self.overflowed = false;
                    self.accumulator.clear();
                    results.push(Err(TerminalBridgeProtocolError::PayloadTooLarge));
                    continue;
                }
                if self.accumulator.is_empty() {
                    continue;
                }
                let frame = unpack_wire_frame(&self.accumulator);
                self.accumulator.clear();
                results.push(frame);
                continue;
            }

            if self.overflowed {
                continue;
            }
            if self.accumulator.len() >= OWO_PROTOCOL_MAX_COBS_BYTES {
                self.overflowed = true;
                continue;
            }
            self.accumulator.push(byte_value);
        }
        results
    }
}

/// Encodes a `hello` handshake probe command frame (`{"cmd":"hello"}`).
pub fn encode_hello_frame(sequence_id: u16) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    let mut fields = BTreeMap::new();
    fields.insert("cmd".to_string(), JsonValue::String("hello".to_string()));
    let json = JsonValue::Object(fields).to_json_string();
    pack_wire_frame(OwoWireFrameType::Command, sequence_id, json.as_bytes())
}

/// Validates a `hello` response frame returned by OwO Terminal S1-Audio (`PROTOCOL.md` §5.1).
pub fn validate_hello_response_frame(
    frame: &DecodedWireFrame,
    expected_seq: u16,
) -> Result<(), TerminalBridgeProtocolError> {
    if frame.frame_type != OwoWireFrameType::Response || frame.sequence_id != expected_seq {
        return Err(TerminalBridgeProtocolError::Framing);
    }
    let text =
        std::str::from_utf8(&frame.payload).map_err(|_| TerminalBridgeProtocolError::Framing)?;
    let parsed = parse_json(text).map_err(|_| TerminalBridgeProtocolError::Framing)?;
    let ok = parsed
        .get("ok")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let proto_version = parsed
        .get("protocol_version")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let has_hw_rev = parsed.get("hw_rev").and_then(JsonValue::as_str).is_some();
    if !ok || proto_version != u64::from(OWO_PROTOCOL_VERSION_V1) || !has_hw_rev {
        return Err(TerminalBridgeProtocolError::Framing);
    }
    Ok(())
}

/// Encodes an `avatar.set` Wire Protocol v1 command frame (`PROTOCOL.md` §5.2).
pub fn encode_avatar_set_frame(
    sequence_id: u16,
    state: OwOAvatarState,
    subtitle: &str,
    duration_ms: u32,
    foley: Option<OwOFoleyClip>,
) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    if duration_ms > OWO_TIMER_MAX_DURATION_MS {
        return Err(TerminalBridgeProtocolError::InvalidArg(format!(
            "duration_ms {duration_ms} exceeds {OWO_TIMER_MAX_DURATION_MS}"
        )));
    }
    let safe_subtitle = truncate_subtitle_utf8(subtitle, OWO_AVATAR_SUBTITLE_MAX_BYTES);
    let mut fields = BTreeMap::new();
    fields.insert(
        "cmd".to_string(),
        JsonValue::String("avatar.set".to_string()),
    );
    fields.insert(
        "state".to_string(),
        JsonValue::String(state.as_str().to_string()),
    );
    fields.insert("subtitle".to_string(), JsonValue::String(safe_subtitle));
    fields.insert(
        "duration_ms".to_string(),
        JsonValue::Integer(i64::from(duration_ms)),
    );
    if let Some(clip) = foley {
        fields.insert(
            "foley".to_string(),
            JsonValue::String(clip.as_str().to_string()),
        );
    }
    let json = JsonValue::Object(fields).to_json_string();
    pack_wire_frame(OwoWireFrameType::Command, sequence_id, json.as_bytes())
}

/// Encodes a `foley.play` Wire Protocol v1 command frame (`PROTOCOL.md` §5.3).
pub fn encode_foley_play_frame(
    sequence_id: u16,
    clip: OwOFoleyClip,
    volume: Option<u8>,
) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    if let Some(vol) = volume
        && vol > OWO_PROTOCOL_MAX_PERCENT
    {
        return Err(TerminalBridgeProtocolError::InvalidArg(format!(
            "volume {vol} exceeds {OWO_PROTOCOL_MAX_PERCENT}"
        )));
    }
    let mut fields = BTreeMap::new();
    fields.insert(
        "cmd".to_string(),
        JsonValue::String("foley.play".to_string()),
    );
    fields.insert(
        "clip_id".to_string(),
        JsonValue::String(clip.as_str().to_string()),
    );
    if let Some(vol) = volume {
        fields.insert("volume".to_string(), JsonValue::Integer(i64::from(vol)));
    }
    let json = JsonValue::Object(fields).to_json_string();
    pack_wire_frame(OwoWireFrameType::Command, sequence_id, json.as_bytes())
}

/// Encodes an `rgb.set` Wire Protocol v1 command frame (`PROTOCOL.md` §5.4).
pub fn encode_rgb_set_frame(
    sequence_id: u16,
    mode: OwORgbMode,
    color_hex: Option<&str>,
    brightness: Option<u8>,
    speed: Option<u8>,
) -> Result<Vec<u8>, TerminalBridgeProtocolError> {
    if let Some(hex) = color_hex
        && !is_valid_hex_rgb(hex)
    {
        return Err(TerminalBridgeProtocolError::InvalidArg(format!(
            "invalid #RRGGBB color `{hex}`"
        )));
    }
    if let Some(level) = brightness
        && level > OWO_PROTOCOL_MAX_PERCENT
    {
        return Err(TerminalBridgeProtocolError::InvalidArg(format!(
            "brightness {level} exceeds {OWO_PROTOCOL_MAX_PERCENT}"
        )));
    }
    if let Some(rate) = speed
        && rate > OWO_PROTOCOL_MAX_PERCENT
    {
        return Err(TerminalBridgeProtocolError::InvalidArg(format!(
            "speed {rate} exceeds {OWO_PROTOCOL_MAX_PERCENT}"
        )));
    }

    let mut fields = BTreeMap::new();
    fields.insert("cmd".to_string(), JsonValue::String("rgb.set".to_string()));
    fields.insert(
        "mode".to_string(),
        JsonValue::String(mode.as_str().to_string()),
    );
    if let Some(hex) = color_hex {
        fields.insert("color".to_string(), JsonValue::String(hex.to_string()));
    }
    if let Some(level) = brightness {
        fields.insert(
            "brightness".to_string(),
            JsonValue::Integer(i64::from(level)),
        );
    }
    if let Some(rate) = speed {
        fields.insert("speed".to_string(), JsonValue::Integer(i64::from(rate)));
    }
    let json = JsonValue::Object(fields).to_json_string();
    pack_wire_frame(OwoWireFrameType::Command, sequence_id, json.as_bytes())
}

/// Encodes all Wire Protocol v1 frames for `update` (`avatar.set`, optional `foley.play`, optional `rgb.set`).
///
/// Keeps `foley.play` separate from `avatar.set` so a transient audio rail soft-start error never
/// prevents the AMOLED display state from updating.
pub fn encode_update_frames(
    update: &TerminalBridgeUpdate,
    config: &TerminalBridgeConfig,
    next_seq: &mut u16,
) -> Result<Vec<Vec<u8>>, TerminalBridgeProtocolError> {
    let mut frames = Vec::with_capacity(3);
    let avatar_seq = take_next_sequence(next_seq);
    frames.push(encode_avatar_set_frame(
        avatar_seq,
        update.state,
        &update.subtitle,
        update.duration_ms,
        None,
    )?);

    if config.foley_enabled
        && let Some(clip) = update.foley
    {
        let foley_seq = take_next_sequence(next_seq);
        frames.push(encode_foley_play_frame(foley_seq, clip, None)?);
    }

    if config.rgb_sync {
        let rgb_seq = take_next_sequence(next_seq);
        frames.push(encode_rgb_set_frame(
            rgb_seq,
            OwORgbMode::Solid,
            Some(update.rgb_hex),
            None,
            None,
        )?);
    }

    Ok(frames)
}

/// Advances a wrapping non-zero Wire Protocol v1 sequence counter (`1..=65535`).
pub fn take_next_sequence(counter: &mut u16) -> u16 {
    let current = if *counter == 0 { 1 } else { *counter };
    *counter = current.wrapping_add(1);
    if *counter == 0 {
        *counter = 1;
    }
    current
}

/// Returns `true` when `hex` is an exact 7-byte `#RRGGBB` ASCII hex string.
fn is_valid_hex_rgb(hex: &str) -> bool {
    let bytes = hex.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Discovered USB serial port candidate returned by macOS IOKit enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialPortCandidate {
    /// POSIX callout device path (for example `/dev/cu.usbmodem14101`).
    pub path: String,
    /// USB Vendor ID (`idVendor`) read from the IOKit ancestor USB device, if present.
    pub vendor_id: Option<u16>,
}

/// Filters and ranks macOS serial ports for OwO Terminal Wire Protocol v1 auto-discovery.
///
/// - Explicitly excludes Silicon Labs CP2102N (`VID 0x10C4`, Hub Port 3 flashing UART) so DTR/RTS
///   auto-reset is never triggered during normal operation.
/// - Excludes Bluetooth, debug-console, WLAN, and `/dev/tty.*` dial-in devices.
/// - Auto-discovery strictly selects Espressif native USB CDC (`VID 0x303A`, Hub Port 2) `/dev/cu.*` paths.
pub fn select_terminal_serial_ports(
    candidates: &[SerialPortCandidate],
    configured_port: Option<&str>,
) -> Vec<String> {
    let mut ranked = Vec::new();
    let mut seen = HashSet::new();

    if let Some(explicit) = configured_port
        && validate_serial_port_path(explicit).is_ok()
        && seen.insert(explicit.to_string())
    {
        ranked.push(explicit.to_string());
    }

    for candidate in candidates {
        if !candidate.path.starts_with("/dev/cu.") {
            continue;
        }
        let lower = candidate.path.to_ascii_lowercase();
        if lower.contains("bluetooth") || lower.contains("debug-console") || lower.contains("wlan")
        {
            continue;
        }
        if candidate.vendor_id == Some(OWO_USB_SILABS_CP2102N_VENDOR_ID) {
            continue;
        }
        if candidate.vendor_id == Some(OWO_USB_ESPRESSIF_VENDOR_ID)
            && seen.insert(candidate.path.clone())
        {
            ranked.push(candidate.path.clone());
        }
    }

    ranked
}

/// Port trait abstracting OwO Terminal Wire Protocol v1 USB CDC transport (`PROG-035`).
pub trait TerminalBridgePort: Send {
    /// Encodes and transmits one aggregated hardware update over the active link (connecting on demand).
    fn send_update(&mut self, update: &TerminalBridgeUpdate) -> Result<(), CoreError>;

    /// Returns `true` when the underlying serial link is currently open and handshaken.
    fn is_connected(&self) -> bool;

    /// Closes any active serial link cleanly.
    fn disconnect(&mut self);
}

/// Deterministic in-memory `TerminalBridgePort` double behind `#[cfg(any(test, feature = "sim"))]` (`PROG-045`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
pub struct SimTerminalBridge {
    config: TerminalBridgeConfig,
    connected: bool,
    next_seq: u16,
    sent_updates: Vec<TerminalBridgeUpdate>,
    sent_wire_frames: Vec<Vec<u8>>,
    next_error: Option<String>,
    disconnect_count: usize,
    reconnect_count: usize,
}

#[cfg(any(test, feature = "sim"))]
impl SimTerminalBridge {
    /// Creates a new disconnected in-memory `SimTerminalBridge` configured with `config`.
    pub fn new(config: TerminalBridgeConfig) -> Self {
        Self {
            config,
            connected: false,
            next_seq: 1,
            sent_updates: Vec::new(),
            sent_wire_frames: Vec::new(),
            next_error: None,
            disconnect_count: 0,
            reconnect_count: 0,
        }
    }

    /// Injects a one-shot simulated transport error (such as USB unplug) on the next `send_update`.
    pub fn inject_next_error(&mut self, message: impl Into<String>) {
        self.next_error = Some(message.into());
    }

    /// Returns every `TerminalBridgeUpdate` successfully transmitted so far.
    pub fn sent_updates(&self) -> &[TerminalBridgeUpdate] {
        &self.sent_updates
    }

    /// Returns every encoded COBS + CRC-16 wire frame successfully transmitted so far.
    pub fn sent_wire_frames(&self) -> &[Vec<u8>] {
        &self.sent_wire_frames
    }

    /// Returns how many times the simulated transport disconnected.
    pub const fn disconnect_count(&self) -> usize {
        self.disconnect_count
    }

    /// Returns how many times the simulated transport established or re-established a connection.
    pub const fn reconnect_count(&self) -> usize {
        self.reconnect_count
    }
}

#[cfg(any(test, feature = "sim"))]
impl TerminalBridgePort for SimTerminalBridge {
    fn send_update(&mut self, update: &TerminalBridgeUpdate) -> Result<(), CoreError> {
        if let Some(message) = self.next_error.take() {
            if self.connected {
                self.connected = false;
                self.disconnect_count += 1;
            }
            return Err(CoreError::backend("sim_terminal_bridge", message));
        }

        if !self.connected {
            self.connected = true;
            self.reconnect_count += 1;
        }

        let frames = encode_update_frames(update, &self.config, &mut self.next_seq)?;
        self.sent_updates.push(update.clone());
        self.sent_wire_frames.extend(frames);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn disconnect(&mut self) {
        if self.connected {
            self.connected = false;
            self.disconnect_count += 1;
        }
    }
}
