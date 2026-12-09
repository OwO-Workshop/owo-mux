//! Pure-Rust `[bridges]` & `[ui]` add-ons configuration, zero-network sibling add-on
//! handoff, right-drawer tab visibility, and hardened `OwO Speak` `AF_UNIX` IPC client (`MUX-07`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::artifacts::expand_tilde_path_with_home;
use crate::domain::RightDrawerTab;
use crate::error::CoreError;
#[cfg(unix)]
use crate::host_config::current_euid;
use crate::host_config::{
    OwoMuxConfig, read_default_config_with_fallback, warn_legacy_config_once,
};
use crate::json::{JsonValue, parse_json};
use crate::owo_ui::{OwOUiSurface, TRUSTED_HOMEBREW_OWO_CLI_PATH, resolve_owo_cli_binary_in};
use crate::tickets::{parse_toml_key, parse_toml_string, split_toml_key_value, strip_toml_comment};

/// Canonical relative path under `$HOME` for `OwO Speak`'s opt-in `control.sock` (`owo-spec/products/owo-speak.md`).
pub const CANONICAL_SPEAK_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/owo/speak/control.sock";
/// Compatibility relative path under `$HOME` used by current `OwO Speak` builds (`owo-speak/crates/owo-store/src/store.rs`).
pub const COMPAT_SPEAK_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/owo-speak/control.sock";
/// Maximum byte length allowed for any configured bridge path in `mux.toml`.
const MAX_BRIDGE_PATH_BYTES: usize = 512;
/// Maximum byte length allowed for a macOS Unix domain socket path (`sun_path` is 104 bytes including NUL).
const MAX_SPEAK_SOCKET_PATH_BYTES: usize = 103;
/// Per-request read and write timeout in milliseconds for `OwO Speak` IPC (`<= 500 ms` fail-closed bound).
pub const SPEAK_SOCKET_IO_TIMEOUT_MS: u64 = 500;
/// Maximum response frame size in bytes accepted from `OwO Speak` (`1 MiB`).
pub const MAX_SPEAK_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum character length allowed for an `OwO Speak` transcript identifier (`owo-speak` `MAX_RECORD_ID_CHARS`).
pub const MAX_SPEAK_TRANSCRIPT_ID_CHARS: usize = 128;
/// Default page size requested when listing `OwO Speak` transcripts.
pub const DEFAULT_SPEAK_LIST_LIMIT: usize = 50;
/// Maximum page size accepted when listing `OwO Speak` transcripts.
pub const MAX_SPEAK_LIST_LIMIT: usize = 100;
/// Stack chunk size used while reading bounded responses from `control.sock`.
const SPEAK_READ_CHUNK_BYTES: usize = 4096;
/// Exact POSIX file mode required on `OwO Speak`'s `control.sock` (`0600`).
#[cfg(unix)]
const REQUIRED_SPEAK_SOCKET_MODE: u32 = 0o600;
/// Full 12-bit POSIX permission mask used to verify exact `0600` mode on `control.sock`.
#[cfg(unix)]
const POSIX_MODE_MASK: u32 = 0o7777;
/// Group/other write bits forbidden on `control.sock`'s parent directory (`owo-spec/policies/security.md` §3).
#[cfg(unix)]
const GROUP_AND_OTHER_WRITE_BITS: u32 = 0o022;
/// Canonical macOS application bundle filename for `OwO Speak.app`.
pub const OWO_SPEAK_APP_BUNDLE_NAME: &str = "OwO Speak.app";
/// Canonical relative app-support directory under `$HOME` for `OwO Speak`.
pub const CANONICAL_SPEAK_SUPPORT_RELATIVE_PATH: &str = "Library/Application Support/owo/speak";
/// Compatibility relative app-support directory under `$HOME` for `OwO Speak`.
pub const COMPAT_SPEAK_SUPPORT_RELATIVE_PATH: &str = "Library/Application Support/owo-speak";
/// Relative config path under `$HOME` for `OwO Speak` (`~/.config/owo/speak.toml`).
pub const SPEAK_CONFIG_RELATIVE_PATH: &str = ".config/owo/speak.toml";
/// Canonical relative encrypted transcript index path under `$HOME` (metadata-only fingerprint target).
pub const CANONICAL_SPEAK_INDEX_RELATIVE_PATH: &str =
    "Library/Application Support/owo/speak/transcripts/index.enc";
/// Compatibility relative encrypted transcript index path under `$HOME` (metadata-only fingerprint target).
pub const COMPAT_SPEAK_INDEX_RELATIVE_PATH: &str =
    "Library/Application Support/owo-speak/transcripts/index.enc";
/// Relative Sentinel Snippets config path under `$HOME` (metadata-only fingerprint target).
pub const SPEAK_SNIPPETS_CONFIG_RELATIVE_PATH: &str = ".config/owo/speak/snippets.toml";
/// Maximum ancestor directories walked above `current_exe` when discovering portable sibling `OwO Speak.app` bundles.
const SPEAK_BUNDLE_ANCESTOR_SEARCH_DEPTH: usize = 5;
/// Maximum number of Sentinel Snippets decoded from a single `list_snippets` response.
pub const MAX_SPEAK_SNIPPETS: usize = 200;
/// Active-tab lightweight `symlink_metadata` change-detection poll cadence in milliseconds (`1.5 s`).
pub const SPEAK_ACTIVE_FINGERPRINT_POLL_MS: u64 = 1_500;
/// Active-tab full E-core `control.sock` poll cadence in milliseconds (`3 s`).
pub const SPEAK_ACTIVE_FULL_POLL_MS: u64 = 3_000;
/// Background passive install and metadata fingerprint probe cadence in milliseconds (`5 s`).
pub const SPEAK_BG_PROBE_INTERVAL_MS: u64 = 5_000;
/// Background full E-core `control.sock` poll cadence in milliseconds (`10 s`) keeping counts warm.
pub const SPEAK_BG_FULL_POLL_MS: u64 = 10_000;

/// Visibility mode for the read-only `OwO Speak` `Dictation` right-drawer tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SpeakTabMode {
    /// Automatically show the `Dictation` tab when `OwO Speak` is detected locally, and hide it otherwise.
    #[default]
    Auto,
    /// Always show the `Dictation` tab regardless of local `OwO Speak` installation checks.
    Always,
    /// Always hide the `Dictation` tab and perform zero `control.sock` probes.
    Hidden,
}

impl SpeakTabMode {
    /// Canonical ordered list of all `Dictation` tab visibility modes.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Always, Self::Hidden];

    /// Stable lowercase wire identifier persisted in `settings.json` and `mux.toml`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Hidden => "hidden",
        }
    }

    /// Short human-readable segmented-control label rendered in Settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Always => "Always",
            Self::Hidden => "Hidden",
        }
    }

    /// Parses a case-insensitive `SpeakTabMode` value (`auto`, `always`, or `hidden`).
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "hidden" => Ok(Self::Hidden),
            _ => Err(CoreError::InvalidConfig {
                key: "speak_tab_mode".to_string(),
                message: format!(
                    "unknown speak_tab_mode `{raw}` (expected auto, always, or hidden)"
                ),
            }),
        }
    }
}

/// Resolves whether the `OwO Speak` `Dictation` Context Tile is visible from Settings and `mux.toml`.
///
/// Both `Auto` and `Always` show the tile (rendering `"Install OwO Speak"` when absent); only `Hidden` hides it.
/// Use `should_probe_speak_bridge` before touching `control.sock` so zero IPC runs when `OwO Speak` is not installed.
pub const fn resolve_speak_tab_enabled(
    settings_mode: SpeakTabMode,
    bridges_mode: SpeakTabMode,
    _speak_installed: bool,
) -> bool {
    match settings_mode {
        SpeakTabMode::Always => true,
        SpeakTabMode::Hidden => false,
        SpeakTabMode::Auto => !matches!(bridges_mode, SpeakTabMode::Hidden),
    }
}

/// Returns `true` strictly when the `Dictation` tile is visible AND `OwO Speak` is locally installed.
///
/// Guarantees zero `control.sock` IPC or metadata polling when `OwO Speak` is not installed.
pub const fn should_probe_speak_bridge(dictation_visible: bool, speak_installed: bool) -> bool {
    dictation_visible && speak_installed
}

/// Optional `[bridges]` and `[ui]` add-ons preferences loaded from `~/.config/owo/mux.toml`.
///
/// Defaults to `speak_tab_mode = Auto` (showing the `Dictation` tab automatically when `OwO Speak`
/// is detected locally, and staying hidden with zero socket probes when absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgesConfig {
    /// Visibility mode for the read-only `OwO Speak` `Dictation` right-drawer tab (`Auto` by default).
    pub speak_tab_mode: SpeakTabMode,
    /// Legacy boolean mirror synced with `speak_tab_mode == SpeakTabMode::Always`.
    pub speak_transcripts_tab: bool,
    /// Passive `OwO Harness` / `OwO Monitor` usage pill toggle (`true` by default; zero threads/errors when absent).
    pub usage_pill_enabled: bool,
    /// Optional explicit socket path override for `OwO Speak` `control.sock`.
    pub speak_socket_path: Option<String>,
    /// Optional explicit TSV path override for `$OWO_HOME/cache/usage.txt`.
    pub usage_tsv_path: Option<String>,
    /// Purist UI toggle hiding the quiet `+` add-ons button in the right drawer (`false` by default).
    pub hide_uninstalled_addons: bool,
}

impl Default for BridgesConfig {
    fn default() -> Self {
        Self {
            speak_tab_mode: SpeakTabMode::Auto,
            speak_transcripts_tab: false,
            usage_pill_enabled: true,
            speak_socket_path: None,
            usage_tsv_path: None,
            hide_uninstalled_addons: false,
        }
    }
}

impl BridgesConfig {
    /// Loads `[bridges]` and `[ui].hide_uninstalled_addons` from the canonical `mux.toml` with 1-release fallback.
    pub fn load_default() -> Result<Self, CoreError> {
        let Some(primary) = OwoMuxConfig::default_path() else {
            return Ok(Self::default());
        };
        let legacy = OwoMuxConfig::legacy_default_path();
        let (config, used_legacy) = Self::load_from_paths(&primary, legacy.as_deref())?;
        if used_legacy {
            warn_legacy_config_once();
        }
        Ok(config)
    }

