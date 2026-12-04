//! Pure-Rust `[bridges]` & `[ui]` add-ons configuration, zero-network sibling add-on
//! handoff, right-drawer tab visibility, and hardened `OwO Speak` `AF_UNIX` IPC client (`MUX-07`).

use std::collections::{BTreeMap, HashSet};
#[cfg(target_os = "macos")]
use std::ffi::c_int;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(target_os = "macos")]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};
use std::time::{Duration, Instant};

use crate::artifacts::expand_tilde_path_with_home;
use crate::domain::RightDrawerTab;
use crate::error::CoreError;
#[cfg(unix)]
use crate::host_config::current_euid;
use crate::host_config::{
    OwoMuxConfig, read_default_config_with_fallback, warn_legacy_config_once,
};
use crate::json::{JsonValue, parse_json};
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
/// Canonical macOS bundle identifier for `OwO Control.app`.
pub const OWO_CONTROL_BUNDLE_ID: &str = "dev.constdecimalserrno.owo-control";
/// Canonical macOS application bundle filename for `OwO Control.app`.
pub const OWO_CONTROL_APP_BUNDLE_NAME: &str = "OwO Control.app";

/// Optional `[bridges]` and `[ui]` add-ons preferences loaded from `~/.config/owo/mux.toml`.
///
/// Fails closed by default (`speak_transcripts_tab = false`, `hide_uninstalled_addons = false`)
/// so unconfigured installations never probe `OwO Speak` or display dead tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgesConfig {
    /// Explicit opt-in flag enabling the read-only `OwO Speak` `Transcripts` right-drawer tab (`false` by default).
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
                        "speak_transcripts_tab" => {
                            config.speak_transcripts_tab = parse_toml_bool(
                                "bridges.speak_transcripts_tab",
                                raw_value,
                                line_number,
                            )?;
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
    /// Native macOS settings hub, standalone `owo mcp`, and 3-Zone installer (`OwO Control.app`).
    Control,
    /// Desk companion hardware helper and F13 session hop (`OwO Helper.app` / `OwO Hardware`).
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

    /// Canonical lowercase wire slug embedded in `owocontrol://install?component=<slug>`.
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
            Self::Speak => "Opt-in read-only encrypted Transcripts tab over local 0600 Unix IPC",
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
            Self::Control => Some(OWO_CONTROL_APP_BUNDLE_NAME),
            Self::Hardware => Some("OwO Helper.app"),
            Self::Harness => None,
        }
    }

    /// Compile-time `owocontrol://install?component=<enum>` deep link when `OwO Control.app` is installed.
    pub const fn control_install_url(self) -> &'static str {
        match self {
            Self::Speak => "owocontrol://install?component=speak",
            Self::Control => "owocontrol://install?component=control",
            Self::Hardware => "owocontrol://install?component=hardware",
            Self::Harness => "owocontrol://install?component=harness",
        }
    }

    /// Exact compile-time `brew install` command pre-typed (never auto-executed) in a user PTY tab.
    pub const fn brew_install_command(self) -> &'static str {
        match self {
            Self::Speak => "brew install --cask owo-workshop/tap/owo-speak",
            Self::Control => "brew install --cask owo-workshop/tap/owo-control",
            Self::Hardware => "brew install --cask owo-workshop/tap/owo-helper",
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
                "Air-gap import: verify OwO-Control-arm64.dmg against SHA256SUMS.txt (`shasum -a 256 -c SHA256SUMS.txt` & `spctl -a -vv`) and drag OwO Control.app to /Applications."
            }
            Self::Hardware => {
                "Air-gap import: verify OwO-Helper-arm64.dmg against SHA256SUMS.txt (`shasum -a 256 -c SHA256SUMS.txt` & `spctl -a -vv`), drag OwO Helper.app to /Applications, or run `owo install --from-file owo-hardware.owo-pkg`."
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
    /// `OwO Control.app` is installed locally: open strictly typed `owocontrol://install?component=<enum>`.
    OpenOwOControl {
        /// Compile-time validated URL scheme string.
        url: &'static str,
    },
    /// `OwO Control.app` is absent: show local zero-network sheet with pre-typed PTY `brew` action, copy, and air-gap steps.
    LocalInstallSheet {
        /// Target first-party add-on.
        addon: OwOAddonId,
        /// Exact `brew install` command without trailing newline.
        brew_command: &'static str,
        /// Offline `.dmg` / `.owo-pkg` verification instructions.
        airgap_instructions: &'static str,
    },
}