    /// Loads `[bridges]` from `primary` with optional fallback to `legacy` (`RULE-027`).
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
                "load bridges config",
                format!("failed to read {}: {err}", path.display()),
            )),
        }
    }

    /// Parses and strictly validates `[bridges]` and `[ui].hide_uninstalled_addons` from `toml_source` (`PROG-075`).
    pub fn parse_toml(toml_source: &str) -> Result<Self, CoreError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Section {
            Other,
            Bridges,
            Ui,
        }

        let mut config = Self::default();
        let mut section = Section::Other;
        let mut seen_bridges = false;
        let mut seen_bridges_keys: HashSet<String> = HashSet::new();
        let mut seen_usage_toggle = false;
        let mut seen_speak_tab_mode: Option<SpeakTabMode> = None;
        let mut seen_legacy_speak_tab: Option<bool> = None;

        for (index, raw_line) in toml_source.lines().enumerate() {
            let line_number = index + 1;
            let stripped = strip_toml_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }

            if let Some(after_open) = stripped.strip_prefix('[') {
                if section == Section::Other && stripped.ends_with(',') {
                    continue;
                }
                if let Some(after_double) = after_open.strip_prefix('[') {
                    let Some(array_inner) = after_double.strip_suffix("]]") else {
                        if section != Section::Other
                            || is_table_header(
                                after_double.trim().trim_end_matches(']').trim(),
                                "bridges",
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
                    if is_table_header(array_inner.trim(), "bridges") {
                        return Err(CoreError::InvalidConfig {
                            key: "bridges".to_string(),
                            message: format!(
                                "`[[bridges]]` is not valid; use `[bridges]` at line {line_number}"
                            ),
                        });
                    }
                    section = Section::Other;
                    continue;
                }

                let Some(section_inner) = after_open.strip_suffix(']') else {
                    if section != Section::Other
                        || is_table_header(after_open.trim(), "bridges")
                        || is_table_header(after_open.trim(), "ui")
                    {
                        return Err(CoreError::InvalidConfig {
                            key: format!("line {line_number}"),
                            message: format!("unclosed table header at line {line_number}"),
                        });
                    }
                    continue;
                };

                let header = section_inner.trim();
                if is_table_header(header, "bridges") {
                    if seen_bridges {
                        return Err(CoreError::InvalidConfig {
                            key: "bridges".to_string(),
                            message: format!("duplicate `[bridges]` section at line {line_number}"),
                        });
                    }
                    seen_bridges = true;
                    section = Section::Bridges;
                } else if is_table_header(header, "ui") {
                    section = Section::Ui;
                } else {
                    section = Section::Other;
                }
                continue;
            }

            match section {
                Section::Other => continue,
                Section::Ui => {
                    let Some((raw_key, raw_value)) = split_toml_key_value(stripped) else {
                        continue;
                    };
                    let Ok(key) = parse_toml_key(raw_key, line_number) else {
                        continue;
                    };
                    if key == "hide_uninstalled_addons" {
                        config.hide_uninstalled_addons =
                            parse_toml_bool("ui.hide_uninstalled_addons", raw_value, line_number)?;
                    }
                }
                Section::Bridges => {
                    let Some((raw_key, raw_value)) = split_toml_key_value(stripped) else {
                        return Err(CoreError::InvalidConfig {
                            key: "bridges".to_string(),
                            message: format!("expected `key = value` entry at line {line_number}"),
                        });
                    };
                    let key = parse_toml_key(raw_key, line_number)?;
                    if !seen_bridges_keys.insert(key.clone()) {
                        return Err(CoreError::InvalidConfig {
                            key: format!("bridges.{key}"),
                            message: format!(
                                "duplicate key `{key}` in `[bridges]` at line {line_number}"
                            ),
                        });
                    }
                    match key.as_str() {
                        "speak_tab_mode" => {
                            let mode_raw = parse_toml_string(
                                raw_value,
                                "bridges.speak_tab_mode",
                                line_number,
                            )?;
                            seen_speak_tab_mode = Some(SpeakTabMode::parse(&mode_raw)?);
                        }
                        "speak_transcripts_tab" => {
                            seen_legacy_speak_tab = Some(parse_toml_bool(
                                "bridges.speak_transcripts_tab",
                                raw_value,
                                line_number,
                            )?);
                        }
                        "harness_usage_pill" | "usage_pill_enabled" => {
                            if seen_usage_toggle {
                                return Err(CoreError::InvalidConfig {
                                    key: format!("bridges.{key}"),
                                    message: format!(
                                        "cannot specify both `harness_usage_pill` and `usage_pill_enabled` at line {line_number}"
                                    ),
                                });
                            }
                            seen_usage_toggle = true;
                            config.usage_pill_enabled = parse_toml_bool(
                                "bridges.harness_usage_pill",
                                raw_value,
                                line_number,
                            )?;
                        }
                        "speak_socket_path" => {
                            let path_value = parse_toml_string(
                                raw_value,
                                "bridges.speak_socket_path",
                                line_number,
                            )?;
                            validate_bridge_path_value("bridges.speak_socket_path", &path_value)?;
                            config.speak_socket_path = Some(path_value);
                        }
                        "usage_tsv_path" => {
                            let path_value = parse_toml_string(
                                raw_value,
                                "bridges.usage_tsv_path",
                                line_number,
                            )?;
                            validate_bridge_path_value("bridges.usage_tsv_path", &path_value)?;
                            config.usage_tsv_path = Some(path_value);
                        }
                        _ => {
                            return Err(CoreError::InvalidConfig {
                                key: format!("bridges.{key}"),
                                message: format!(
                                    "unknown key `{key}` in `[bridges]` at line {line_number}"
                                ),
                            });
                        }
                    }
                }
            }
        }

        let resolved_mode = match (seen_speak_tab_mode, seen_legacy_speak_tab) {
            (Some(mode), _) => mode,
            (None, Some(true)) => SpeakTabMode::Always,
            (None, Some(false) | None) => SpeakTabMode::Auto,
        };
        config.speak_tab_mode = resolved_mode;
        config.speak_transcripts_tab = matches!(resolved_mode, SpeakTabMode::Always);

        Ok(config)
    }
}

/// Returns `true` when a TOML section header names `expected` (bare or quoted).
fn is_table_header(raw_header: &str, expected: &str) -> bool {
    let trimmed = raw_header.trim();
    if trimmed == expected {
        return true;
    }
    trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .is_some_and(|inner| inner == expected)
}

/// Parses a strict lowercase TOML boolean literal (`true` or `false`).
fn parse_toml_bool(key: &str, raw_value: &str, line_number: usize) -> Result<bool, CoreError> {
    match raw_value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!(
                "expected boolean (`true` or `false`) at line {line_number}, got `{other}`"
            ),
        }),
    }
}

/// Redaction sentinel emitted by `Debug` on sensitive decrypted transcript fields (`policies/security.md` §2).
const REDACTED_TEXT: &str = "[REDACTED]";
/// Static right-drawer tab slice used when the opt-in `OwO Speak` `Transcripts` tab is disabled.
const DEFAULT_RIGHT_DRAWER_TABS: [RightDrawerTab; 2] =
    [RightDrawerTab::Tickets, RightDrawerTab::Artifact];
/// Static right-drawer tab slice used when the opt-in `OwO Speak` `Transcripts` tab is enabled.
const SPEAK_ENABLED_RIGHT_DRAWER_TABS: [RightDrawerTab; 3] = [
    RightDrawerTab::Tickets,
    RightDrawerTab::Artifact,
    RightDrawerTab::Transcripts,
];

/// Overwrites `bytes` in place with zeros using volatile writes and a compiler fence (`policies/security.md` §2).
///
/// Safety invariants: every offset `0..bytes.len()` is a valid writable byte inside the live `&mut [u8]` slice.
fn zeroize_bytes(bytes: &mut [u8]) {
    let ptr = bytes.as_mut_ptr();
    for offset in 0..bytes.len() {
        unsafe {
            ptr::write_volatile(ptr.add(offset), 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Zeroizes the backing UTF-8 buffer of `text` before clearing it on drop (`policies/security.md` §2).
///
/// Safety invariants: `text.as_bytes_mut()` returns a valid mutable byte slice; `zeroize_bytes` writes ASCII NUL (`0x00`), which is valid UTF-8, and `clear()` immediately empties the string.
fn zeroize_string(text: &mut String) {
    unsafe {
        zeroize_bytes(text.as_bytes_mut());
    }
    text.clear();
}

/// Returns `true` when `trimmed` targets a shared world-writable `/tmp` or `/var/tmp` root (case-insensitive & slash-normalized for macOS APFS).
fn is_forbidden_tmp_path(trimmed: &str) -> bool {
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return false;
    }
    let mut normals = path.components().filter_map(|component| match component {
        Component::Normal(part) => Some(part.to_string_lossy().to_ascii_lowercase()),
        _ => None,
    });
    let Some(first) = normals.next() else {
        return false;
    };
    if first == "tmp" {
        return true;
    }
    let Some(second) = normals.next() else {
        return false;
    };
    if (first == "private" || first == "var") && second == "tmp" {
        return true;
    }
    first == "private" && second == "var" && normals.next().is_some_and(|third| third == "tmp")
}

/// Validates a configured `[bridges]` filesystem path (bounded, no control chars, no `..`, non-`/tmp`).
fn validate_bridge_path_value(key: &str, raw: &str) -> Result<(), CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BRIDGE_PATH_BYTES {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("path must be 1..={MAX_BRIDGE_PATH_BYTES} bytes"),
        });
    }
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: "path must not contain control characters".to_string(),
        });
    }
    if Path::new(trimmed)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: "path must not contain `..` traversal components".to_string(),
        });
    }
    if is_forbidden_tmp_path(trimmed.trim_end_matches('/')) {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: "path must not live under /tmp or /private/tmp".to_string(),
        });
    }
    Ok(())
}

/// Compile-time closed set of first-party OwO Line sibling add-ons shown in the quiet `+` slot.
///
/// Guarantees zero arbitrary URLs, shell arguments, or paths ever cross the install handoff boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwOAddonId {
    /// Local zero-network voice dictation and encrypted meeting transcripts (`OwO Speak.app`).
    Speak,
    /// Unified `owo` CLI settings hub (`owo ui`), standalone `owo mcp`, and 3-Zone installer (`Formula/owo.rb`).
    Control,
    /// Desk companion hardware bridge and F13 session hop (`OwO Macros.app` / `OwO Hardware`).
    Hardware,
    /// Pull-only ticket runbook skills, rules, and passive `OwO Monitor` usage cache (`$OWO_HOME`).
    Harness,
}

impl OwOAddonId {
    /// Canonical ordered list of all first-party OwO Line sibling add-ons.
    pub const ALL: [Self; 4] = [Self::Speak, Self::Control, Self::Hardware, Self::Harness];

    /// Parses a strict lowercase add-on slug, rejecting unknown IDs and all shell/URL metacharacters.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw {
            "speak" => Ok(Self::Speak),
            "control" => Ok(Self::Control),
            "hardware" => Ok(Self::Hardware),
            "harness" => Ok(Self::Harness),
            _ => Err(CoreError::InvalidConfig {
                key: "addon_id".to_string(),
                message: format!(
                    "unknown OwO add-on `{raw}` (expected speak, control, hardware, or harness)"
                ),
            }),
        }
    }

    /// Canonical lowercase wire slug identifying this first-party add-on.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Speak => "speak",
            Self::Control => "control",
            Self::Hardware => "hardware",
            Self::Harness => "harness",
        }
    }

    /// Human-readable product name shown in the quiet `+` Add-ons popover.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Speak => "OwO Speak",
            Self::Control => "OwO Control",
            Self::Hardware => "OwO Hardware",
            Self::Harness => "OwO Harness",
        }
    }

    /// Short plain-language summary of what this sibling add-on provides to OwO Mux.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Speak => {
                "Auto-detected read-only Dictation, Meetings & Snippets tab over local 0600 Unix IPC"
            }
            Self::Control => "Unified settings hub, standalone owo mcp router & verified installer",
            Self::Hardware => "OwO Terminal desk avatar bridge & OwO Pad F13 session hop",
            Self::Harness => "Ticket runbook workflows & passive usage pace pill ($OWO_HOME)",
        }
    }

    /// Exact security and TCC boundary badge displayed in the `+` Add-ons popover.
    pub const fn trust_badge(self) -> &'static str {
        match self {
            Self::Speak => "Zero-network · 0600 AF_UNIX · AES-256-GCM .owoe vault",
            Self::Control => "Zero-network Zone B1 · 3-Zone verified installer",
            Self::Hardware => "Zero-network · Local USB CDC/HID · Opt-in bridge",
            Self::Harness => "Zone A pull-only workspace · Read-only usage.txt",
        }
    }

    /// macOS `.app` bundle name checked passively under `/Applications` and `~/Applications` when applicable.
    pub const fn macos_app_bundle_name(self) -> Option<&'static str> {
        match self {
            Self::Speak => Some("OwO Speak.app"),
            Self::Control => None,
            Self::Hardware => Some("OwO Macros.app"),
            Self::Harness => None,
        }
    }

    /// Canonical `owo ui` webview surface opened when the trusted `owo` CLI is installed locally.
    pub const fn owo_ui_handoff_surface(self) -> OwOUiSurface {
        match self {
            Self::Control => OwOUiSurface::Config,
            Self::Speak | Self::Hardware | Self::Harness => OwOUiSurface::Install,
        }
    }

    /// Compile-time `owo-ui://` webview entry URI opened when the trusted `owo` CLI is installed.
    pub const fn owo_ui_install_url(self) -> &'static str {
        match self {
            Self::Speak => "owo-ui://install/#/speak",
            Self::Control => "owo-ui://config/",
            Self::Hardware => "owo-ui://install/#/hardware",
            Self::Harness => "owo-ui://install/#/harness",
        }
    }

    /// Exact compile-time `brew install` command pre-typed (never auto-executed) in a user PTY tab.
    pub const fn brew_install_command(self) -> &'static str {
        match self {
            Self::Speak => "brew install --cask owo-workshop/tap/owo-speak",
            Self::Control => "brew install OwO-Workshop/tap/owo",
            Self::Hardware => "brew install --cask OwO-Workshop/tap/owo-macros",
            Self::Harness => "brew install owo-workshop/tap/owo-harness",
        }
    }

    /// Offline air-gap `.dmg` / `.owo-pkg` verification and import instructions.
    pub const fn airgap_instructions(self) -> &'static str {
        match self {
            Self::Speak => {
                "Air-gap import: verify OwO-Speak-arm64.dmg against SHA256SUMS.txt (`shasum -a 256 -c SHA256SUMS.txt` & `spctl -a -vv`), drag OwO Speak.app to /Applications, or run `owo install --from-file owo-speak.owo-pkg`."
            }
            Self::Control => {
                "Air-gap import: verify the owo-arm64 bottle (`Formula/owo.rb`) against SHA256SUMS.txt (`shasum -a 256 -c SHA256SUMS.txt`) and install `owo` into `~/.local/bin/owo` or `/opt/homebrew/bin/owo`."
            }
            Self::Hardware => {
                "Air-gap import: verify OwO-Macros-arm64.dmg against SHA256SUMS.txt (`shasum -a 256 -c SHA256SUMS.txt` & `spctl -a -vv`), drag OwO Macros.app to /Applications, or run `owo install --from-file owo-macros.owo-pkg`."
            }
            Self::Harness => {
                "Air-gap import: unpack verified owo-harness.owo-pkg (or local git bundle) into `$OWO_HOME/harness` (`~/.owo/harness`) and run `shasum -a 256 -c SHA256SUMS.txt`."
            }
        }
    }
}

/// Zero-network install handoff outcome chosen when clicking `"Install…"` on an uninstalled add-on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonHandoffAction {
    /// Trusted `owo` CLI is installed locally: open the `owo-ui://` Mux webview session.
    OpenOwOUiWebView {
        /// Allowlisted `owo ui` surface (`Install` or `Config`).
        surface: OwOUiSurface,
        /// Compile-time validated `owo-ui://` entry URI.
        url: &'static str,
    },
    /// Trusted `owo` CLI is absent: show local zero-network sheet with pre-typed PTY `brew` action, copy, and air-gap steps.
    LocalInstallSheet {
        /// Target first-party add-on.
        addon: OwOAddonId,
        /// Exact `brew install` command without trailing newline.
        brew_command: &'static str,
        /// Offline `.dmg` / `.owo-pkg` verification instructions.
        airgap_instructions: &'static str,
    },
}

/// Resolves the zero-network install handoff for `addon` based on whether the trusted `owo` CLI is locally installed.
pub const fn resolve_addon_handoff(
    addon: OwOAddonId,
    owo_cli_installed: bool,
) -> AddonHandoffAction {
    if owo_cli_installed {
        AddonHandoffAction::OpenOwOUiWebView {
            surface: addon.owo_ui_handoff_surface(),
            url: addon.owo_ui_install_url(),
        }
    } else {
        AddonHandoffAction::LocalInstallSheet {
            addon,
            brew_command: addon.brew_install_command(),
            airgap_instructions: addon.airgap_instructions(),
        }
    }
}

/// Background sibling add-on lifecycle action executed strictly via explicit argv (zero shell interpolation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddonLifecycleAction {
    /// Installs the first-party sibling add-on via `owo install` or Homebrew.
    Install,
    /// Uninstalls the first-party sibling add-on via `owo uninstall` or Homebrew.
    Uninstall,
}

impl AddonLifecycleAction {
    /// Parses a strict lowercase action slug (`install` or `uninstall`).
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw {
            "install" => Ok(Self::Install),
            "uninstall" => Ok(Self::Uninstall),
            _ => Err(CoreError::InvalidConfig {
                key: "addon_action".to_string(),
                message: format!("unknown add-on action `{raw}` (expected install or uninstall)"),
            }),
        }
    }

    /// Canonical lowercase wire slug.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
        }
    }

    /// Concise in-progress label displayed inline on tiles and Settings rows while running.
    pub const fn busy_label(self) -> &'static str {
        match self {
            Self::Install => "Installing…",
            Self::Uninstall => "Uninstalling…",
        }
    }

    /// Concise past-tense verb used in completion toast notifications.
    pub const fn completed_verb(self) -> &'static str {
        match self {
            Self::Install => "Installed",
            Self::Uninstall => "Uninstalled",
        }
    }
}

/// Pure compile-time static argv specification for automatic background sibling add-on lifecycle actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddonLifecycleCommand {
    /// Executable program name (`"owo"` or `"brew"`).
    pub program: &'static str,
    /// Static argument slice passed directly to `std::process::Command::args` (never `sh -c`).
    pub args: &'static [&'static str],
}

/// Resolves the exact static argv command for installing or uninstalling a first-party OwO sibling add-on.
pub const fn resolve_addon_lifecycle_command(
    addon: OwOAddonId,
    action: AddonLifecycleAction,
    owo_cli_available: bool,
) -> AddonLifecycleCommand {
    if owo_cli_available {
        let cli_args: Option<&'static [&'static str]> = match (action, addon) {
            (AddonLifecycleAction::Install, OwOAddonId::Speak) => Some(&["install", "speak"]),
            (AddonLifecycleAction::Install, OwOAddonId::Hardware) => Some(&["install", "hardware"]),
            (AddonLifecycleAction::Install, OwOAddonId::Harness) => Some(&["install", "harness"]),
            (AddonLifecycleAction::Uninstall, OwOAddonId::Speak) => Some(&["uninstall", "speak"]),
            (AddonLifecycleAction::Uninstall, OwOAddonId::Hardware) => {
                Some(&["uninstall", "hardware"])
            }
            (AddonLifecycleAction::Uninstall, OwOAddonId::Harness) => {
                Some(&["uninstall", "harness"])
            }
            (
                AddonLifecycleAction::Install | AddonLifecycleAction::Uninstall,
                OwOAddonId::Control,
            ) => None,
        };
        if let Some(args) = cli_args {
            return AddonLifecycleCommand {
                program: "owo",
                args,
            };
        }
    }

    let args: &'static [&'static str] = match (action, addon) {
        (AddonLifecycleAction::Install, OwOAddonId::Speak) => {
            &["install", "--cask", "owo-workshop/tap/owo-speak"]
        }
        (AddonLifecycleAction::Install, OwOAddonId::Control) => {
            &["install", "OwO-Workshop/tap/owo"]
        }
        (AddonLifecycleAction::Install, OwOAddonId::Hardware) => {
            &["install", "--cask", "OwO-Workshop/tap/owo-macros"]
        }
        (AddonLifecycleAction::Install, OwOAddonId::Harness) => {
            &["install", "owo-workshop/tap/owo-harness"]
        }
        (AddonLifecycleAction::Uninstall, OwOAddonId::Speak) => {
            &["uninstall", "--cask", "owo-workshop/tap/owo-speak"]
        }
        (AddonLifecycleAction::Uninstall, OwOAddonId::Control) => {
            &["uninstall", "OwO-Workshop/tap/owo"]
        }
        (AddonLifecycleAction::Uninstall, OwOAddonId::Hardware) => {
            &["uninstall", "--cask", "OwO-Workshop/tap/owo-macros"]
        }
        (AddonLifecycleAction::Uninstall, OwOAddonId::Harness) => {
            &["uninstall", "owo-workshop/tap/owo-harness"]
        }
    };
    AddonLifecycleCommand {
        program: "brew",
        args,
    }
}

/// Passively checks whether a macOS `.app` bundle exists in `/Applications` or `~/Applications` (zero network).
pub fn is_macos_app_installed(app_bundle_name: &str, home_dir: Option<&Path>) -> bool {
    if Path::new("/Applications").join(app_bundle_name).is_dir() {
        return true;
    }
    home_dir.is_some_and(|home| home.join("Applications").join(app_bundle_name).is_dir())
}

/// Passively detects whether the trusted `owo` CLI (`OwO Control`) is installed locally with an injectable Homebrew path for deterministic tests (zero network, never `$PATH`).
pub fn detect_owo_control_installed_in(
    home_dir: Option<&Path>,
    homebrew_owo_path: Option<&Path>,
) -> bool {
    resolve_owo_cli_binary_in(home_dir, homebrew_owo_path).is_some()
}