/// Resolves the zero-network install handoff for `addon` based on whether `OwO Control.app` is locally installed.
pub const fn resolve_addon_handoff(
    addon: OwOAddonId,
    owo_control_installed: bool,
) -> AddonHandoffAction {
    if owo_control_installed {
        AddonHandoffAction::OpenOwOControl {
            url: addon.control_install_url(),
        }
    } else {
        AddonHandoffAction::LocalInstallSheet {
            addon,
            brew_command: addon.brew_install_command(),
            airgap_instructions: addon.airgap_instructions(),
        }
    }
}

/// Passively checks whether a macOS `.app` bundle exists in `/Applications` or `~/Applications` (zero network).
pub fn is_macos_app_installed(app_bundle_name: &str, home_dir: Option<&Path>) -> bool {
    if Path::new("/Applications").join(app_bundle_name).is_dir() {
        return true;
    }
    home_dir.is_some_and(|home| home.join("Applications").join(app_bundle_name).is_dir())
}

/// Passively checks whether `OwO Control.app` (`dev.constdecimalserrno.owo-control`) is installed locally.
pub fn is_owo_control_installed(home_dir: Option<&Path>) -> bool {
    is_macos_app_installed(OWO_CONTROL_APP_BUNDLE_NAME, home_dir)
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
}

/// Single transcript summary returned by `OwO Speak` `{ "op": "list_transcripts" }`.
///
/// Redacts `title` in `Debug` output and zeroizes it on drop (`policies/security.md` §2).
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

/// Verifies the connected Unix socket peer's effective UID matches `geteuid()` via macOS `getpeereid(3)`.
///
/// Safety invariants: `fd` is a live socket descriptor owned by `stream`; `peer_uid` and `peer_gid` are aligned stack outputs.
#[cfg(target_os = "macos")]
fn verify_speak_peer_euid(stream: &UnixStream) -> Result<(), SpeakBridgeError> {
    unsafe extern "C" {
        fn getpeereid(fildes: c_int, euid: *mut u32, egid: *mut u32) -> c_int;
    }
    let mut peer_uid: u32 = 0;
    let mut peer_gid: u32 = 0;
    let rc = unsafe { getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
    if rc != 0 {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "getpeereid failed: {}",
            io::Error::last_os_error()
        )));
    }
    check_speak_peer_euid(peer_uid, current_euid())
}

/// Non-macOS stub failing closed while Apple Silicon macOS enforces `getpeereid(3)`.
#[cfg(all(unix, not(target_os = "macos")))]
fn verify_speak_peer_euid(_stream: &UnixStream) -> Result<(), SpeakBridgeError> {
    Err(SpeakBridgeError::SecurityViolation(
        "peer UID verification requires macOS getpeereid".to_string(),
    ))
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
    /// connects with `getpeereid()` auth and `500 ms` timeout, and reads a bounded `<= 1 MiB` response.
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
        let deadline = Instant::now() + total_budget;
        stream
            .set_read_timeout(Some(total_budget))
            .map_err(|err| SpeakBridgeError::Io(format!("set read timeout: {err}")))?;
        stream
            .set_write_timeout(Some(total_budget))
            .map_err(|err| SpeakBridgeError::Io(format!("set write timeout: {err}")))?;

        verify_speak_peer_euid(&stream)?;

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
    Ok(SpeakStatus {
        version,
        protocol_version,
        standalone,
        transcript_count,
        encrypted,
    })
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
}

/// Deterministic in-memory `SpeakBridgePort` adapter compiled strictly under `test` / `feature = "sim"` (`PROG-045`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone, Default)]
pub struct SimSpeakBridge {
    summaries: Vec<SpeakTranscriptSummary>,
    details: BTreeMap<String, SpeakTranscriptDetail>,
    unavailable_reason: Option<String>,
}

#[cfg(any(test, feature = "sim"))]
impl SimSpeakBridge {
    /// Builds a connected simulated `OwO Speak` bridge backed by in-memory transcripts.
    pub fn with_transcripts(items: Vec<(SpeakTranscriptSummary, SpeakTranscriptDetail)>) -> Self {
        let mut summaries = Vec::with_capacity(items.len());
        let mut details = BTreeMap::new();
        for (summary, detail) in items {
            details.insert(summary.id.clone(), detail);
            summaries.push(summary);
        }
        Self {
            summaries,
            details,
            unavailable_reason: None,
        }
    }

    /// Builds a simulated bridge returning `SpeakBridgeError::Unavailable` on every query.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            summaries: Vec::new(),
            details: BTreeMap::new(),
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
        Ok(SpeakStatus {
            version: "sim".to_string(),
            protocol_version: 1,
            standalone: true,
            transcript_count: self.summaries.len(),
            encrypted: true,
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
}