/// Passively detects whether the trusted `owo` CLI (`OwO Control`) is installed locally (zero network, never `$PATH`).
pub fn detect_owo_control_installed(home_dir: Option<&Path>) -> bool {
    detect_owo_control_installed_in(home_dir, Some(Path::new(TRUSTED_HOMEBREW_OWO_CLI_PATH)))
}

/// Returns `true` when `path` exists as a non-symlink non-directory entry (socket/file) via `symlink_metadata`.
fn is_non_symlink_socket_entry(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && !meta.file_type().is_dir())
}

/// Returns `true` when `path` exists as a non-symlink directory via `symlink_metadata`.
fn is_non_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
}

/// Returns `true` when `path` exists as a non-symlink regular file via `symlink_metadata`.
fn is_non_symlink_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
}

/// Passively detects whether `OwO Speak` is installed locally with an injectable system Applications directory for deterministic tests (zero network).
pub fn detect_owo_speak_installed_in(
    system_applications_dir: Option<&Path>,
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    explicit_socket_override: Option<&str>,
) -> bool {
    if let Some(raw_override) = explicit_socket_override {
        let trimmed = raw_override.trim();
        if !trimmed.is_empty()
            && let Ok(expanded) = expand_tilde_path_with_home(trimmed, home_dir)
            && is_non_symlink_socket_entry(&expanded)
        {
            return true;
        }
    }

    if let Some(home) = home_dir {
        for candidate in default_speak_socket_candidates(home) {
            if is_non_symlink_socket_entry(&candidate) {
                return true;
            }
        }
        if is_non_symlink_dir(&home.join(COMPAT_SPEAK_SUPPORT_RELATIVE_PATH))
            || is_non_symlink_dir(&home.join(CANONICAL_SPEAK_SUPPORT_RELATIVE_PATH))
            || is_non_symlink_file(&home.join(SPEAK_CONFIG_RELATIVE_PATH))
        {
            return true;
        }
        if home
            .join("Applications")
            .join(OWO_SPEAK_APP_BUNDLE_NAME)
            .is_dir()
        {
            return true;
        }
    }

    if let Some(apps_dir) = system_applications_dir
        && apps_dir.join(OWO_SPEAK_APP_BUNDLE_NAME).is_dir()
    {
        return true;
    }

    if let Some(exe) = current_exe {
        let mut cursor = exe.parent();
        for _ in 0..SPEAK_BUNDLE_ANCESTOR_SEARCH_DEPTH {
            let Some(dir) = cursor else {
                break;
            };
            if dir.join(OWO_SPEAK_APP_BUNDLE_NAME).is_dir() {
                return true;
            }
            cursor = dir.parent();
        }
    }

    false
}

/// Passively detects whether `OwO Speak` is installed locally (zero network, no socket connects).
pub fn detect_owo_speak_installed(
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    explicit_socket_override: Option<&str>,
) -> bool {
    detect_owo_speak_installed_in(
        Some(Path::new("/Applications")),
        home_dir,
        current_exe,
        explicit_socket_override,
    )
}

/// Lightweight `symlink_metadata`-only file stamp used to detect `OwO Speak` vault/snippet updates without reading file bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpeakFileStamp {
    /// True when the non-symlink target path currently exists.
    pub exists: bool,
    /// Byte length reported by `symlink_metadata`.
    pub len: u64,
    /// Modification timestamp in nanoseconds since `UNIX_EPOCH`, when available.
    pub modified_ns: Option<u128>,
    /// POSIX inode number (`st_ino`), catching atomic `rename` replacements even within the same timestamp tick.
    pub inode: Option<u64>,
}

/// Metadata-only change-detection snapshot across `OwO Speak` socket, encrypted index files, and snippets config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpeakStoreFingerprint {
    /// Active `control.sock` metadata stamp.
    pub socket: SpeakFileStamp,
    /// Canonical `~/Library/Application Support/owo/speak/transcripts/index.enc` metadata stamp.
    pub canonical_index: SpeakFileStamp,
    /// Compatibility `~/Library/Application Support/owo-speak/transcripts/index.enc` metadata stamp.
    pub compat_index: SpeakFileStamp,
    /// `~/.config/owo/speak/snippets.toml` metadata stamp.
    pub snippets_config: SpeakFileStamp,
}

/// Captures a non-symlink `SpeakFileStamp` via `fs::symlink_metadata` without opening or reading the file.
fn stamp_non_symlink_path(path: &Path) -> SpeakFileStamp {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return SpeakFileStamp::default();
    };
    if meta.file_type().is_symlink() || meta.file_type().is_dir() {
        return SpeakFileStamp::default();
    }
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos());
    #[cfg(unix)]
    let inode = Some(meta.ino());
    #[cfg(not(unix))]
    let inode = None;
    SpeakFileStamp {
        exists: true,
        len: meta.len(),
        modified_ns,
        inode,
    }
}

/// Probes `OwO Speak`'s socket, encrypted index files, and snippets config strictly via `fs::symlink_metadata` (zero plaintext reads).
pub fn probe_speak_store_fingerprint(
    home_dir: Option<&Path>,
    explicit_socket_override: Option<&str>,
) -> SpeakStoreFingerprint {
    let socket = if let Some(raw_override) = explicit_socket_override {
        let trimmed = raw_override.trim();
        if trimmed.is_empty() {
            SpeakFileStamp::default()
        } else {
            expand_tilde_path_with_home(trimmed, home_dir)
                .map(|path| stamp_non_symlink_path(&path))
                .unwrap_or_default()
        }
    } else if let Some(home) = home_dir {
        default_speak_socket_candidates(home)
            .into_iter()
            .map(|path| stamp_non_symlink_path(&path))
            .find(|stamp| stamp.exists)
            .unwrap_or_default()
    } else {
        SpeakFileStamp::default()
    };

    let (canonical_index, compat_index, snippets_config) = match home_dir {
        Some(home) => (
            stamp_non_symlink_path(&home.join(CANONICAL_SPEAK_INDEX_RELATIVE_PATH)),
            stamp_non_symlink_path(&home.join(COMPAT_SPEAK_INDEX_RELATIVE_PATH)),
            stamp_non_symlink_path(&home.join(SPEAK_SNIPPETS_CONFIG_RELATIVE_PATH)),
        ),
        None => (
            SpeakFileStamp::default(),
            SpeakFileStamp::default(),
            SpeakFileStamp::default(),
        ),
    };

    SpeakStoreFingerprint {
        socket,
        canonical_index,
        compat_index,
        snippets_config,
    }
}

/// Pure tick decision determining whether `CockpitShell` should skip, check metadata fingerprint, or run a full E-core `control.sock` refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakRefreshDecision {
    /// No refresh work is due yet (or tab is disabled / a fetch is already in flight).
    None,
    /// Probe `SpeakStoreFingerprint` and trigger an immediate silent refresh if it changed.
    CheckFingerprint,
    /// Run a silent E-core `control.sock` refresh unconditionally.
    FullRefresh,
}

/// Evaluates whether a fingerprint check or full silent `OwO Speak` refresh is due at `now_ms`.
pub const fn evaluate_speak_refresh_tick(
    tab_active: bool,
    enabled: bool,
    in_flight: bool,
    last_fingerprint_check_ms: Option<u64>,
    last_full_poll_ms: Option<u64>,
    now_ms: u64,
) -> SpeakRefreshDecision {
    if !enabled || in_flight {
        return SpeakRefreshDecision::None;
    }
    let full_interval = if tab_active {
        SPEAK_ACTIVE_FULL_POLL_MS
    } else {
        SPEAK_BG_FULL_POLL_MS
    };
    let full_due = match last_full_poll_ms {
        Some(last) => now_ms.saturating_sub(last) >= full_interval,
        None => true,
    };
    if full_due {
        return SpeakRefreshDecision::FullRefresh;
    }

    let fp_interval = if tab_active {
        SPEAK_ACTIVE_FINGERPRINT_POLL_MS
    } else {
        SPEAK_BG_PROBE_INTERVAL_MS
    };
    let fp_due = match last_fingerprint_check_ms {
        Some(last) => now_ms.saturating_sub(last) >= fp_interval,
        None => true,
    };
    if fp_due {
        SpeakRefreshDecision::CheckFingerprint
    } else {
        SpeakRefreshDecision::None
    }
}

/// Computes the next monotonic millisecond deadline for `OwO Speak` passive install probes and live refreshes.
pub const fn speak_next_deadline_ms(
    tab_active: bool,
    enabled: bool,
    in_flight: bool,
    last_fingerprint_check_ms: Option<u64>,
    last_full_poll_ms: Option<u64>,
    last_install_probe_ms: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let install_deadline = match last_install_probe_ms {
        Some(last) => last.saturating_add(SPEAK_BG_PROBE_INTERVAL_MS),
        None => now_ms,
    };
    if !enabled {
        return Some(install_deadline);
    }
    if in_flight {
        return Some(install_deadline);
    }
    let (fp_interval, full_interval) = if tab_active {
        (SPEAK_ACTIVE_FINGERPRINT_POLL_MS, SPEAK_ACTIVE_FULL_POLL_MS)
    } else {
        (SPEAK_BG_PROBE_INTERVAL_MS, SPEAK_BG_FULL_POLL_MS)
    };
    let fp_deadline = match last_fingerprint_check_ms {
        Some(last) => last.saturating_add(fp_interval),
        None => now_ms,
    };
    let full_deadline = match last_full_poll_ms {
        Some(last) => last.saturating_add(full_interval),
        None => now_ms,
    };
    let poll_deadline = if fp_deadline < full_deadline {
        fp_deadline
    } else {
        full_deadline
    };
    if tab_active || poll_deadline < install_deadline {
        Some(poll_deadline)
    } else {
        Some(install_deadline)
    }
}

/// Kind of metadata-only `speak.*` notification delivered over `owod.sock` (`SPEC.md` §6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeakEventKind {
    /// `speak.state.changed` — dictation / engine state transition.
    StateChanged,
    /// `speak.dictation.committed` — a new dictation record was committed (opaque `record_id` only).
    DictationCommitted,
    /// `speak.meeting.state` — meeting recording state transition.
    MeetingState,
    /// `speak.meeting.detected` — local meeting app detected.
    MeetingDetected,
    /// `event.lagged` — `owod` dropped queued events; triggers a one-shot resync.
    Lagged,
}

/// Metadata-only `speak.*` event projection (zero raw transcripts or secrets per `SPEC.md` §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakEventUpdate {
    /// Topic kind delivered by `owod`.
    pub kind: SpeakEventKind,
    /// Updated dictation active flag when carried by the event.
    pub dictating: Option<bool>,
    /// Updated meeting active flag when carried by the event.
    pub meeting_active: Option<bool>,
    /// Validated opaque transcript `record_id` when carried by `speak.dictation.committed`.
    pub record_id: Option<String>,
    /// Whether this notification should trigger an immediate Dictation tab refresh.
    pub needs_refresh: bool,
}

/// Live `OwO Speak` bridge coordination state driven by `owod` `speak.*` events with automatic
/// Pillar 1 fallback to direct `speak/control.sock` polling when `owod` is absent or disconnected.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpeakLiveEventState {
    /// True while `owod.sock` is connected and subscribed to `speak.*`.
    pub owod_subscribed: bool,
    /// Latest known dictation active flag from `speak.state.changed`.
    pub dictating: bool,
    /// Latest known meeting active flag from `speak.meeting.state`.
    pub meeting_active: bool,
    /// Most recently committed opaque `record_id` (validated; never raw transcript text).
    pub last_record_id: Option<String>,
    /// True when a live `speak.*` `event.emit` or `event.lagged` requires a Dictation refresh.
    pub pending_refresh: bool,
    /// Monotonic count of `speak.*` notifications processed while subscribed.
    pub events_received: u64,
}

impl SpeakLiveEventState {
    /// Updates live `owod` `speak.*` subscription status. Subscribing triggers a one-shot resync
    /// for events missed prior to connect; disconnecting clears `pending_refresh` so Pillar 1
    /// timer polling takes over immediately.
    pub fn set_owod_subscribed(&mut self, subscribed: bool) {
        let was_subscribed = self.owod_subscribed;
        self.owod_subscribed = subscribed;
        if subscribed && !was_subscribed {
            self.pending_refresh = true;
        } else if !subscribed {
            self.pending_refresh = false;
        }
    }

    /// Applies one metadata-only `speak.*` notification received from `owod`.
    pub fn apply_event(&mut self, update: SpeakEventUpdate) {
        self.events_received = self.events_received.saturating_add(1);
        if let Some(dictating) = update.dictating {
            self.dictating = dictating;
        }
        if let Some(meeting_active) = update.meeting_active {
            self.meeting_active = meeting_active;
        }
        if let Some(record_id) = update.record_id
            && validate_speak_transcript_id(&record_id).is_ok()
        {
            self.last_record_id = Some(record_id);
        }
        if update.needs_refresh {
            self.pending_refresh = true;
        }
    }

    /// Consumes and clears the event-driven refresh flag once a refresh starts.
    pub fn take_pending_refresh(&mut self) -> bool {
        std::mem::replace(&mut self.pending_refresh, false)
    }
}

/// Evaluates the Dictation refresh decision taking live `owod` `speak.*` subscription into account.
///
/// When `owod_subscribed` is `true`, background `speak/control.sock` timer polling is suppressed
/// (`SpeakRefreshDecision::None`) and refreshes run strictly on live `event.emit` / `event.lagged`
/// notifications (`pending_event_refresh`). When `owod` is absent or disconnected (`false`), falls
/// back automatically to [`evaluate_speak_refresh_tick`] (Pillar 1).
#[allow(clippy::too_many_arguments)]
pub const fn evaluate_speak_refresh_tick_with_owod(
    owod_subscribed: bool,
    pending_event_refresh: bool,
    tab_active: bool,
    enabled: bool,
    in_flight: bool,
    last_fingerprint_check_ms: Option<u64>,
    last_full_poll_ms: Option<u64>,
    now_ms: u64,
) -> SpeakRefreshDecision {
    if !enabled || in_flight {
        return SpeakRefreshDecision::None;
    }
    if owod_subscribed {
        return if pending_event_refresh {
            SpeakRefreshDecision::FullRefresh
        } else {
            SpeakRefreshDecision::None
        };
    }
    evaluate_speak_refresh_tick(
        tab_active,
        enabled,
        in_flight,
        last_fingerprint_check_ms,
        last_full_poll_ms,
        now_ms,
    )
}

/// Computes the next wake deadline taking live `owod` `speak.*` subscription into account.
///
/// While `owod_subscribed` is `true`, returns `Some(now_ms)` only when an event-driven refresh is
/// pending and `None` otherwise (zero background timer wakeups). When `owod` is absent or
/// disconnected (`false`), falls back to [`speak_next_deadline_ms`] (Pillar 1).
#[allow(clippy::too_many_arguments)]
pub const fn speak_next_deadline_ms_with_owod(
    owod_subscribed: bool,
    pending_event_refresh: bool,
    tab_active: bool,
    enabled: bool,
    in_flight: bool,
    last_fingerprint_check_ms: Option<u64>,
    last_full_poll_ms: Option<u64>,
    last_install_probe_ms: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    if owod_subscribed {
        if !enabled {
            let install_deadline = match last_install_probe_ms {
                Some(last) => last.saturating_add(SPEAK_BG_PROBE_INTERVAL_MS),
                None => now_ms,
            };
            return Some(install_deadline);
        }
        return if !in_flight && pending_event_refresh {
            Some(now_ms)
        } else {
            None
        };
    }
    speak_next_deadline_ms(
        tab_active,
        enabled,
        in_flight,
        last_fingerprint_check_ms,
        last_full_poll_ms,
        last_install_probe_ms,
        now_ms,
    )
}

/// Sanitizes dictated or snippet text before pre-typing into an active terminal so embedded newlines or control bytes can never auto-execute a command.
pub fn sanitize_speak_terminal_insert_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if mapped == ' ' {
            if out.is_empty() || prev_space {
                continue;
            }
            prev_space = true;
            out.push(' ');
        } else {
            prev_space = false;
            out.push(mapped);
        }
    }
    out.trim_end().to_string()
}

/// Pure inputs determining which tabs and `+` add-ons slot render in the unified Right Drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RightDrawerVisibility {
    /// True when the opt-in `OwO Speak` `Transcripts` tab is enabled.
    pub speak_transcripts_enabled: bool,
    /// True when the user enabled `hide_uninstalled_addons` to hide the quiet `+` button completely.
    pub hide_uninstalled_addons: bool,
}

/// Computes the exact ordered slice of active right-drawer tabs (`Tickets`, `Artifacts`, plus opt-in `Transcripts`).
pub const fn visible_right_drawer_tabs(
    visibility: RightDrawerVisibility,
) -> &'static [RightDrawerTab] {
    if visibility.speak_transcripts_enabled {
        &SPEAK_ENABLED_RIGHT_DRAWER_TABS
    } else {
        &DEFAULT_RIGHT_DRAWER_TABS
    }
}

/// Returns `true` when the quiet `+` add-ons button should be rendered beside right-drawer tabs.
pub const fn show_addons_plus_button(visibility: RightDrawerVisibility) -> bool {
    !visibility.hide_uninstalled_addons
}

/// Typed fail-closed errors returned by the `OwO Speak` `AF_UNIX` control socket client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeakBridgeError {
    /// `OwO Speak` is not running or its opt-in `control.sock` is absent/refusing connections.
    Unavailable(String),
    /// Socket path, permissions, parent directory, symlink, or `getpeereid()` failed security validation.
    SecurityViolation(String),
    /// Response exceeded `MAX_SPEAK_RESPONSE_BYTES` (`1 MiB`) and was aborted fail-closed.
    ResponseTooLarge,
    /// Socket I/O timed out or failed while communicating with `OwO Speak`.
    Io(String),
    /// Wire JSON payload was malformed or returned a structured server error envelope.
    Protocol(String),
}

impl fmt::Display for SpeakBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "OwO Speak unavailable: {msg}"),
            Self::SecurityViolation(msg) => {
                write!(f, "OwO Speak socket security check failed: {msg}")
            }
            Self::ResponseTooLarge => {
                write!(
                    f,
                    "OwO Speak response exceeded {MAX_SPEAK_RESPONSE_BYTES} byte safety cap"
                )
            }
            Self::Io(msg) => write!(f, "OwO Speak IPC I/O failed: {msg}"),
            Self::Protocol(msg) => write!(f, "OwO Speak protocol error: {msg}"),
        }
    }
}

impl std::error::Error for SpeakBridgeError {}

/// Capture mode of a decrypted `OwO Speak` transcript (`dictation` or `meeting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeakTranscriptMode {
    /// Short-form push-to-talk or hands-free dictation.
    Dictation,
    /// Dual-stream (`Me` / `Others`) meeting transcription.
    Meeting,
}

impl SpeakTranscriptMode {
    /// Short badge label rendered in the Transcripts tab.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dictation => "Dictation",
            Self::Meeting => "Meeting",
        }
    }

    fn parse(raw: &str) -> Result<Self, SpeakBridgeError> {
        match raw {
            "dictation" => Ok(Self::Dictation),
            "meeting" => Ok(Self::Meeting),
            other => Err(SpeakBridgeError::Protocol(format!(
                "unknown transcript mode `{other}`"
            ))),
        }
    }
}

/// Speaker attribution label matching `OwO Speak`'s `SpeakerLabel` enum (`me`, `others`, `{"speaker": N}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeakSpeaker {
    /// Local microphone stream (`Me`).
    Me,
    /// Remote Core Audio Process Tap stream (`Others`).
    Others,
    /// Diarized numeric speaker slot.
    Speaker(u8),
}

impl SpeakSpeaker {
    /// Human-readable speaker prefix rendered beside each transcript segment.
    pub fn label(self) -> String {
        match self {
            Self::Me => "Me".to_string(),
            Self::Others => "Others".to_string(),
            Self::Speaker(num) => format!("Speaker {num}"),
        }
    }
}

/// Decoded payload returned by `OwO Speak` `{ "op": "status" }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakStatus {
    /// `OwO Speak` crate version string.
    pub version: String,
    /// Wire protocol version integer (`1`).
    pub protocol_version: u16,
    /// Always `true` for standalone `OwO Speak`.
    pub standalone: bool,
    /// Total encrypted transcripts indexed by `OwO Speak`.
    pub transcript_count: usize,
    /// Always `true` when encrypted at rest via `.owoe`.
    pub encrypted: bool,
    /// Optional latest transcript modification timestamp in Unix epoch milliseconds.
    pub latest_updated_at_unix_ms: Option<u64>,
}

/// Single Sentinel Snippet returned by `OwO Speak` `{ "op": "list_snippets" }`.
///
/// Redacts `payload` in `Debug` output and zeroizes both fields on drop (`policies/security.md` §2).
#[derive(Clone, PartialEq, Eq)]
pub struct SpeakSnippet {
    /// Voice trigger phrase that expands to `payload`.
    pub trigger: String,
    /// Expanded snippet text inserted or copied by the user.
    pub payload: String,
}

impl fmt::Debug for SpeakSnippet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeakSnippet")
            .field("trigger", &self.trigger)
            .field("payload", &REDACTED_TEXT)
            .finish()
    }
}

impl Drop for SpeakSnippet {
    fn drop(&mut self) {
        zeroize_string(&mut self.trigger);
        zeroize_string(&mut self.payload);
    }
}

/// Single transcript summary returned by `OwO Speak` `{ "op": "list_transcripts" }`.
///
/// Redacts `title` and `preview` in `Debug` output and zeroizes them on drop (`policies/security.md` §2).
#[derive(Clone, PartialEq, Eq)]
pub struct SpeakTranscriptSummary {
    /// Validated transcript identifier.
    pub id: String,
    /// Session mode (`Dictation` or `Meeting`).
    pub mode: SpeakTranscriptMode,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_unix_ms: u64,
    /// Last-updated timestamp in Unix epoch milliseconds.
    pub updated_at_unix_ms: u64,
    /// Optional sanitized display title.
    pub title: Option<String>,
    /// Optional sanitized short text preview decoded when supplied by `control.sock`.
    pub preview: Option<String>,
    /// Optional frontmost application display name.
    pub app_name: Option<String>,
    /// Utterance segment count.
    pub segment_count: usize,
    /// Total transcript duration in milliseconds.
    pub duration_ms: u64,
}

impl fmt::Debug for SpeakTranscriptSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeakTranscriptSummary")
            .field("id", &self.id)
            .field("mode", &self.mode)
            .field("created_at_unix_ms", &self.created_at_unix_ms)
            .field("updated_at_unix_ms", &self.updated_at_unix_ms)
            .field("title", &self.title.as_ref().map(|_| REDACTED_TEXT))
            .field("preview", &self.preview.as_ref().map(|_| REDACTED_TEXT))
            .field("app_name", &self.app_name)
            .field("segment_count", &self.segment_count)
            .field("duration_ms", &self.duration_ms)
            .finish()
    }
}

impl Drop for SpeakTranscriptSummary {
    fn drop(&mut self) {
        if let Some(title) = &mut self.title {
            zeroize_string(title);
        }
        if let Some(preview) = &mut self.preview {
            zeroize_string(preview);
        }
    }
}

/// Paginated transcript summary response from `OwO Speak`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakTranscriptPage {
    /// Total indexed transcripts in `OwO Speak`.
    pub total: usize,
    /// Zero-based index offset of this page.
    pub offset: usize,
    /// Requested page size.
    pub limit: usize,
    /// Transcript summaries in newest-first order.
    pub transcripts: Vec<SpeakTranscriptSummary>,
}

/// Single timestamped speaker segment inside a fetched `OwO Speak` transcript.
///
/// Redacts `text` in `Debug` output and zeroizes it on drop (`policies/security.md` §2).
#[derive(Clone, PartialEq, Eq)]
pub struct SpeakTranscriptSegment {
    /// Attributed speaker (`Me`, `Others`, or `Speaker(n)`).
    pub speaker: SpeakSpeaker,
    /// Start offset in milliseconds relative to recording start.
    pub start_ms: u64,
    /// End offset in milliseconds relative to recording start.
    pub end_ms: u64,
    /// Sanitized utterance text.
    pub text: String,
}

impl fmt::Debug for SpeakTranscriptSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeakTranscriptSegment")
            .field("speaker", &self.speaker)
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("text", &REDACTED_TEXT)
            .finish()
    }
}

impl Drop for SpeakTranscriptSegment {
    fn drop(&mut self) {
        zeroize_string(&mut self.text);
    }
}

/// Full read-only transcript view returned by `OwO Speak` `{ "op": "get_transcript", "id": ... }`.
///
/// Redacts sensitive text fields in `Debug` output and zeroizes them on drop (`policies/security.md` §2).
#[derive(Clone, PartialEq, Eq)]
pub struct SpeakTranscriptDetail {
    /// Canonical transcript identifier.
    pub id: String,
    /// Session mode (`Dictation` or `Meeting`).
    pub mode: SpeakTranscriptMode,
    /// Optional sanitized title.
    pub title: Option<String>,
    /// Last-updated timestamp in Unix epoch milliseconds.
    pub updated_at_unix_ms: u64,
    /// Timestamped speaker-attributed segments.
    pub segments: Vec<SpeakTranscriptSegment>,
    /// Sanitized clean text rendering.
    pub clean_text: String,
    /// Sanitized timestamped Markdown rendering suitable for clipboard copy.
    pub markdown: String,
}

impl fmt::Debug for SpeakTranscriptDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeakTranscriptDetail")
            .field("id", &self.id)
            .field("mode", &self.mode)
            .field("title", &self.title.as_ref().map(|_| REDACTED_TEXT))
            .field("updated_at_unix_ms", &self.updated_at_unix_ms)
            .field("segments", &self.segments)
            .field("clean_text", &REDACTED_TEXT)
            .field("markdown", &REDACTED_TEXT)
            .finish()
    }
}

impl Drop for SpeakTranscriptDetail {
    fn drop(&mut self) {
        if let Some(title) = &mut self.title {
            zeroize_string(title);
        }
        zeroize_string(&mut self.clean_text);
        zeroize_string(&mut self.markdown);
    }
}

/// Read-only port trait abstracting `OwO Speak` `control.sock` queries for production and `sim` tests (`PROG-045`).
pub trait SpeakBridgePort: Send + Sync {
    /// Queries `OwO Speak` `{ "op": "status" }`.
    fn fetch_status(&self) -> Result<SpeakStatus, SpeakBridgeError>;
    /// Queries a bounded page of decrypted transcript summaries (`{ "op": "list_transcripts" }`).
    fn list_transcripts(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<SpeakTranscriptPage, SpeakBridgeError>;
    /// Fetches a single decrypted transcript by validated ID (`{ "op": "get_transcript" }`).
    fn get_transcript(&self, id: &str) -> Result<SpeakTranscriptDetail, SpeakBridgeError>;
    /// Queries configured Sentinel Snippets (`{ "op": "list_snippets" }`).
    fn list_snippets(&self) -> Result<Vec<SpeakSnippet>, SpeakBridgeError>;
}

/// Validates an `OwO Speak` transcript identifier matching `owo-speak`'s strict AAD/filename allowlist.
pub fn validate_speak_transcript_id(id: &str) -> Result<(), SpeakBridgeError> {
    if id.is_empty() || id.len() > MAX_SPEAK_TRANSCRIPT_ID_CHARS {
        return Err(SpeakBridgeError::Protocol(format!(
            "transcript id length must be 1..={MAX_SPEAK_TRANSCRIPT_ID_CHARS}"
        )));
    }
    if id.starts_with('.') || id.contains("..") {
        return Err(SpeakBridgeError::Protocol(
            "transcript id must not start with `.` or contain `..`".to_string(),
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(SpeakBridgeError::Protocol(
            "transcript id contains disallowed characters".to_string(),
        ));
    }
    if id.eq_ignore_ascii_case("index") || id.eq_ignore_ascii_case("index.enc") {
        return Err(SpeakBridgeError::Protocol(format!(
            "transcript id `{id}` is reserved"
        )));
    }
    Ok(())
}

/// Formats a millisecond offset as `MM:SS` for compact transcript segment headers.
pub fn format_speak_timestamp_ms(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Formats a transcript duration in milliseconds as a concise `Xm Ys` / `Xs` label.
pub fn format_speak_duration(duration_ms: u64) -> String {
    let total_secs = duration_ms / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins > 0 {
        format!("{mins}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

/// Returns the ordered `[canonical, compat]` `OwO Speak` socket candidate paths under `home_dir`.
pub fn default_speak_socket_candidates(home_dir: &Path) -> [PathBuf; 2] {
    [
        home_dir.join(CANONICAL_SPEAK_SOCKET_RELATIVE_PATH),
        home_dir.join(COMPAT_SPEAK_SOCKET_RELATIVE_PATH),
    ]
}

/// Resolves candidate `OwO Speak` socket paths honoring an optional `[bridges] speak_socket_path` override.
pub fn resolve_speak_socket_candidates(
    home_dir: &Path,
    explicit_override: Option<&str>,
) -> Vec<PathBuf> {
    if let Some(raw) = explicit_override {
        return match expand_tilde_path_with_home(raw.trim(), Some(home_dir)) {
            Ok(expanded) => vec![expanded],
            Err(_) => Vec::new(),
        };
    }
    default_speak_socket_candidates(home_dir)
        .into_iter()
        .collect()
}

/// Pure effective-UID match check enforced on every `OwO Speak` Unix socket connection.
pub fn check_speak_peer_euid(peer_euid: u32, expected_euid: u32) -> Result<(), SpeakBridgeError> {
    if peer_euid != expected_euid {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "peer euid {peer_euid} does not match expected euid {expected_euid}"
        )));
    }
    Ok(())
}

/// Verifies the connected `OwO Speak` socket peer's effective UID (`getpeereid(3)`),
/// `LOCAL_PEERTOKEN` `audit_token_t`, and `Security.framework` code-signing identity.
#[cfg(unix)]
fn verify_speak_peer_euid(stream: &UnixStream) -> Result<(), SpeakBridgeError> {
    crate::peer_auth::verify_peer_credentials(stream)
        .map(|_| ())
        .map_err(SpeakBridgeError::SecurityViolation)
}

/// Strips non-whitespace control characters from untrusted IPC text so terminal/UI surfaces never receive control bytes.
fn sanitize_ipc_text(raw: &str, allow_newlines: bool) -> String {
    raw.chars()
        .filter(|&ch| {
            if ch.is_control() {
                allow_newlines && matches!(ch, '\n' | '\r' | '\t')
            } else {
                true
            }
        })
        .collect()
}

/// Hardened Unix domain socket client for `OwO Speak`'s opt-in read-only `control.sock`.
#[derive(Debug, Clone)]
pub struct UnixSpeakBridgeClient {
    socket_candidates: Vec<PathBuf>,
}

impl UnixSpeakBridgeClient {
    /// Creates a client probing `socket_candidates` in order until a live verified socket responds.
    pub fn new(socket_candidates: Vec<PathBuf>) -> Self {
        Self { socket_candidates }
    }

    /// Creates a client resolved from `home_dir` and an optional `[bridges] speak_socket_path` override.
    pub fn from_home(home_dir: &Path, explicit_override: Option<&str>) -> Self {
        Self::new(resolve_speak_socket_candidates(home_dir, explicit_override))
    }

    /// Validates `socket_path` (`lstat` non-symlink, Unix socket, owner UID, exact `0600`, safe parent dir),
    /// connects with `getpeereid()` + `LOCAL_PEERTOKEN` auth and `500 ms` timeout, and reads a bounded `<= 1 MiB` response.
    fn send_json_request(&self, payload_line: &str) -> Result<JsonValue, SpeakBridgeError> {
        #[cfg(not(unix))]
        {
            let _ = payload_line;
            return Err(SpeakBridgeError::Unavailable(
                "Unix domain sockets are unsupported on this platform".to_string(),
            ));
        }

        #[cfg(unix)]
        {
            if self.socket_candidates.is_empty() {
                return Err(SpeakBridgeError::Unavailable(
                    "no OwO Speak control.sock path configured".to_string(),
                ));
            }
            let mut last_unavailable: Option<SpeakBridgeError> = None;
            for candidate in &self.socket_candidates {
                match self.send_on_single_socket(candidate, payload_line) {
                    Ok(value) => return Ok(value),
                    Err(err @ SpeakBridgeError::Unavailable(_)) => {
                        last_unavailable = Some(err);
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(last_unavailable.unwrap_or_else(|| {
                SpeakBridgeError::Unavailable("OwO Speak control.sock not running".to_string())
            }))
        }
    }

    #[cfg(unix)]
    fn send_on_single_socket(
        &self,
        socket_path: &Path,
        payload_line: &str,
    ) -> Result<JsonValue, SpeakBridgeError> {
        validate_speak_socket_path_before_connect(socket_path)?;

        let mut stream = match UnixStream::connect(socket_path) {
            Ok(stream) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(SpeakBridgeError::Unavailable(format!(
                    "OwO Speak not listening at {}",
                    socket_path.display()
                )));
            }
            Err(err) => {
                return Err(SpeakBridgeError::Io(format!(
                    "connect {}: {err}",
                    socket_path.display()
                )));
            }
        };

        let total_budget = Duration::from_millis(SPEAK_SOCKET_IO_TIMEOUT_MS);
        stream
            .set_read_timeout(Some(total_budget))
            .map_err(|err| SpeakBridgeError::Io(format!("set read timeout: {err}")))?;
        stream
            .set_write_timeout(Some(total_budget))
            .map_err(|err| SpeakBridgeError::Io(format!("set write timeout: {err}")))?;

        verify_speak_peer_euid(&stream)?;

        let deadline = Instant::now() + total_budget;

        stream
            .write_all(payload_line.as_bytes())
            .map_err(|err| SpeakBridgeError::Io(format!("write request: {err}")))?;
        stream
            .flush()
            .map_err(|err| SpeakBridgeError::Io(format!("flush request: {err}")))?;
        let _ = stream.shutdown(Shutdown::Write);

        let mut response = Vec::new();
        let mut chunk = [0u8; SPEAK_READ_CHUNK_BYTES];
        let parsed = loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                zeroize_bytes(&mut chunk);
                zeroize_bytes(&mut response);
                return Err(SpeakBridgeError::Io(
                    "OwO Speak request timed out".to_string(),
                ));
            };
            if remaining.is_zero() {
                zeroize_bytes(&mut chunk);
                zeroize_bytes(&mut response);
                return Err(SpeakBridgeError::Io(
                    "OwO Speak request timed out".to_string(),
                ));
            }
            let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
            match stream.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    let Some(next_len) = response.len().checked_add(n) else {
                        break Err(SpeakBridgeError::ResponseTooLarge);
                    };
                    if next_len > MAX_SPEAK_RESPONSE_BYTES {
                        break Err(SpeakBridgeError::ResponseTooLarge);
                    }
                    response.extend_from_slice(&chunk[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    break Err(SpeakBridgeError::Io(format!("read response: {err}")));
                }
            }
        };
        zeroize_bytes(&mut chunk);
        if let Err(err) = parsed {
            zeroize_bytes(&mut response);
            return Err(err);
        }

        let decode_result = std::str::from_utf8(&response)
            .map_err(|err| SpeakBridgeError::Protocol(format!("non-UTF-8 response: {err}")))
            .and_then(|text| {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err(SpeakBridgeError::Protocol(
                        "empty response from OwO Speak".to_string(),
                    ));
                }
                let envelope = parse_json(trimmed)
                    .map_err(|err| SpeakBridgeError::Protocol(format!("malformed JSON: {err}")))?;
                extract_speak_envelope_data(envelope)
            });
        zeroize_bytes(&mut response);
        decode_result
    }
}

/// Validates socket path, parent directory, `lstat` non-symlink, socket file type, owner UID, and exact `0600` mode.
#[cfg(unix)]
fn validate_speak_socket_path_before_connect(socket_path: &Path) -> Result<(), SpeakBridgeError> {
    let raw = socket_path.to_str().ok_or_else(|| {
        SpeakBridgeError::SecurityViolation("socket path is not valid UTF-8".to_string())
    })?;
    if raw.is_empty()
        || raw.len() > MAX_SPEAK_SOCKET_PATH_BYTES
        || !socket_path.is_absolute()
        || raw.bytes().any(|b| b.is_ascii_control())
        || socket_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || is_forbidden_tmp_path(raw.trim_end_matches('/'))
    {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "unsafe socket path `{}`",
            socket_path.display()
        )));
    }

    let parent = socket_path.parent().ok_or_else(|| {
        SpeakBridgeError::SecurityViolation("socket path must have a parent directory".to_string())
    })?;
    let expected_uid = current_euid();

    let parent_meta = match fs::symlink_metadata(parent) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(SpeakBridgeError::Unavailable(format!(
                "socket directory `{}` does not exist",
                parent.display()
            )));
        }
        Err(err) => {
            return Err(SpeakBridgeError::Io(format!(
                "inspect socket parent `{}`: {err}",
                parent.display()
            )));
        }
    };
    if parent_meta.file_type().is_symlink() || !parent_meta.file_type().is_dir() {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "socket parent `{}` must be a real directory",
            parent.display()
        )));
    }
    if parent_meta.uid() != expected_uid {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "socket parent `{}` owned by uid {} (expected {expected_uid})",
            parent.display(),
            parent_meta.uid()
        )));
    }
    let parent_mode = parent_meta.permissions().mode() & 0o777;
    if (parent_mode & GROUP_AND_OTHER_WRITE_BITS) != 0 {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "refusing group- or world-writable socket parent `{}` (mode 0o{parent_mode:03o})",
            parent.display()
        )));
    }
    if let Ok(canonical_parent) = fs::canonicalize(parent)
        && canonical_parent.to_str().is_some_and(is_forbidden_tmp_path)
    {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "socket parent `{}` resolves inside /tmp",
            parent.display()
        )));
    }

    let sock_meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(SpeakBridgeError::Unavailable(format!(
                "socket `{}` does not exist",
                socket_path.display()
            )));
        }
        Err(err) => {
            return Err(SpeakBridgeError::Io(format!(
                "inspect socket `{}`: {err}",
                socket_path.display()
            )));
        }
    };
    if sock_meta.file_type().is_symlink() {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "refusing symlink at `{}`",
            socket_path.display()
        )));
    }
    if !sock_meta.file_type().is_socket() {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "path `{}` is not a Unix domain socket",
            socket_path.display()
        )));
    }
    if sock_meta.uid() != expected_uid {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "socket `{}` owned by uid {} (expected {expected_uid})",
            socket_path.display(),
            sock_meta.uid()
        )));
    }
    let sock_mode = sock_meta.permissions().mode() & POSIX_MODE_MASK;
    if sock_mode != REQUIRED_SPEAK_SOCKET_MODE {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "socket `{}` mode is 0o{sock_mode:04o} (required 0o0600)",
            socket_path.display()
        )));
    }
    Ok(())
}

/// Unwraps `{ "ok": true, "data": ... }` or converts `{ "ok": false, "error": ... }` into `SpeakBridgeError::Protocol`.
fn extract_speak_envelope_data(envelope: JsonValue) -> Result<JsonValue, SpeakBridgeError> {
    let JsonValue::Object(mut map) = envelope else {
        return Err(SpeakBridgeError::Protocol(
            "response envelope must be a JSON object".to_string(),
        ));
    };
    let ok = map
        .get("ok")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| SpeakBridgeError::Protocol("missing boolean `ok` field".to_string()))?;
    if ok {
        map.remove("data")
            .ok_or_else(|| SpeakBridgeError::Protocol("missing `data` field".to_string()))
    } else {
        let message = map
            .get("error")
            .and_then(JsonValue::as_object)
            .and_then(|err_obj| err_obj.get("message"))
            .and_then(JsonValue::as_str)
            .map(|msg| sanitize_ipc_text(msg, false))
            .unwrap_or_else(|| "OwO Speak returned an error".to_string());
        Err(SpeakBridgeError::Protocol(message))
    }
}

/// Decodes `SpeakStatus` from the JSON `data` object returned by `{ "op": "status" }`.
fn decode_speak_status(data: &JsonValue) -> Result<SpeakStatus, SpeakBridgeError> {
    let obj = data
        .as_object()
        .ok_or_else(|| SpeakBridgeError::Protocol("status data must be an object".to_string()))?;
    let version = obj
        .get("version")
        .and_then(JsonValue::as_str)
        .map(|s| sanitize_ipc_text(s, false))
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `version`".to_string()))?;
    let protocol_version = obj
        .get("protocol_version")
        .and_then(JsonValue::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `protocol_version`".to_string()))?;
    let standalone = obj
        .get("standalone")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let transcript_count = obj
        .get("transcript_count")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `transcript_count`".to_string()))?;
    let encrypted = obj
        .get("encrypted")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let latest_updated_at_unix_ms = obj
        .get("latest_updated_at_unix_ms")
        .and_then(JsonValue::as_u64);
    Ok(SpeakStatus {
        version,
        protocol_version,
        standalone,
        transcript_count,
        encrypted,
        latest_updated_at_unix_ms,
    })
}

/// Decodes a bounded list of `SpeakSnippet` entries from `{ "op": "list_snippets" }`.
fn decode_speak_snippets(data: &JsonValue) -> Result<Vec<SpeakSnippet>, SpeakBridgeError> {
    let obj = data
        .as_object()
        .ok_or_else(|| SpeakBridgeError::Protocol("snippets data must be an object".to_string()))?;
    let raw_items = obj
        .get("snippets")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `snippets` array".to_string()))?;

    let mut snippets = Vec::with_capacity(raw_items.len().min(MAX_SPEAK_SNIPPETS));
    for item in raw_items.iter().take(MAX_SPEAK_SNIPPETS) {
        let entry = item.as_object().ok_or_else(|| {
            SpeakBridgeError::Protocol("snippet entry must be an object".to_string())
        })?;
        let trigger_raw = entry
            .get("trigger")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SpeakBridgeError::Protocol("snippet missing `trigger`".to_string()))?;
        let payload_raw = entry
            .get("payload")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SpeakBridgeError::Protocol("snippet missing `payload`".to_string()))?;
        let trigger = sanitize_ipc_text(trigger_raw, false).trim().to_string();
        if trigger.is_empty() {
            continue;
        }
        let payload = sanitize_ipc_text(payload_raw, true);
        snippets.push(SpeakSnippet { trigger, payload });
    }
    Ok(snippets)
}

/// Decodes a `SpeakTranscriptPage` from `{ "op": "list_transcripts" }`.
fn decode_speak_transcript_page(data: &JsonValue) -> Result<SpeakTranscriptPage, SpeakBridgeError> {
    let obj = data
        .as_object()
        .ok_or_else(|| SpeakBridgeError::Protocol("list data must be an object".to_string()))?;
    let total = obj
        .get("total")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `total`".to_string()))?;
    let offset = obj
        .get("offset")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let limit = obj
        .get("limit")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(DEFAULT_SPEAK_LIST_LIMIT);
    let raw_items = obj
        .get("transcripts")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| SpeakBridgeError::Protocol("missing `transcripts` array".to_string()))?;

    let mut transcripts = Vec::with_capacity(raw_items.len().min(MAX_SPEAK_LIST_LIMIT));
    for item in raw_items.iter().take(MAX_SPEAK_LIST_LIMIT) {
        let entry = item.as_object().ok_or_else(|| {
            SpeakBridgeError::Protocol("transcript summary must be an object".to_string())
        })?;
        let id = entry
            .get("id")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SpeakBridgeError::Protocol("summary missing `id`".to_string()))?;
        validate_speak_transcript_id(id)?;
        let mode_raw = entry
            .get("mode")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SpeakBridgeError::Protocol("summary missing `mode`".to_string()))?;
        let mode = SpeakTranscriptMode::parse(mode_raw)?;
        let created_at_unix_ms = entry
            .get("created_at_unix_ms")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        let updated_at_unix_ms = entry
            .get("updated_at_unix_ms")
            .and_then(JsonValue::as_u64)
            .unwrap_or(created_at_unix_ms);
        let title = entry
            .get("title")
            .and_then(JsonValue::as_str)
            .map(|s| sanitize_ipc_text(s, false))
            .filter(|s| !s.trim().is_empty());
        let preview = entry
            .get("preview")
            .and_then(JsonValue::as_str)
            .map(|s| sanitize_ipc_text(s, false))
            .filter(|s| !s.trim().is_empty());
        let app_name = entry
            .get("app_name")
            .and_then(JsonValue::as_str)
            .map(|s| sanitize_ipc_text(s, false))
            .filter(|s| !s.trim().is_empty());
        let segment_count = entry
            .get("segment_count")
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let duration_ms = entry
            .get("duration_ms")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        transcripts.push(SpeakTranscriptSummary {
            id: id.to_string(),
            mode,
            created_at_unix_ms,
            updated_at_unix_ms,
            title,
            preview,
            app_name,
            segment_count,
            duration_ms,
        });
    }

    Ok(SpeakTranscriptPage {
        total,
        offset,
        limit,
        transcripts,
    })
}

/// Decodes a `SpeakSpeaker` value matching `owo-speak`'s serde enum representation.
fn decode_speak_speaker(value: &JsonValue) -> SpeakSpeaker {
    if let Some(tag) = value.as_str() {
        return match tag {
            "me" => SpeakSpeaker::Me,
            "others" => SpeakSpeaker::Others,
            _ => SpeakSpeaker::Others,
        };
    }
    if let Some(obj) = value.as_object()
        && let Some(num) = obj
            .get("speaker")
            .and_then(JsonValue::as_u64)
            .and_then(|v| u8::try_from(v).ok())
    {
        return SpeakSpeaker::Speaker(num);
    }
    SpeakSpeaker::Others
}

/// Decodes `SpeakTranscriptDetail` from `{ "op": "get_transcript", "id": ... }`.
fn decode_speak_transcript_detail(
    data: &JsonValue,
) -> Result<SpeakTranscriptDetail, SpeakBridgeError> {
    let obj = data.as_object().ok_or_else(|| {
        SpeakBridgeError::Protocol("transcript data must be an object".to_string())
    })?;
    let record = obj
        .get("record")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| SpeakBridgeError::Protocol("transcript missing `record`".to_string()))?;
    let id = record
        .get("record_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| SpeakBridgeError::Protocol("record missing `record_id`".to_string()))?;
    validate_speak_transcript_id(id)?;
    let mode_raw = record
        .get("mode")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| SpeakBridgeError::Protocol("record missing `mode`".to_string()))?;
    let mode = SpeakTranscriptMode::parse(mode_raw)?;
    let updated_at_unix_ms = obj
        .get("updated_at_unix_ms")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let title = obj
        .get("title")
        .and_then(JsonValue::as_str)
        .map(|s| sanitize_ipc_text(s, false))
        .filter(|s| !s.trim().is_empty());
    let clean_text = obj
        .get("clean_text")
        .and_then(JsonValue::as_str)
        .map(|s| sanitize_ipc_text(s, true))
        .unwrap_or_default();
    let markdown = obj
        .get("markdown")
        .and_then(JsonValue::as_str)
        .map(|s| sanitize_ipc_text(s, true))
        .unwrap_or_else(|| clean_text.clone());

    let mut segments = Vec::new();
    if let Some(raw_segments) = record.get("segments").and_then(JsonValue::as_array) {
        for raw_seg in raw_segments {
            let Some(seg_obj) = raw_seg.as_object() else {
                continue;
            };
            let speaker = seg_obj
                .get("speaker")
                .map(decode_speak_speaker)
                .unwrap_or(SpeakSpeaker::Others);
            let start_ms = seg_obj
                .get("start_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let end_ms = seg_obj
                .get("end_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(start_ms);
            let text = seg_obj
                .get("text")
                .and_then(JsonValue::as_str)
                .map(|s| sanitize_ipc_text(s, true))
                .unwrap_or_default();
            segments.push(SpeakTranscriptSegment {
                speaker,
                start_ms,
                end_ms,
                text,
            });
        }
    }

    Ok(SpeakTranscriptDetail {
        id: id.to_string(),
        mode,
        title,
        updated_at_unix_ms,
        segments,
        clean_text,
        markdown,
    })
}

impl SpeakBridgePort for UnixSpeakBridgeClient {
    fn fetch_status(&self) -> Result<SpeakStatus, SpeakBridgeError> {
        let data = self.send_json_request("{\"op\":\"status\"}\n")?;
        decode_speak_status(&data)
    }

    fn list_transcripts(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<SpeakTranscriptPage, SpeakBridgeError> {
        let clamped_limit = limit.clamp(1, MAX_SPEAK_LIST_LIMIT);
        let clamped_offset = offset.min(i64::MAX as usize) as i64;
        let mut req = BTreeMap::new();
        req.insert(
            "op".to_string(),
            JsonValue::String("list_transcripts".to_string()),
        );
        req.insert("offset".to_string(), JsonValue::Integer(clamped_offset));
        req.insert(
            "limit".to_string(),
            JsonValue::Integer(clamped_limit as i64),
        );
        let mut line = JsonValue::Object(req).to_json_string();
        line.push('\n');
        let data = self.send_json_request(&line)?;
        decode_speak_transcript_page(&data)
    }

    fn get_transcript(&self, id: &str) -> Result<SpeakTranscriptDetail, SpeakBridgeError> {
        validate_speak_transcript_id(id)?;
        let mut req = BTreeMap::new();
        req.insert(
            "op".to_string(),
            JsonValue::String("get_transcript".to_string()),
        );
        req.insert("id".to_string(), JsonValue::String(id.to_string()));
        let mut line = JsonValue::Object(req).to_json_string();
        line.push('\n');
        let data = self.send_json_request(&line)?;
        decode_speak_transcript_detail(&data)
    }

    fn list_snippets(&self) -> Result<Vec<SpeakSnippet>, SpeakBridgeError> {
        let data = self.send_json_request("{\"op\":\"list_snippets\"}\n")?;
        decode_speak_snippets(&data)
    }
}

/// Deterministic in-memory `SpeakBridgePort` adapter compiled strictly under `test` / `feature = "sim"` (`PROG-045`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone, Default)]
pub struct SimSpeakBridge {
    summaries: Vec<SpeakTranscriptSummary>,
    details: BTreeMap<String, SpeakTranscriptDetail>,
    snippets: Vec<SpeakSnippet>,
    unavailable_reason: Option<String>,
}

#[cfg(any(test, feature = "sim"))]
impl SimSpeakBridge {
    /// Builds a connected simulated `OwO Speak` bridge backed by in-memory transcripts.
    pub fn with_transcripts(items: Vec<(SpeakTranscriptSummary, SpeakTranscriptDetail)>) -> Self {
        Self::with_data(items, Vec::new())
    }

    /// Builds a connected simulated `OwO Speak` bridge backed by in-memory transcripts and Sentinel Snippets.
    pub fn with_data(
        items: Vec<(SpeakTranscriptSummary, SpeakTranscriptDetail)>,
        snippets: Vec<SpeakSnippet>,
    ) -> Self {
        let mut summaries = Vec::with_capacity(items.len());
        let mut details = BTreeMap::new();
        for (summary, detail) in items {
            details.insert(summary.id.clone(), detail);
            summaries.push(summary);
        }
        Self {
            summaries,
            details,
            snippets,
            unavailable_reason: None,
        }
    }

    /// Builds a simulated bridge returning `SpeakBridgeError::Unavailable` on every query.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            summaries: Vec::new(),
            details: BTreeMap::new(),
            snippets: Vec::new(),
            unavailable_reason: Some(reason.into()),
        }
    }
}

#[cfg(any(test, feature = "sim"))]
impl SpeakBridgePort for SimSpeakBridge {
    fn fetch_status(&self) -> Result<SpeakStatus, SpeakBridgeError> {
        if let Some(reason) = &self.unavailable_reason {
            return Err(SpeakBridgeError::Unavailable(reason.clone()));
        }
        let latest_updated_at_unix_ms = self
            .summaries
            .iter()
            .map(|summary| summary.updated_at_unix_ms)
            .max();
        Ok(SpeakStatus {
            version: "sim".to_string(),
            protocol_version: 1,
            standalone: true,
            transcript_count: self.summaries.len(),
            encrypted: true,
            latest_updated_at_unix_ms,
        })
    }

    fn list_transcripts(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<SpeakTranscriptPage, SpeakBridgeError> {
        if let Some(reason) = &self.unavailable_reason {
            return Err(SpeakBridgeError::Unavailable(reason.clone()));
        }
        let clamped_limit = limit.clamp(1, MAX_SPEAK_LIST_LIMIT);
        let transcripts = self
            .summaries
            .iter()
            .skip(offset)
            .take(clamped_limit)
            .cloned()
            .collect();
        Ok(SpeakTranscriptPage {
            total: self.summaries.len(),
            offset,
            limit: clamped_limit,
            transcripts,
        })
    }

    fn get_transcript(&self, id: &str) -> Result<SpeakTranscriptDetail, SpeakBridgeError> {
        if let Some(reason) = &self.unavailable_reason {
            return Err(SpeakBridgeError::Unavailable(reason.clone()));
        }
        validate_speak_transcript_id(id)?;
        self.details
            .get(id)
            .cloned()
            .ok_or_else(|| SpeakBridgeError::Protocol(format!("transcript `{id}` not found")))
    }

    fn list_snippets(&self) -> Result<Vec<SpeakSnippet>, SpeakBridgeError> {
        if let Some(reason) = &self.unavailable_reason {
            return Err(SpeakBridgeError::Unavailable(reason.clone()));
        }
        Ok(self.snippets.clone())
    }
}
