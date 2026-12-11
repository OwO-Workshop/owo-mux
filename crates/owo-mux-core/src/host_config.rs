use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_int};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use crate::domain::{Host, HostId};
use crate::error::CoreError;
use crate::session_persistence::{ensure_private_directory_strict, write_text_file_atomic};
use crate::theme::ThemePreset;
use crate::tmux_control::{DEFAULT_PAUSE_AFTER_SECS, quote_tmux_arg};

/// Default local Host identifier when `[local]` is omitted from `mux.toml`.
pub const DEFAULT_LOCAL_HOST_ID: &str = "local";
/// Default local Host display label when `[local]` is omitted from `mux.toml`.
pub const DEFAULT_LOCAL_HOST_LABEL: &str = "Local";
/// Default isolated `tmux -L` socket name for persistent local Sessions (`PROG-051`).
pub const DEFAULT_LOCAL_TMUX_SOCKET: &str = "owo-mux-local";
/// Default `tmux` session name for persistent local Sessions (`PROG-051`).
pub const DEFAULT_LOCAL_TMUX_SESSION: &str = "owo-mux-local";
/// Default anchor tmux session name created when no pre-existing session is present on a remote Host.
pub const DEFAULT_TMUX_SESSION_NAME: &str = "owo-mux";
/// Default OpenSSH `ControlPersist` lifetime in seconds (10 minutes) keeping multiplexed sockets warm.
pub const DEFAULT_CONTROL_PERSIST_SECS: u64 = 600;
/// Default OpenSSH `ServerAliveInterval` in seconds to detect silent Wi-Fi/NAT drops cleanly.
pub const DEFAULT_SERVER_ALIVE_INTERVAL_SECS: u64 = 15;
/// Default OpenSSH `ServerAliveCountMax` missed keepalives before dropping a half-open socket (~45s).
pub const DEFAULT_SERVER_ALIVE_COUNT_MAX: u32 = 3;
/// Default OpenSSH `ConnectTimeout` in seconds so unreachable hosts fail fast instead of stalling ~75s.
pub const DEFAULT_SSH_CONNECT_TIMEOUT_SECS: u64 = 5;
/// Maximum byte length of an OpenSSH `ControlPath` so `<path>.<16-char-random>\0` fits macOS's 104-byte `sun_path`.
pub const MAX_CONTROL_PATH_BYTES: usize = 86;
/// Canonical OwO configuration directory name under `$XDG_CONFIG_HOME` or `$HOME/.config`.
const OWO_CONFIG_DIR_NAME: &str = "owo";
/// Canonical shared OwO hub configuration filename inside the OwO config directory.
pub const OWO_SHARED_CONFIG_FILE_NAME: &str = "owo.toml";
/// Maximum byte length accepted when reading `~/.config/owo/owo.toml` or `mux.toml` theme settings (`64 KiB`).
pub const MAX_OWO_SHARED_CONFIG_BYTES: usize = 65_536;
/// Canonical OwO Mux configuration filename inside the OwO config directory.
pub const MUX_CONFIG_FILE_NAME: &str = "mux.toml";
/// Schema version required at the root of `~/.config/owo/mux.toml`.
pub const MUX_CONFIG_SCHEMA_VERSION: u64 = 1;
/// Owner-only POSIX permissions (`rw-------`) enforced on `~/.config/owo/mux.toml`.
#[cfg(unix)]
const MUX_CONFIG_FILE_MODE: u32 = 0o600;
/// Subdirectory under macOS `DARWIN_USER_TEMP_DIR` holding per-user `0o700` OpenSSH control sockets.
const SSH_CONTROL_TEMP_SUBDIR: &str = "owo-ssh";
/// Fallback relative directory under `$HOME` for `0o700` OpenSSH control sockets when `DARWIN_USER_TEMP_DIR` is unavailable.
const SSH_CONTROL_CACHE_RELATIVE_DIR: &str = "Library/Caches/owo-mux/ssh";
/// Owner-only POSIX permissions (`rwx------`) enforced on the SSH `ControlPath` directory.
#[cfg(unix)]
const SSH_CONTROL_DIR_MODE: u32 = 0o700;
/// Group/other write bits forbidden on an existing private SSH socket directory (`owo-spec/policies/security.md` §3).
#[cfg(unix)]
const GROUP_AND_OTHER_WRITE_BITS: u32 = 0o022;
/// Group/other permission bits forbidden on an existing SSH control socket file.
#[cfg(unix)]
const GROUP_AND_OTHER_BITS: u32 = 0o077;
/// macOS `<sys/fcntl.h>` `O_DIRECTORY` flag ensuring `open(2)` opens only a directory.
#[cfg(target_os = "macos")]
const MACOS_O_DIRECTORY: i32 = 0x0010_0000;
/// macOS `<sys/fcntl.h>` `O_NOFOLLOW` flag refusing to follow symlinks atomically on `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;
/// macOS `<sys/fcntl.h>` `O_NONBLOCK` flag preventing FIFOs or device nodes from blocking `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;
/// Candidate hex hash widths tried in order so `<dir>/s-<hash>.sock` always fits `MAX_CONTROL_PATH_BYTES`.
const SSH_CONTROL_HASH_HEX_LENGTHS: [usize; 3] = [16, 12, 8];
/// macOS `<unistd.h>` `_CS_DARWIN_USER_TEMP_DIR` selector passed to `confstr(3)`.
#[cfg(target_os = "macos")]
const CS_DARWIN_USER_TEMP_DIR: c_int = 65537;
/// Maximum buffer length allocated for `confstr(_CS_DARWIN_USER_TEMP_DIR)` on macOS (`PATH_MAX`).
#[cfg(target_os = "macos")]
const DARWIN_CONFSTR_BUF_BYTES: usize = 1024;
/// Default PATH prefix added on remote SSH non-interactive commands so Homebrew binaries resolve cleanly.
pub const REMOTE_HOMEBREW_PATH_PREFIX: &str = "/opt/homebrew/bin:/usr/local/bin";
/// FNV-1a 64-bit offset basis for deterministic collision-resistant `ControlPath` filenames.
const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime multiplier.
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Typed configuration and SSH command-building errors (`PROG-069`, `PROG-075`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostConfigError {
    /// Failed reading the configuration file from disk (excluding `NotFound`).
    Io { path: String, message: String },
    /// Syntax error while parsing `mux.toml`.
    Parse { line: usize, message: String },
    /// A required field was omitted for a configured Host.
    MissingRequiredField {
        host_id: String,
        field: &'static str,
    },
    /// A configured field value failed validation.
    InvalidField {
        host_id: String,
        field: &'static str,
        reason: String,
    },
    /// Two host entries declared the same Host identifier.
    DuplicateHostId(String),
    /// A host entry contained an unrecognized key (catches typos loudly per `PROG-075`).
    UnknownField { host_id: String, field: String },
}

impl fmt::Display for HostConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "failed to read config {path}: {message}"),
            Self::Parse { line, message } => {
                write!(f, "mux.toml parse error on line {line}: {message}")
            }
            Self::MissingRequiredField { host_id, field } => {
                write!(f, "host {host_id:?} is missing required field {field:?}")
            }
            Self::InvalidField {
                host_id,
                field,
                reason,
            } => write!(f, "host {host_id:?} has invalid {field:?}: {reason}"),
            Self::DuplicateHostId(host_id) => write!(f, "duplicate host id in config: {host_id:?}"),
            Self::UnknownField { host_id, field } => {
                write!(f, "host {host_id:?} has unknown config key {field:?}")
            }
        }
    }
}

impl std::error::Error for HostConfigError {}

impl From<HostConfigError> for CoreError {
    fn from(value: HostConfigError) -> Self {
        CoreError::backend("host config", value.to_string())
    }
}

/// Configuration for the local Host running OwO Mux (`[local]` in `mux.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHostConfig {
    /// Stable identifier for the local Host (e.g., `"local"` or `"workstation"`).
    pub id: HostId,
    /// Human-readable label shown for the local Host in the Sidebar.
    pub label: String,
    /// When `true`, local Sessions run inside an isolated local `tmux -C` server so they survive app restarts.
    pub persistent_tmux: bool,
    /// Isolated local `tmux -L <socket>` server name preventing collisions with personal `tmux` servers.
    pub tmux_socket: String,
    /// Session name attached or created on the isolated local `tmux` server.
    pub tmux_session: String,
}

impl Default for LocalHostConfig {
    fn default() -> Self {
        Self {
            id: HostId::new(DEFAULT_LOCAL_HOST_ID),
            label: DEFAULT_LOCAL_HOST_LABEL.to_string(),
            persistent_tmux: true,
            tmux_socket: DEFAULT_LOCAL_TMUX_SOCKET.to_string(),
            tmux_session: DEFAULT_LOCAL_TMUX_SESSION.to_string(),
        }
    }
}

impl LocalHostConfig {
    /// Builds a validated local Host configuration with persistent local `tmux` defaults (`PROG-075`).
    pub fn new(id: HostId, label: impl Into<String>) -> Result<Self, HostConfigError> {
        let config = Self {
            id,
            label: label.into(),
            persistent_tmux: true,
            tmux_socket: DEFAULT_LOCAL_TMUX_SOCKET.to_string(),
            tmux_session: DEFAULT_LOCAL_TMUX_SESSION.to_string(),
        };
        config.validate()?;
        Ok(config)
    }

    /// Converts this config entry into a local domain `Host`.
    pub fn to_host(&self) -> Host {
        Host::local(self.id.clone(), self.label.clone())
    }

    /// Validates the local Host identifier, label, and persistent `tmux` socket/session names (`PROG-075`).
    pub fn validate(&self) -> Result<(), HostConfigError> {
        let host_id = self.id.as_str();
        validate_host_id(host_id)?;
        validate_host_label(host_id, &self.label)?;
        validate_ssh_token(host_id, "tmux_socket", &self.tmux_socket, true)?;
        if self.tmux_socket == "."
            || self.tmux_socket == ".."
            || self.tmux_socket.contains('/')
            || self.tmux_socket.contains('\\')
        {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "tmux_socket",
                reason: "must be a plain socket name without '/', '\\', '.', or '..'".into(),
            });
        }
        validate_ssh_token(host_id, "tmux_session", &self.tmux_session, true)?;
        if self.tmux_session.contains(':') || self.tmux_session.contains('.') {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "tmux_session",
                reason: "cannot contain ':' or '.' (tmux rewrites them to '_')".into(),
            });
        }
        Ok(())
    }
}

/// Configuration for a single remote SSH Host reached via `tmux` Control Mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHostConfig {
    /// Stable identifier for this remote Host (e.g., `"devbox"`).
    pub id: HostId,
    /// Human-readable label shown in the Sidebar and status UI.
    pub label: String,
    /// OpenSSH host alias from `~/.ssh/config` (or hostname) passed to `ssh`.
    pub ssh_alias: String,
    /// Optional `-L <socket>` server name; `None` attaches to the default `tmux` server so pre-existing sessions are adopted.
    pub tmux_socket: Option<String>,
    /// Anchor `tmux` session name created when no pre-existing session exists (or explicitly targeted).
    pub tmux_session: String,
    /// When `true`, pre-existing remote `tmux` panes in the attached session are adopted into the Sidebar.
    pub adopt_existing_sessions: bool,
    /// OpenSSH `Compression` setting (`false` -> `Compression=no`, optimal on fast LAN/Tailscale).
    pub compression: bool,
    /// OpenSSH `ControlPersist` idle lifetime in seconds for the shared multiplexed master connection.
    pub control_persist_secs: u64,
    /// OpenSSH `ServerAliveInterval` probe cadence in seconds to detect dead links.
    pub server_alive_interval_secs: u64,
    /// OpenSSH `ServerAliveCountMax` missed-probe limit before dropping a dead SSH link.
    pub server_alive_count_max: u32,
    /// `tmux` `pause-after` backpressure threshold in seconds for Control Mode flow control.
    pub pause_after_secs: u32,
    /// Optional OpenSSH `-L` loopback forwards (for example `1455:localhost:1455` for `codex` OAuth).
    pub local_forwards: Vec<String>,
    /// Optional default working directory used when spawning new Sessions on this remote Host.
    pub default_working_directory: Option<String>,
    /// Optional absolute remote directory where dropped files/folders are staged before pasting paths.
    pub drop_staging_dir: Option<String>,
}

impl RemoteHostConfig {
    /// Builds a validated remote SSH Host configuration with recommended LAN defaults.
    pub fn new(
        id: HostId,
        label: impl Into<String>,
        ssh_alias: impl Into<String>,
    ) -> Result<Self, HostConfigError> {
        let config = Self {
            id,
            label: label.into(),
            ssh_alias: ssh_alias.into(),
            tmux_socket: None,
            tmux_session: DEFAULT_TMUX_SESSION_NAME.to_string(),
            adopt_existing_sessions: true,
            compression: false,
            control_persist_secs: DEFAULT_CONTROL_PERSIST_SECS,
            server_alive_interval_secs: DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
            server_alive_count_max: DEFAULT_SERVER_ALIVE_COUNT_MAX,
            pause_after_secs: DEFAULT_PAUSE_AFTER_SECS,
            local_forwards: Vec::new(),
            default_working_directory: None,
            drop_staging_dir: None,
        };
        config.validate()?;
        Ok(config)
    }

    /// Converts this config entry into a domain `Host`.
    pub fn to_host(&self) -> Host {
        Host::remote_ssh(self.id.clone(), self.label.clone(), self.ssh_alias.clone())
    }

    /// Validates all required fields and safety constraints before opening any connection (`PROG-075`).
    pub fn validate(&self) -> Result<(), HostConfigError> {
        let host_id = self.id.as_str();
        validate_host_id(host_id)?;
        validate_host_label(host_id, &self.label)?;

        validate_ssh_token(host_id, "ssh_alias", &self.ssh_alias, true)?;
        validate_ssh_token(host_id, "tmux_session", &self.tmux_session, false)?;

        if let Some(socket) = &self.tmux_socket {
            validate_ssh_token(host_id, "tmux_socket", socket, false)?;
        }

        if self.server_alive_interval_secs == 0 {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "server_alive_interval_secs",
                reason: "must be greater than 0".into(),
            });
        }
        if self.server_alive_count_max == 0 {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "server_alive_count_max",
                reason: "must be greater than 0".into(),
            });
        }

        for forward in &self.local_forwards {
            validate_ssh_token(host_id, "local_forwards", forward, true)?;
        }

        if let Some(dir) = &self.default_working_directory
            && (dir.trim().is_empty() || dir.bytes().any(|byte| byte.is_ascii_control()))
        {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "default_working_directory",
                reason: "must be a non-empty path without control characters".into(),
            });
        }

        if let Some(dir) = &self.drop_staging_dir
            && !is_valid_absolute_remote_dir(dir)
        {
            return Err(HostConfigError::InvalidField {
                host_id: host_id.to_string(),
                field: "drop_staging_dir",
                reason: "must be an absolute path starting with '/' without control characters"
                    .into(),
            });
        }

        Ok(())
    }
}

/// Top-level OwO Mux user configuration loaded from `~/.config/owo/mux.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OwoMuxConfig {
    /// Optional explicit `[local]` Host configuration; falls back to `LocalHostConfig::default()` when `None`.
    pub local: Option<LocalHostConfig>,
    /// Ordered list of validated remote SSH Hosts configured via `[hosts.<id>]` or `[[hosts]]`.
    pub hosts: Vec<RemoteHostConfig>,
}

/// Validates an absolute, control-char-free, traversal-free config base path from an env var (`security.md` §5).
fn sanitize_env_config_dir(raw: Option<&str>) -> Option<PathBuf> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte.is_ascii_control()) {
        return None;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return None;
    }
    Some(path.to_path_buf())
}

/// Resolves the canonical OwO config directory using `$OWO_CONFIG_DIR` -> `$XDG_CONFIG_HOME/owo` -> `$HOME/.config/owo` (`RULE-027`).
///
/// Ignores blank, relative, control-character, or `..`-containing overrides per the XDG Base
/// Directory Specification and `owo-spec/policies/security.md` §5.
pub fn resolve_owo_config_dir_from_env(
    owo_config_dir: Option<&str>,
    xdg_config_home: Option<&str>,
    home_dir: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = sanitize_env_config_dir(owo_config_dir) {
        return Some(dir);
    }
    if let Some(xdg) = sanitize_env_config_dir(xdg_config_home) {
        return Some(xdg.join(OWO_CONFIG_DIR_NAME));
    }
    sanitize_env_config_dir(home_dir).map(|home| home.join(".config").join(OWO_CONFIG_DIR_NAME))
}

/// Resolves the canonical OwO config directory from the current process environment (`RULE-027`).
pub fn default_owo_config_dir() -> Option<PathBuf> {
    let owo_dir = std::env::var("OWO_CONFIG_DIR").ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    resolve_owo_config_dir_from_env(owo_dir.as_deref(), xdg.as_deref(), home.as_deref())
}

/// Resolves the canonical `mux.toml` path under an explicit `home_dir` (`<home>/.config/owo/mux.toml`) (`RULE-027`).
pub fn mux_config_path_for_home(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".config")
        .join(OWO_CONFIG_DIR_NAME)
        .join(MUX_CONFIG_FILE_NAME)
}

/// Resolves the shared `owo.toml` path using `$OWO_CONFIG_DIR` -> `$XDG_CONFIG_HOME/owo` -> `$HOME/.config/owo/owo.toml`.
pub fn resolve_owo_shared_config_path_from_env(
    owo_config_dir: Option<&str>,
    xdg_config_home: Option<&str>,
    home_dir: Option<&str>,
) -> Option<PathBuf> {
    resolve_owo_config_dir_from_env(owo_config_dir, xdg_config_home, home_dir)
        .map(|dir| dir.join(OWO_SHARED_CONFIG_FILE_NAME))
}

/// Resolves the shared `owo.toml` path from the current process environment.
pub fn default_owo_shared_config_path() -> Option<PathBuf> {
    default_owo_config_dir().map(|dir| dir.join(OWO_SHARED_CONFIG_FILE_NAME))
}

/// Validates that `path` is non-empty, free of ASCII control bytes (even in non-UTF-8 paths), and free of `..` traversal components.
pub(crate) fn validate_config_path_safety(path: &Path) -> Result<(), HostConfigError> {
    if path.as_os_str().is_empty()
        || path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(u8::is_ascii_control)
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(HostConfigError::Io {
            path: path.display().to_string(),
            message: "config path must be non-empty without '..' or control characters".into(),
        });
    }
    Ok(())
}

/// Opens `path` as a non-symlink regular file (`O_NOFOLLOW | O_NONBLOCK` on macOS, `(dev, ino)`-checked on Unix) and reads at most `max_bytes` UTF-8 bytes.
pub(crate) fn read_regular_config_file_bounded(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<String>, HostConfigError> {
    validate_config_path_safety(path)?;
    let path_display = path.display().to_string();

    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(HostConfigError::Io {
                path: path_display,
                message: format!("stat failed: {err}"),
            });
        }
    };
    if !meta.file_type().is_file() {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "config file must be a regular file, not a symlink or directory".into(),
        });
    }

    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(target_os = "macos")]
    {
        open_options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let file = match open_options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(HostConfigError::Io {
                path: path_display,
                message: format!("open failed: {err}"),
            });
        }
    };
    let opened_meta = file.metadata().map_err(|err| HostConfigError::Io {
        path: path_display.clone(),
        message: format!("fstat failed: {err}"),
    })?;
    if !opened_meta.file_type().is_file() {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "config file must be a regular file".into(),
        });
    }
    #[cfg(unix)]
    if meta.dev() != opened_meta.dev() || meta.ino() != opened_meta.ino() {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "config file changed identity during open".into(),
        });
    }
    if opened_meta.len() > max_bytes as u64 {
        return Err(HostConfigError::Io {
            path: path_display,
            message: format!("config file exceeds maximum {max_bytes} bytes"),
        });
    }

    let read_limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(max_bytes)
            .min(max_bytes),
    );
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|err| HostConfigError::Io {
            path: path_display.clone(),
            message: format!("read failed: {err}"),
        })?;
    if bytes.len() > max_bytes {
        return Err(HostConfigError::Io {
            path: path_display,
            message: format!("config file exceeds maximum {max_bytes} bytes"),
        });
    }
    let content = String::from_utf8(bytes).map_err(|err| HostConfigError::Io {
        path: path_display,
        message: format!("invalid UTF-8: {err}"),
    })?;
    Ok(Some(content))
}

/// Active multi-line TOML string delimiter state tracked so embedded lines never spoof `[theme]` headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MultilineQuote {
    None,
    Double,
    Single,
}

/// Advances multi-line `"""` / `'''` quote state across `line`, returning whether the line ends inside a multi-line string.
pub(crate) fn advance_multiline_quote_state(line: &str, mut state: MultilineQuote) -> MultilineQuote {
    let bytes = line.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        match state {
            MultilineQuote::None => {
                if bytes[idx] == b'#' {
                    break;
                }
                if bytes[idx..].starts_with(b"\"\"\"") {
                    state = MultilineQuote::Double;
                    idx += 3;
                    continue;
                }
                if bytes[idx..].starts_with(b"'''") {
                    state = MultilineQuote::Single;
                    idx += 3;
                    continue;
                }
                if bytes[idx] == b'"' {
                    idx += 1;
                    while idx < bytes.len() {
                        if bytes[idx] == b'\\' {
                            idx += 2;
                            continue;
                        }
                        if bytes[idx] == b'"' {
                            idx += 1;
                            break;
                        }
                        idx += 1;
                    }
                    continue;
                }
                if bytes[idx] == b'\'' {
                    idx += 1;
                    while idx < bytes.len() {
                        if bytes[idx] == b'\'' {
                            idx += 1;
                            break;
                        }
                        idx += 1;
                    }
                    continue;
                }
                idx += 1;
            }
            MultilineQuote::Double => {
                if bytes[idx] == b'\\' {
                    idx += 2;
                    continue;
                }
                if bytes[idx..].starts_with(b"\"\"\"") {
                    state = MultilineQuote::None;
                    idx += 3;
                    continue;
                }
                idx += 1;
            }
            MultilineQuote::Single => {
                if bytes[idx..].starts_with(b"'''") {
                    state = MultilineQuote::None;
                    idx += 3;
                    continue;
                }
                idx += 1;
            }
        }
    }
    state
}

/// Returns `true` when `header` names the `[theme]` TOML table (unquoted or quoted).
fn is_theme_table_header(header: &str) -> bool {
    matches!(header, "theme" | "\"theme\"" | "'theme'")
}

/// Returns `true` when `key` names the `preset` key inside `[theme]` (unquoted or quoted).
fn is_theme_preset_key(key: &str) -> bool {
    matches!(key, "preset" | "\"preset\"" | "'preset'")
}

/// Returns `true` when `key` names a root-level dotted `theme.preset` key.
fn is_root_theme_preset_key(key: &str) -> bool {
    let Some((table, field)) = key.split_once('.') else {
        return false;
    };
    is_theme_table_header(table.trim()) && is_theme_preset_key(field.trim())
}

/// Extracts and validates `[theme].preset` (or root-level `theme.preset`) from `owo.toml` or `mux.toml`.
///
/// Ignores all sibling tables and other `[theme]` keys for forward compatibility.
pub fn parse_shared_theme_preset_toml(
    source: &str,
) -> Result<Option<ThemePreset>, HostConfigError> {
    let mut in_root = true;
    let mut in_theme = false;
    let mut multiline = MultilineQuote::None;
    let mut resolved: Option<ThemePreset> = None;

    for (index, raw_line) in source.lines().enumerate() {
        let line_num = index + 1;
        if multiline != MultilineQuote::None {
            multiline = advance_multiline_quote_state(raw_line, multiline);
            continue;
        }
        let next_multiline = advance_multiline_quote_state(raw_line, MultilineQuote::None);
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            multiline = next_multiline;
            continue;
        }
        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            in_root = false;
            in_theme = false;
            multiline = next_multiline;
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            in_root = false;
            in_theme = is_theme_table_header(inner.trim());
            multiline = next_multiline;
            continue;
        }

        let is_target_line = if in_theme {
            let (key, value) = parse_key_value(stripped, line_num)?;
            is_theme_preset_key(key).then_some(value)
        } else if in_root {
            let (key, value) = parse_key_value(stripped, line_num)?;
            is_root_theme_preset_key(key).then_some(value)
        } else {
            None
        };

        if let Some(raw_value) = is_target_line {
            if resolved.is_some() {
                return Err(HostConfigError::Parse {
                    line: line_num,
                    message: "duplicate `[theme].preset` key".into(),
                });
            }
            let raw_preset = parse_toml_string(raw_value, line_num)?;
            let preset =
                ThemePreset::parse(&raw_preset).map_err(|err| HostConfigError::InvalidField {
                    host_id: "theme".into(),
                    field: "preset",
                    reason: err.to_string(),
                })?;
            resolved = Some(preset);
        }
        multiline = next_multiline;
    }

    Ok(resolved)
}

/// Reads `path` with non-symlink `O_NOFOLLOW` and `MAX_OWO_SHARED_CONFIG_BYTES` bounds, returning its lowercase hex BLAKE3 digest.
pub fn read_config_file_blake3_bounded(path: &Path) -> Result<Option<String>, HostConfigError> {
    let Some(content) = read_regular_config_file_bounded(path, MAX_OWO_SHARED_CONFIG_BYTES)? else {
        return Ok(None);
    };
    Ok(Some(crate::blake3::blake3_hex(content.as_bytes())))
}

/// Reads and parses `[theme].preset` from `path` with non-symlink `O_NOFOLLOW` and `MAX_OWO_SHARED_CONFIG_BYTES` bounds.
pub fn load_shared_theme_preset_from_path(
    path: &Path,
) -> Result<Option<ThemePreset>, HostConfigError> {
    let Some(content) = read_regular_config_file_bounded(path, MAX_OWO_SHARED_CONFIG_BYTES)? else {
        return Ok(None);
    };
    parse_shared_theme_preset_toml(&content)
}

/// Resolves `[theme].preset` from `config_dir/owo.toml` with graceful fallback to `config_dir/mux.toml`.
///
/// Rejects empty, relative, traversal, or symlinked `config_dir` paths (`security.md` §5), and returns
/// `(resolved_preset, first_error)` without panicking so callers can log any malformed config while
/// falling back cleanly to `mux.toml`, `settings.json`, or `ThemePreset::OwoBrass`.
pub fn load_theme_preset_from_config_dir(
    config_dir: &Path,
) -> (Option<ThemePreset>, Option<HostConfigError>) {
    if !config_dir.is_absolute() {
        return (
            None,
            Some(HostConfigError::Io {
                path: config_dir.display().to_string(),
                message: "config directory must be an absolute path".into(),
            }),
        );
    }
    if let Err(err) = validate_config_path_safety(config_dir) {
        return (None, Some(err));
    }
    match fs::symlink_metadata(config_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return (
                None,
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: "config directory must be a real directory, not a symlink".into(),
                }),
            );
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return (None, None),
        Err(err) => {
            return (
                None,
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: format!("stat config directory failed: {err}"),
                }),
            );
        }
    }

    let owo_path = config_dir.join(OWO_SHARED_CONFIG_FILE_NAME);
    let owo_err = match load_shared_theme_preset_from_path(&owo_path) {
        Ok(Some(preset)) => return (Some(preset), None),
        Ok(None) => None,
        Err(err) => Some(err),
    };

    let mux_path = config_dir.join(MUX_CONFIG_FILE_NAME);
    match load_shared_theme_preset_from_path(&mux_path) {
        Ok(Some(preset)) => (Some(preset), owo_err),
        Ok(None) => (None, owo_err),
        Err(mux_err) => (None, owo_err.or(Some(mux_err))),
    }
}

/// Parsed `[logging]` configuration from `~/.config/owo/owo.toml` (`policies/logging.md` §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwoLoggingConfig {
    /// Global default log level (`logging.level`; defaults to `LogLevel::Info`).
    pub level: crate::LogLevel,
    /// Optional per-service override for `mux` (`logging.services.mux`).
    pub mux_level: Option<crate::LogLevel>,
    /// Optional max active file size in MiB (`1..=256`, default `10`).
    pub max_file_mb: Option<u64>,
    /// Optional retained rotated file count (`1..=32`, default `5`).
    pub max_rotated_files: Option<usize>,
}

impl Default for OwoLoggingConfig {
    fn default() -> Self {
        Self {
            level: crate::LogLevel::Info,
            mux_level: None,
            max_file_mb: None,
            max_rotated_files: None,
        }
    }
}

impl OwoLoggingConfig {
    /// Returns the configured level for `mux` (`logging.services.mux` -> `logging.level` -> `info`).
    ///
    /// `OWO_LOG` environment precedence is enforced automatically by `OwoLogger::effective_level()`.
    #[must_use]
    pub const fn effective_mux_level(&self) -> crate::LogLevel {
        match self.mux_level {
            Some(level) => level,
            None => self.level,
        }
    }
}

fn parse_logging_level_value(
    raw_value: &str,
    line_num: usize,
    field: &'static str,
) -> Result<crate::LogLevel, HostConfigError> {
    let raw = parse_toml_string(raw_value, line_num)?;
    crate::parse_log_level(&raw).ok_or_else(|| HostConfigError::InvalidField {
        host_id: "logging".into(),
        field,
        reason: format!("invalid log level `{raw}`"),
    })
}

fn parse_logging_u64_value(
    raw_value: &str,
    field: &'static str,
    min: u64,
    max: u64,
) -> Result<u64, HostConfigError> {
    let cleaned: String = raw_value.trim().chars().filter(|ch| *ch != '_').collect();
    let parsed = cleaned
        .parse::<u64>()
        .map_err(|_| HostConfigError::InvalidField {
            host_id: "logging".into(),
            field,
            reason: format!("expected integer in {min}..={max}"),
        })?;
    if !(min..=max).contains(&parsed) {
        return Err(HostConfigError::InvalidField {
            host_id: "logging".into(),
            field,
            reason: format!("value {parsed} outside allowed range {min}..={max}"),
        });
    }
    Ok(parsed)
}

/// Extracts and validates `[logging]` and `[logging.services]` from `owo.toml` (`policies/logging.md` §2).
///
/// Ignores all sibling tables and unknown keys for forward compatibility.
pub fn parse_shared_logging_config_toml(source: &str) -> Result<OwoLoggingConfig, HostConfigError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Root,
        Logging,
        LoggingServices,
        Other,
    }

    let mut section = Section::Root;
    let mut multiline = MultilineQuote::None;
    let mut config = OwoLoggingConfig::default();

    for (index, raw_line) in source.lines().enumerate() {
        let line_num = index + 1;
        if multiline != MultilineQuote::None {
            multiline = advance_multiline_quote_state(raw_line, multiline);
            continue;
        }
        let next_multiline = advance_multiline_quote_state(raw_line, MultilineQuote::None);
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            multiline = next_multiline;
            continue;
        }
        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            section = Section::Other;
            multiline = next_multiline;
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            let parts: Vec<&str> = inner
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            section = match parts.as_slice() {
                ["logging"] => Section::Logging,
                ["logging", "services"] => Section::LoggingServices,
                _ => Section::Other,
            };
            multiline = next_multiline;
            continue;
        }

        if section != Section::Other
            && let Ok((key, value)) = parse_key_value(stripped, line_num)
        {
            let parts: Vec<&str> = key
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            match (section, parts.as_slice()) {
                (Section::Logging, ["level"]) | (Section::Root, ["logging", "level"]) => {
                    config.level = parse_logging_level_value(value, line_num, "level")?;
                }
                (Section::Logging, ["max_file_mb"])
                | (Section::Root, ["logging", "max_file_mb"]) => {
                    config.max_file_mb = Some(parse_logging_u64_value(
                        value,
                        "max_file_mb",
                        owo_ctl::MIN_MAX_FILE_MB,
                        owo_ctl::MAX_MAX_FILE_MB,
                    )?);
                }
                (Section::Logging, ["max_rotated_files"])
                | (Section::Root, ["logging", "max_rotated_files"]) => {
                    let count = parse_logging_u64_value(
                        value,
                        "max_rotated_files",
                        owo_ctl::MIN_MAX_ROTATED_FILES as u64,
                        owo_ctl::MAX_MAX_ROTATED_FILES as u64,
                    )?;
                    config.max_rotated_files = Some(count as usize);
                }
                (Section::LoggingServices, ["mux"])
                | (Section::Logging, ["services", "mux"])
                | (Section::Root, ["logging", "services", "mux"]) => {
                    config.mux_level =
                        Some(parse_logging_level_value(value, line_num, "services.mux")?);
                }
                _ => {}
            }
        }
        multiline = next_multiline;
    }

    Ok(config)
}

/// Reads and parses `[logging]` from `path` with non-symlink `O_NOFOLLOW` and `MAX_OWO_SHARED_CONFIG_BYTES` bounds.
pub fn load_shared_logging_config_from_path(
    path: &Path,
) -> Result<OwoLoggingConfig, HostConfigError> {
    let Some(content) = read_regular_config_file_bounded(path, MAX_OWO_SHARED_CONFIG_BYTES)? else {
        return Ok(OwoLoggingConfig::default());
    };
    parse_shared_logging_config_toml(&content)
}

/// Loads `[logging]` from `config_dir/owo.toml` with graceful fallback to defaults on missing or invalid config.
#[must_use]
pub fn load_shared_logging_config_from_config_dir(
    config_dir: &Path,
) -> (OwoLoggingConfig, Option<HostConfigError>) {
    if !config_dir.is_absolute() {
        return (
            OwoLoggingConfig::default(),
            Some(HostConfigError::Io {
                path: config_dir.display().to_string(),
                message: "config directory must be an absolute path".into(),
            }),
        );
    }
    if let Err(err) = validate_config_path_safety(config_dir) {
        return (OwoLoggingConfig::default(), Some(err));
    }
    match fs::symlink_metadata(config_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return (
                OwoLoggingConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: "config directory must be a real directory, not a symlink".into(),
                }),
            );
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return (OwoLoggingConfig::default(), None);
        }
        Err(err) => {
            return (
                OwoLoggingConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: format!("stat config directory failed: {err}"),
                }),
            );
        }
    }

    let owo_path = config_dir.join(OWO_SHARED_CONFIG_FILE_NAME);
    match load_shared_logging_config_from_path(&owo_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (OwoLoggingConfig::default(), Some(err)),
    }
}

/// Canonical `[defaults]` agent and model configuration shared from `~/.config/owo/owo.toml`
/// (`policies/ui-design-governance.md` §5, `#679`, `#698`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwoSharedDefaultsConfig {
    /// Canonical default coding agent profile or command (`defaults.default_coding_agent`).
    pub default_coding_agent: Option<String>,
    /// Canonical default model identifier (`defaults.default_model`).
    pub default_model: Option<String>,
    /// Lazily start coupled Agent Terminals on first focus or prompt (default `true`, `#698`).
    pub lazy_start_coupled_driver: bool,
}

impl Default for OwoSharedDefaultsConfig {
    fn default() -> Self {
        Self {
            default_coding_agent: None,
            default_model: None,
            lazy_start_coupled_driver: true,
        }
    }
}

/// Extracts and validates `[defaults]` (`default_coding_agent`, `default_model`) from `owo.toml`.
///
/// Ignores all sibling tables and unknown keys for forward compatibility.
pub fn parse_shared_defaults_config_toml(
    source: &str,
) -> Result<OwoSharedDefaultsConfig, HostConfigError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Root,
        Defaults,
        Other,
    }

    let mut section = Section::Root;
    let mut multiline = MultilineQuote::None;
    let mut config = OwoSharedDefaultsConfig::default();

    for (index, raw_line) in source.lines().enumerate() {
        let line_num = index + 1;
        if multiline != MultilineQuote::None {
            multiline = advance_multiline_quote_state(raw_line, multiline);
            continue;
        }
        let next_multiline = advance_multiline_quote_state(raw_line, MultilineQuote::None);
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            multiline = next_multiline;
            continue;
        }
        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            section = Section::Other;
            multiline = next_multiline;
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            let parts: Vec<&str> = inner
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            section = match parts.as_slice() {
                ["defaults"] => Section::Defaults,
                _ => Section::Other,
            };
            multiline = next_multiline;
            continue;
        }

        if section != Section::Other
            && let Ok((key, value)) = parse_key_value(stripped, line_num)
        {
            let parts: Vec<&str> = key
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            match (section, parts.as_slice()) {
                (Section::Defaults, ["default_coding_agent"])
                | (Section::Root, ["defaults", "default_coding_agent"]) => {
                    let parsed = parse_toml_string(value, line_num)?;
                    let trimmed = parsed.trim();
                    if !crate::is_valid_agent_command(trimmed) {
                        return Err(HostConfigError::InvalidField {
                            host_id: "defaults".into(),
                            field: "default_coding_agent",
                            reason: format!(
                                "default_coding_agent `{trimmed}` must be a single command name or path without whitespace"
                            ),
                        });
                    }
                    config.default_coding_agent = Some(trimmed.to_string());
                }
                (Section::Defaults, ["default_model"])
                | (Section::Root, ["defaults", "default_model"]) => {
                    let parsed = parse_toml_string(value, line_num)?;
                    let trimmed = parsed.trim();
                    if trimmed.is_empty()
                        || trimmed.starts_with('-')
                        || trimmed.chars().any(|ch| ch.is_whitespace() || ch.is_control())
                    {
                        return Err(HostConfigError::InvalidField {
                            host_id: "defaults".into(),
                            field: "default_model",
                            reason: format!(
                                "default_model `{trimmed}` must be a non-empty model identifier without whitespace or leading `-`"
                            ),
                        });
                    }
                    config.default_model = Some(trimmed.to_string());
                }
                (Section::Defaults, ["lazy_start_coupled_driver"])
                | (Section::Root, ["defaults", "lazy_start_coupled_driver"]) => {
                    config.lazy_start_coupled_driver = parse_toml_bool(value, line_num)?;
                }
                _ => {}
            }
        }
        multiline = next_multiline;
    }

    Ok(config)
}

/// Reads and parses `[defaults]` from `path` with non-symlink `O_NOFOLLOW` and `MAX_OWO_SHARED_CONFIG_BYTES` bounds.
pub fn load_shared_defaults_config_from_path(
    path: &Path,
) -> Result<OwoSharedDefaultsConfig, HostConfigError> {
    let Some(content) = read_regular_config_file_bounded(path, MAX_OWO_SHARED_CONFIG_BYTES)? else {
        return Ok(OwoSharedDefaultsConfig::default());
    };
    parse_shared_defaults_config_toml(&content)
}

/// Loads `[defaults]` from `config_dir/owo.toml` with graceful fallback to empty defaults on missing or invalid config.
#[must_use]
pub fn load_shared_defaults_config_from_config_dir(
    config_dir: &Path,
) -> (OwoSharedDefaultsConfig, Option<HostConfigError>) {
    if !config_dir.is_absolute() {
        return (
            OwoSharedDefaultsConfig::default(),
            Some(HostConfigError::Io {
                path: config_dir.display().to_string(),
                message: "config directory must be an absolute path".into(),
            }),
        );
    }
    if let Err(err) = validate_config_path_safety(config_dir) {
        return (OwoSharedDefaultsConfig::default(), Some(err));
    }
    match fs::symlink_metadata(config_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return (
                OwoSharedDefaultsConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: "config directory must be a real directory, not a symlink".into(),
                }),
            );
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return (OwoSharedDefaultsConfig::default(), None);
        }
        Err(err) => {
            return (
                OwoSharedDefaultsConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: format!("stat config directory failed: {err}"),
                }),
            );
        }
    }

    let owo_path = config_dir.join(OWO_SHARED_CONFIG_FILE_NAME);
    match load_shared_defaults_config_from_path(&owo_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (OwoSharedDefaultsConfig::default(), Some(err)),
    }
}

/// Resolves `mux`'s configured log level from an `owod` `("control", "logging")` `StateTable` or `logging.changed` payload.
#[must_use]
pub fn resolve_logging_level_from_state_payload(
    payload: &serde_json::Map<String, serde_json::Value>,
) -> Option<crate::LogLevel> {
    let raw = payload
        .get("services")
        .and_then(serde_json::Value::as_object)
        .and_then(|svcs| svcs.get(crate::MUX_LOG_SERVICE_ID))
        .and_then(serde_json::Value::as_str)
        .or_else(|| payload.get("level").and_then(serde_json::Value::as_str))?;
    crate::parse_log_level(raw)
}

/// Tightens an existing `mux.toml` regular file owned by the current UID to `0o600` on Unix without following symlinks.
#[cfg(unix)]
fn tighten_owned_config_file_permissions(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_file() || meta.uid() != current_euid() {
        return;
    }
    if (meta.permissions().mode() & 0o777) == MUX_CONFIG_FILE_MODE {
        return;
    }
    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(target_os = "macos")]
    {
        open_options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let Ok(file) = open_options.open(path) else {
        return;
    };
    let Ok(opened_meta) = file.metadata() else {
        return;
    };
    if !opened_meta.file_type().is_file()
        || meta.dev() != opened_meta.dev()
        || meta.ino() != opened_meta.ino()
        || opened_meta.uid() != current_euid()
    {
        return;
    }
    if let Err(err) = file.set_permissions(fs::Permissions::from_mode(MUX_CONFIG_FILE_MODE)) {
        eprintln!(
            "owo-mux: failed to tighten permissions on {} to 0600: {err}",
            path.display()
        );
    }
}

/// No-op permission tightening stub on non-Unix platforms.
#[cfg(not(unix))]
fn tighten_owned_config_file_permissions(_path: &Path) {}

/// Reads `path`, returning `Ok(None)` when absent or `Err((path, io_err))` on any other I/O failure (`RULE-027`).
pub fn read_default_config_file(path: &Path) -> Result<Option<String>, (PathBuf, std::io::Error)> {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            tighten_owned_config_file_permissions(path);
            Ok(Some(content))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err((path.to_path_buf(), err)),
    }
}

impl OwoMuxConfig {
    /// Returns the configured `[local]` Host or the deterministic default fallback when omitted.
    pub fn resolved_local_host(&self) -> LocalHostConfig {
        self.local.clone().unwrap_or_default()
    }

    /// Returns remote Host entries excluding any entry matching the resolved local Host ID
    /// so a shared `mux.toml` works on both local and remote Hosts without self-SSH errors (`RULE-027`).
    pub fn effective_remote_hosts(&self) -> Vec<&RemoteHostConfig> {
        let local_id = self.resolved_local_host().id;
        self.hosts
            .iter()
            .filter(|remote| remote.id != local_id)
            .collect()
    }

    /// Resolves the canonical config file path (`$OWO_CONFIG_DIR/mux.toml`, `$XDG_CONFIG_HOME/owo/mux.toml`, or `~/.config/owo/mux.toml`).
    pub fn default_path() -> Option<PathBuf> {
        default_owo_config_dir().map(|dir| dir.join(MUX_CONFIG_FILE_NAME))
    }

    /// Always returns `None`; legacy config fallback has been retired.
    pub fn legacy_default_path() -> Option<PathBuf> {
        None
    }

    /// Loads configuration from `default_path()`, treating missing files as empty config (`PROG-074`).
    pub fn load_default() -> Result<Self, HostConfigError> {
        let Some(primary) = Self::default_path() else {
            return Ok(Self::default());
        };
        Self::load_from_path(&primary)
    }

    /// Loads and strictly validates configuration from `path`, treating missing files as empty config (`PROG-074`).
    pub fn load_from_path(path: &Path) -> Result<Self, HostConfigError> {
        match read_default_config_file(path) {
            Ok(Some(content)) => Self::parse_toml(&content),
            Ok(None) => Ok(Self::default()),
            Err((err_path, err)) => Err(HostConfigError::Io {
                path: err_path.display().to_string(),
                message: err.to_string(),
            }),
        }
    }

    /// Parses and validates `[local]`, `[hosts.<id>]`, and `[[hosts]]` tables from `mux.toml`.
    ///
    /// Unknown top-level sibling sections (such as `[tickets]` or `[keep_alive]`) are ignored
    /// so other OwO Mux panels can share `~/.config/owo/mux.toml` cleanly.
    pub fn parse_toml(source: &str) -> Result<Self, HostConfigError> {
        let mut local_draft: Option<LocalDraft> = None;
        let mut drafts: Vec<HostDraft> = Vec::new();
        let mut section = ParserSection::Root;
        let mut seen_schema_version = false;

        for (index, raw_line) in source.lines().enumerate() {
            let line_num = index + 1;
            let stripped = strip_toml_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }

            if let Some(inner) = stripped
                .strip_prefix("[[")
                .and_then(|value| value.strip_suffix("]]"))
            {
                let header = inner.trim();
                finish_section(
                    std::mem::replace(&mut section, ParserSection::Ignored),
                    &mut local_draft,
                    &mut drafts,
                );
                if header == "hosts" {
                    section = ParserSection::Host(Box::new(HostDraft::new(None, false)));
                } else if is_local_table_header(header) {
                    return Err(HostConfigError::Parse {
                        line: line_num,
                        message: "[local] must be a single table, not an array table [[local]]"
                            .into(),
                    });
                }
                continue;
            }

            if let Some(inner) = stripped
                .strip_prefix('[')
                .and_then(|value| value.strip_suffix(']'))
            {
                let header = inner.trim();
                finish_section(
                    std::mem::replace(&mut section, ParserSection::Ignored),
                    &mut local_draft,
                    &mut drafts,
                );
                if is_local_table_header(header) {
                    if local_draft.is_some() {
                        return Err(HostConfigError::Parse {
                            line: line_num,
                            message: "duplicate [local] section in mux.toml".into(),
                        });
                    }
                    section = ParserSection::Local(LocalDraft::new());
                } else if let Some(host_id) = header.strip_prefix("hosts.") {
                    let parsed_id = unquote_or_bare_key(host_id.trim(), line_num)?;
                    section = ParserSection::Host(Box::new(HostDraft::new(Some(parsed_id), true)));
                }
                continue;
            }

            match &mut section {
                ParserSection::Local(draft) => {
                    let (key, value) = parse_key_value(stripped, line_num)?;
                    draft.apply_field(key, value, line_num)?;
                }
                ParserSection::Host(draft) => {
                    let (key, value) = parse_key_value(stripped, line_num)?;
                    draft.apply_field(key, value, line_num)?;
                }
                ParserSection::Ignored => {}
                ParserSection::Root => {
                    let (key, value) = parse_key_value(stripped, line_num)?;
                    if key == "schema_version" {
                        if seen_schema_version {
                            return Err(HostConfigError::Parse {
                                line: line_num,
                                message: "duplicate `schema_version` in mux.toml".into(),
                            });
                        }
                        let parsed = parse_toml_uint::<u64>(value, line_num)?;
                        if parsed != MUX_CONFIG_SCHEMA_VERSION {
                            return Err(HostConfigError::Parse {
                                line: line_num,
                                message: format!(
                                    "unsupported `schema_version` {parsed} in mux.toml (expected {MUX_CONFIG_SCHEMA_VERSION})"
                                ),
                            });
                        }
                        seen_schema_version = true;
                    } else {
                        return Err(HostConfigError::Parse {
                            line: line_num,
                            message: "key-value pair outside any table section".into(),
                        });
                    }
                }
            }
        }

        finish_section(section, &mut local_draft, &mut drafts);

        let local = local_draft.map(LocalDraft::finish).transpose()?;

        let mut seen_ids = HashSet::new();
        let mut hosts = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let host = draft.finish()?;
            if !seen_ids.insert(host.id.as_str().to_string()) {
                return Err(HostConfigError::DuplicateHostId(host.id.to_string()));
            }
            hosts.push(host);
        }

        Ok(Self { local, hosts })
    }
}

/// Queries macOS's per-user `0o700` temp directory via `confstr(_CS_DARWIN_USER_TEMP_DIR)`.
///
/// Safety invariants: `buf` is a valid stack buffer of `DARWIN_CONFSTR_BUF_BYTES` bytes passed to
/// macOS `confstr(3)`, which writes at most `buf.len()` bytes including the terminating NUL when
/// its return value is in `1..=buf.len()`.
#[cfg(target_os = "macos")]
fn macos_darwin_user_temp_dir() -> Option<PathBuf> {
    unsafe extern "C" {
        fn confstr(name: c_int, buf: *mut c_char, len: usize) -> usize;
    }
    let mut buf = [0u8; DARWIN_CONFSTR_BUF_BYTES];
    let required = unsafe {
        confstr(
            CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
        )
    };
    if required <= 1 || required > buf.len() {
        return None;
    }
    let raw = std::str::from_utf8(&buf[..required - 1]).ok()?;
    sanitize_ssh_base_dir(Path::new(raw))
}

/// Non-macOS stub returning `None` so callers fall back to `$HOME/Library/Caches/owo-mux/ssh/`.
#[cfg(not(target_os = "macos"))]
fn macos_darwin_user_temp_dir() -> Option<PathBuf> {
    None
}

/// Returns `true` when `trimmed` targets a shared world-writable temp root (`/tmp`, `/private/tmp`, `/var/tmp`, or `/private/var/tmp`).
fn is_shared_tmp_path(trimmed: &str) -> bool {
    const FORBIDDEN_PREFIXES: [&str; 4] = ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"];
    FORBIDDEN_PREFIXES.iter().any(|prefix| {
        trimmed == *prefix
            || trimmed
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Rejects empty, relative, control-character, `%`-expanding, traversal (`..`/`.`), duplicate-slash, or shared `/tmp` roots before forming SSH `ControlPath`s.
fn sanitize_ssh_base_dir(candidate: &Path) -> Option<PathBuf> {
    let raw = candidate.to_str()?.trim();
    if raw.is_empty()
        || !raw.starts_with('/')
        || raw.contains("//")
        || raw.contains('%')
        || raw.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() || is_shared_tmp_path(trimmed) {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// Returns the current process effective UID via POSIX `geteuid(2)` on Unix.
///
/// Safety invariants: `geteuid(2)` takes no arguments, cannot fail, and returns `u32` (`uid_t`).
#[cfg(unix)]
pub(crate) fn current_euid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

/// Formats `<ssh_dir>/s-<hash>.sock`, choosing the longest hex width (`16`, `12`, or `8`) that fits `MAX_CONTROL_PATH_BYTES`.
fn format_bounded_control_socket_path(ssh_dir: &Path, hash: u64) -> Option<PathBuf> {
    let full_hex = format!("{hash:016x}");
    for hex_len in SSH_CONTROL_HASH_HEX_LENGTHS {
        let candidate = ssh_dir.join(format!("s-{}.sock", &full_hex[..hex_len]));
        if candidate.as_os_str().as_encoded_bytes().len() <= MAX_CONTROL_PATH_BYTES {
            return Some(candidate);
        }
    }
    None
}

/// Resolves a collision-resistant per-user OpenSSH `ControlPath` outside `/tmp`, preferring
/// `<darwin_temp_dir>/owo-ssh/s-<hash>.sock` and falling back to `<home_dir>/Library/Caches/owo-mux/ssh/s-<hash>.sock` (`RULE-027`).
///
/// Guarantees the returned path stays within `MAX_CONTROL_PATH_BYTES` (86 bytes, safely under
/// macOS's 104-byte `sun_path` after OpenSSH's 17-byte `.XXXXXXXXXXXXXXXX` suffix).
pub fn resolve_control_socket_path(
    host: &RemoteHostConfig,
    darwin_temp_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Result<PathBuf, HostConfigError> {
    let hash = fnv1a_64_pair(host.id.as_str(), &host.ssh_alias);
    if let Some(temp_dir) = darwin_temp_dir.and_then(sanitize_ssh_base_dir)
        && let Some(path) =
            format_bounded_control_socket_path(&temp_dir.join(SSH_CONTROL_TEMP_SUBDIR), hash)
    {
        return Ok(path);
    }
    if let Some(home) = home_dir.and_then(sanitize_ssh_base_dir)
        && let Some(path) =
            format_bounded_control_socket_path(&home.join(SSH_CONTROL_CACHE_RELATIVE_DIR), hash)
    {
        return Ok(path);
    }
    Err(HostConfigError::InvalidField {
        host_id: host.id.to_string(),
        field: "control_path",
        reason: format!(
            "unable to resolve a non-/tmp SSH control socket path within {MAX_CONTROL_PATH_BYTES} bytes"
        ),
    })
}

/// Resolves a validated per-user OpenSSH `ControlPath` outside `/tmp`, failing closed with
/// `HostConfigError` if neither macOS `confstr(_CS_DARWIN_USER_TEMP_DIR)` / `$DARWIN_USER_TEMP_DIR`
/// nor `~/Library/Caches/owo-mux/ssh/` yields an absolute path `<= MAX_CONTROL_PATH_BYTES`.
pub fn default_control_socket_path_checked(
    host: &RemoteHostConfig,
) -> Result<PathBuf, HostConfigError> {
    let env_darwin_temp = std::env::var("DARWIN_USER_TEMP_DIR")
        .ok()
        .and_then(|raw| sanitize_ssh_base_dir(Path::new(&raw)));
    let darwin_temp = macos_darwin_user_temp_dir().or(env_darwin_temp);
    let home = std::env::var("HOME")
        .ok()
        .and_then(|raw| sanitize_ssh_base_dir(Path::new(&raw)));
    resolve_control_socket_path(host, darwin_temp.as_deref(), home.as_deref())
}

/// Resolves the one-off command `ControlPath`: the tmux stream's socket with its `s-` prefix swapped
/// for `c-`, so large one-off replies ride their own SSH connection instead of queueing ahead of `%output`.
pub fn command_control_socket_path_checked(
    host: &RemoteHostConfig,
) -> Result<PathBuf, HostConfigError> {
    let stream_path = default_control_socket_path_checked(host)?;
    let command_name = stream_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("s-"))
        .map(|suffix| format!("c-{suffix}"))
        .ok_or_else(|| HostConfigError::InvalidField {
            host_id: host.id.to_string(),
            field: "control_path",
            reason: format!(
                "stream control socket {} lacks the s- prefix",
                stream_path.display()
            ),
        })?;
    Ok(stream_path.with_file_name(command_name))
}

/// Computes a short, collision-resistant per-user OpenSSH `ControlPath` under macOS's per-user
/// `0o700` temp directory (`confstr(_CS_DARWIN_USER_TEMP_DIR)` / `$DARWIN_USER_TEMP_DIR/owo-ssh/`),
/// falling back to `~/Library/Caches/owo-mux/ssh/` and never using `/tmp` or a relative path.
pub fn default_control_socket_path(host: &RemoteHostConfig) -> PathBuf {
    default_control_socket_path_checked(host).unwrap_or_default()
}

/// Prepares and validates the parent directory for an OpenSSH `ControlPath` socket fail-closed:
/// validates `socket_path` first (`PROG-064`), rejects symlinks, non-owned dirs, and existing
/// group/world-writable dirs (`mode & 0o022 != 0`), and enforces mode `0o700` via `O_NOFOLLOW` `fchmod`.
pub fn prepare_ssh_control_socket_dir(socket_path: &Path) -> Result<(), HostConfigError> {
    let path_display = socket_path.display().to_string();
    let Some(path_str) = socket_path.to_str() else {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "SSH control socket path must be valid UTF-8".into(),
        });
    };
    if path_str.is_empty()
        || path_str.len() > MAX_CONTROL_PATH_BYTES
        || !socket_path.is_absolute()
        || path_str.contains("//")
        || path_str.contains('%')
        || path_str.bytes().any(|byte| byte.is_ascii_control())
        || socket_path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
        || is_shared_tmp_path(path_str.trim_end_matches('/'))
    {
        return Err(HostConfigError::Io {
            path: path_display,
            message: format!(
                "SSH control socket path must be an absolute non-/tmp path <= {MAX_CONTROL_PATH_BYTES} bytes without traversal, '%', or control characters"
            ),
        });
    }

    let Some(parent) = socket_path.parent() else {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "SSH control socket path has no parent directory".into(),
        });
    };
    if parent.as_os_str().is_empty() {
        return Err(HostConfigError::Io {
            path: path_display,
            message: "SSH control socket parent directory cannot be empty".into(),
        });
    }

    #[cfg(unix)]
    let expected_uid = current_euid();

    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                let file_type = meta.file_type();
                let mode = meta.permissions().mode();
                if file_type.is_symlink()
                    || !file_type.is_socket()
                    || meta.uid() != expected_uid
                    || (mode & GROUP_AND_OTHER_BITS) != 0
                {
                    return Err(HostConfigError::Io {
                        path: path_display,
                        message: "existing SSH control socket path is unsafe (symlink, non-socket, wrong owner, or non-0600 permissions)".into(),
                    });
                }
            }
            #[cfg(not(unix))]
            if meta.file_type().is_symlink() {
                return Err(HostConfigError::Io {
                    path: path_display,
                    message: "existing SSH control socket path is a symlink".into(),
                });
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(HostConfigError::Io {
                path: path_display,
                message: format!("inspect SSH control socket path failed: {err}"),
            });
        }
    }

    match fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(HostConfigError::Io {
                    path: parent.display().to_string(),
                    message: "SSH control socket parent must be a real directory, not a symlink"
                        .into(),
                });
            }
            #[cfg(unix)]
            {
                if meta.uid() != expected_uid {
                    return Err(HostConfigError::Io {
                        path: parent.display().to_string(),
                        message: format!(
                            "SSH control socket dir owned by uid {} (expected {expected_uid})",
                            meta.uid()
                        ),
                    });
                }
                let existing_mode = meta.permissions().mode() & 0o777;
                if (existing_mode & GROUP_AND_OTHER_WRITE_BITS) != 0 {
                    return Err(HostConfigError::Io {
                        path: parent.display().to_string(),
                        message: format!(
                            "refusing group- or world-writable SSH control socket dir (mode 0o{existing_mode:03o})"
                        ),
                    });
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            builder.mode(SSH_CONTROL_DIR_MODE);
            builder
                .create(parent)
                .map_err(|create_err| HostConfigError::Io {
                    path: parent.display().to_string(),
                    message: format!("create SSH control socket dir failed: {create_err}"),
                })?;
        }
        Err(err) => {
            return Err(HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!("inspect SSH control socket dir failed: {err}"),
            });
        }
    }

    #[cfg(target_os = "macos")]
    {
        let dir_handle = fs::OpenOptions::new()
            .read(true)
            .custom_flags(MACOS_O_DIRECTORY | MACOS_O_NOFOLLOW)
            .open(parent)
            .map_err(|err| HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!(
                    "open SSH control socket dir without following symlinks failed: {err}"
                ),
            })?;
        let pre_meta = dir_handle.metadata().map_err(|err| HostConfigError::Io {
            path: parent.display().to_string(),
            message: format!("fstat SSH control socket dir failed: {err}"),
        })?;
        if !pre_meta.is_dir() || pre_meta.uid() != expected_uid {
            return Err(HostConfigError::Io {
                path: parent.display().to_string(),
                message: "SSH control socket dir is not an owned directory".into(),
            });
        }
        let pre_mode = pre_meta.permissions().mode() & 0o777;
        if (pre_mode & GROUP_AND_OTHER_WRITE_BITS) != 0 {
            return Err(HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!(
                    "refusing group- or world-writable SSH control socket dir (mode 0o{pre_mode:03o})"
                ),
            });
        }
        dir_handle
            .set_permissions(fs::Permissions::from_mode(SSH_CONTROL_DIR_MODE))
            .map_err(|err| HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!("fchmod 0700 failed: {err}"),
            })?;
        let verified = dir_handle.metadata().map_err(|err| HostConfigError::Io {
            path: parent.display().to_string(),
            message: format!("verify SSH control socket dir mode failed: {err}"),
        })?;
        let final_mode = verified.permissions().mode() & 0o777;
        if final_mode != SSH_CONTROL_DIR_MODE {
            return Err(HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!(
                    "SSH control socket dir has unsafe permissions 0o{final_mode:03o} (expected 0o{SSH_CONTROL_DIR_MODE:03o})"
                ),
            });
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        fs::set_permissions(parent, fs::Permissions::from_mode(SSH_CONTROL_DIR_MODE)).map_err(
            |err| HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!("chmod 0700 failed: {err}"),
            },
        )?;
        let verified_parent = fs::symlink_metadata(parent).map_err(|err| HostConfigError::Io {
            path: parent.display().to_string(),
            message: format!("verify SSH control socket dir failed: {err}"),
        })?;
        let mode = verified_parent.permissions().mode() & 0o777;
        if verified_parent.file_type().is_symlink()
            || !verified_parent.file_type().is_dir()
            || verified_parent.uid() != expected_uid
            || mode != SSH_CONTROL_DIR_MODE
        {
            return Err(HostConfigError::Io {
                path: parent.display().to_string(),
                message: format!(
                    "SSH control socket dir has unsafe metadata or mode 0o{mode:03o} (expected 0o{SSH_CONTROL_DIR_MODE:03o})"
                ),
            });
        }
    }

    Ok(())
}

/// Builds the remote shell command launching `tmux -C` over non-PTY `ssh -T` with Homebrew on `PATH`.
///
/// Uses `-u` before `-C` so `tmux` enables `CLIENT_UTF8` even under non-UTF-8 SSH locales (on
/// `tmux 3.8`, unset `CLIENT_UTF8` causes `utf8_sanitize()` to turn `\t` into `_`).
/// Uses single `-C` (not `-CC`) because `tmux -CC` calls `tcgetattr(STDIN_FILENO)` and fails over
/// non-PTY pipes; `ssh -T` already disables remote TTY echo and login banners.
///
/// When `adopt_existing_sessions` is enabled on the default `tmux` server and default session name,
/// attaches directly to any pre-existing `tmux` session so its panes stream live `%output`; otherwise
/// attaches or creates `host.tmux_session`.
pub fn build_remote_tmux_command(host: &RemoteHostConfig) -> Result<String, HostConfigError> {
    host.validate()?;
    let socket_flag = match &host.tmux_socket {
        Some(socket) => format!(" -L {}", quote_tmux_arg(socket)),
        None => String::new(),
    };
    let quoted_session = quote_tmux_arg(&host.tmux_session);

    if host.adopt_existing_sessions
        && host.tmux_socket.is_none()
        && host.tmux_session == DEFAULT_TMUX_SESSION_NAME
    {
        return Ok(format!(
            "export PATH=\"{REMOTE_HOMEBREW_PATH_PREFIX}:$PATH\"; if tmux has-session 2>/dev/null; then exec tmux -u -C attach-session; else exec tmux -u -C new-session -s {quoted_session}; fi"
        ));
    }

    Ok(format!(
        "export PATH=\"{REMOTE_HOMEBREW_PATH_PREFIX}:$PATH\"; exec tmux{socket_flag} -u -C new-session -A -s {quoted_session}"
    ))
}

/// Builds the exact OpenSSH argument list for `ControlMaster`/`ControlPersist` non-PTY transport.
pub fn build_ssh_control_args(
    host: &RemoteHostConfig,
    control_path: &str,
    remote_command: &str,
) -> Result<Vec<String>, HostConfigError> {
    host.validate()?;
    if control_path.trim().is_empty()
        || control_path.len() > MAX_CONTROL_PATH_BYTES
        || !Path::new(control_path).is_absolute()
        || control_path.contains('%')
        || Path::new(control_path)
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || control_path.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(HostConfigError::InvalidField {
            host_id: host.id.to_string(),
            field: "control_path",
            reason: format!(
                "must be an absolute path <= {MAX_CONTROL_PATH_BYTES} bytes, free of '..', '%', and control characters"
            ),
        });
    }

    let compression_value = if host.compression { "yes" } else { "no" };
    let persist_value = if host.control_persist_secs == 0 {
        "no".to_string()
    } else {
        host.control_persist_secs.to_string()
    };

    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "ControlMaster=auto".to_string(),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
        "-o".to_string(),
        format!("ControlPersist={persist_value}"),
        "-o".to_string(),
        format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        "-o".to_string(),
        format!("ServerAliveInterval={}", host.server_alive_interval_secs),
        "-o".to_string(),
        format!("ServerAliveCountMax={}", host.server_alive_count_max),
        "-o".to_string(),
        format!("Compression={compression_value}"),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];

    // Omit `ExitOnForwardFailure=yes` because an already-live `ControlPersist` master holds the
    // forwarded port; reconnects reusing the master must not fail on `Address already in use`.
    for forward in &host.local_forwards {
        args.push("-L".to_string());
        args.push(forward.clone());
    }

    args.push("--".to_string());
    args.push(host.ssh_alias.clone());
    args.push(remote_command.to_string());
    Ok(args)
}

/// Returns `true` when `dir` is an absolute POSIX path starting with `'/'` and free of ASCII control characters (`RULE-027`).
pub fn is_valid_absolute_remote_dir(dir: &str) -> bool {
    dir.starts_with('/') && !dir.bytes().any(|byte| byte.is_ascii_control())
}

/// Builds non-interactive OpenSSH arguments for running a single remote command over a warm `ControlPersist` socket (`RULE-027`).
///
/// When `remote_host_config` is present, uses `ControlMaster=auto` on the Host's one-off command
/// `ControlPath` (`command_control_socket_path_checked`), a master apart from the `tmux -C` stream's
/// and without `-L` forwards; goes direct when `control_persist_secs` is 0 or the socket directory can't be prepared.
pub fn build_ssh_multiplexed_command_args(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    remote_command: &str,
) -> Vec<String> {
    let (alive_interval, alive_count) = match remote_host_config {
        Some(config) => (
            config.server_alive_interval_secs,
            config.server_alive_count_max,
        ),
        None => (
            DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
            DEFAULT_SERVER_ALIVE_COUNT_MAX,
        ),
    };
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        "-o".to_string(),
        format!("ServerAliveInterval={alive_interval}"),
        "-o".to_string(),
        format!("ServerAliveCountMax={alive_count}"),
    ];

    // Persist 0 would make a one-off a foreground master that others' sessions hang on; go direct instead.
    let command_socket = remote_host_config
        .filter(|config| config.control_persist_secs > 0)
        .and_then(|config| {
            match command_control_socket_path_checked(config)
                .and_then(|path| prepare_ssh_control_socket_dir(&path).map(|()| path))
            {
                Ok(path) => Some((config, path)),
                // `ControlMaster=auto` exits 255 without the socket dir, so fall back to a direct connection.
                Err(err) => {
                    eprintln!("owo-mux one-off ssh to {ssh_alias} skipping multiplexing: {err}");
                    None
                }
            }
        });
    if let Some((config, socket_path)) = command_socket
        && let Some(control_path) = socket_path.to_str()
    {
        let compression_value = if config.compression { "yes" } else { "no" };
        args.extend([
            "-o".to_string(),
            "ControlMaster=auto".to_string(),
            "-o".to_string(),
            format!("ControlPath={control_path}"),
            "-o".to_string(),
            format!("ControlPersist={}", config.control_persist_secs),
            "-o".to_string(),
            format!("Compression={compression_value}"),
        ]);
    }

    args.push("--".to_string());
    args.push(ssh_alias.to_string());
    args.push(remote_command.to_string());
    args
}

/// Active TOML table state tracked while parsing `mux.toml` for remote `[[hosts]]` / `[hosts.<id>]` entries.
enum ParserSection {
    /// Top-level keys outside any table header.
    Root,
    /// Currently accumulating fields for the optional `[local]` Host table.
    Local(LocalDraft),
    /// Currently accumulating fields for one remote Host table.
    Host(Box<HostDraft>),
    /// Foreign table belonging to another feature (`[tickets]`, `[mcp]`, etc.), skipped cleanly.
    Ignored,
}

/// Returns `true` when `header` names the `[local]` TOML table (unquoted or single/double-quoted).
fn is_local_table_header(header: &str) -> bool {
    matches!(header, "local" | "\"local\"" | "'local'")
}

/// Splits a trimmed TOML `key = value` line on its first `=`, returning `HostConfigError::Parse` if `=` is absent.
pub(crate) fn parse_key_value(line: &str, line_num: usize) -> Result<(&str, &str), HostConfigError> {
    let (raw_key, raw_value) = line.split_once('=').ok_or_else(|| HostConfigError::Parse {
        line: line_num,
        message: format!("expected 'key = value', got {line:?}"),
    })?;
    Ok((raw_key.trim(), raw_value.trim()))
}

/// Commits the completed `ParserSection` draft into `local_draft` or `drafts` when entering the next table or EOF.
fn finish_section(
    section: ParserSection,
    local_draft: &mut Option<LocalDraft>,
    drafts: &mut Vec<HostDraft>,
) {
    match section {
        ParserSection::Local(finished) => *local_draft = Some(finished),
        ParserSection::Host(finished) => drafts.push(*finished),
        ParserSection::Root | ParserSection::Ignored => {}
    }
}

/// Mutable builder accumulating fields for `[local]` before constructing a validated `LocalHostConfig`.
#[derive(Debug)]
struct LocalDraft {
    /// Keys already seen in this `[local]` table, used to reject duplicates.
    seen_keys: HashSet<String>,
    /// Optional parsed `id` string before defaulting.
    id: Option<String>,
    /// Optional parsed `label` string before defaulting.
    label: Option<String>,
    persistent_tmux: Option<bool>,
    tmux_socket: Option<String>,
    tmux_session: Option<String>,
}

impl LocalDraft {
    /// Initializes an empty `LocalDraft` with no seen keys or parsed fields.
    fn new() -> Self {
        Self {
            seen_keys: HashSet::new(),
            id: None,
            label: None,
            persistent_tmux: None,
            tmux_socket: None,
            tmux_session: None,
        }
    }

    /// Parses and records one `[local]` key-value entry, failing on duplicate keys or unknown fields.
    fn apply_field(&mut self, key: &str, value: &str, line: usize) -> Result<(), HostConfigError> {
        if !self.seen_keys.insert(key.to_string()) {
            return Err(HostConfigError::Parse {
                line,
                message: format!("duplicate key {key:?} in [local] section"),
            });
        }
        match key {
            "id" => self.id = Some(parse_toml_string(value, line)?),
            "label" => self.label = Some(parse_toml_string(value, line)?),
            "persistent_tmux" => self.persistent_tmux = Some(parse_toml_bool(value, line)?),
            "tmux_socket" => self.tmux_socket = Some(parse_toml_string(value, line)?),
            "tmux_session" => self.tmux_session = Some(parse_toml_string(value, line)?),
            "default_shell" => {
                let shell = parse_toml_string(value, line)?;
                validate_schema_string("local", "default_shell", &shell, 256)?;
            }
            "default_agent" => {
                let agent = parse_toml_string(value, line)?;
                if agent.is_empty()
                    || agent.len() > 32
                    || !agent.as_bytes()[0].is_ascii_lowercase()
                        && !agent.as_bytes()[0].is_ascii_digit()
                    || !agent.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-')
                    })
                {
                    return Err(HostConfigError::InvalidField {
                        host_id: "local".into(),
                        field: "default_agent",
                        reason: "must match ^[a-z0-9][a-z0-9_-]{0,31}$".into(),
                    });
                }
            }
            "default_cwd" => {
                let cwd = parse_toml_string(value, line)?;
                validate_schema_string("local", "default_cwd", &cwd, 512)?;
            }
            "scrollback_lines" => {
                let lines = parse_toml_uint::<u32>(value, line)?;
                if !(500..=200_000).contains(&lines) {
                    return Err(HostConfigError::InvalidField {
                        host_id: "local".into(),
                        field: "scrollback_lines",
                        reason: "must be between 500 and 200000".into(),
                    });
                }
            }
            "sticky_sessions" | "restore_on_launch" | "auto_respawn_local_pty" => {
                let _ = parse_toml_bool(value, line)?;
            }
            other => {
                return Err(HostConfigError::UnknownField {
                    host_id: "local".into(),
                    field: other.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Finalizes `LocalDraft` into a validated `LocalHostConfig`, applying deterministic defaults for omitted fields.
    fn finish(self) -> Result<LocalHostConfig, HostConfigError> {
        let (id, label) = match (self.id, self.label) {
            (Some(id), Some(label)) => (id, label),
            (Some(id), None) => {
                let label = id.clone();
                (id, label)
            }
            (None, Some(label)) => (DEFAULT_LOCAL_HOST_ID.to_string(), label),
            (None, None) => (
                DEFAULT_LOCAL_HOST_ID.to_string(),
                DEFAULT_LOCAL_HOST_LABEL.to_string(),
            ),
        };
        let config = LocalHostConfig {
            id: HostId::new(id),
            label,
            persistent_tmux: self.persistent_tmux.unwrap_or(true),
            tmux_socket: self
                .tmux_socket
                .unwrap_or_else(|| DEFAULT_LOCAL_TMUX_SOCKET.to_string()),
            tmux_session: self
                .tmux_session
                .unwrap_or_else(|| DEFAULT_LOCAL_TMUX_SESSION.to_string()),
        };
        config.validate()?;
        Ok(config)
    }
}

/// Mutable builder accumulating fields for one remote SSH Host entry before `RemoteHostConfig::validate`.
#[derive(Debug)]
struct HostDraft {
    /// Parsed Host identifier from `[hosts.<id>]` or an explicit `id = ...` field.
    id: Option<String>,
    /// Whether `id` came from the `[hosts.<id>]` table header (disallowing a conflicting `id =` key).
    id_from_table_header: bool,
    /// Keys already seen in this table, used to reject duplicate entries.
    seen_keys: HashSet<String>,
    /// Optional parsed display label; defaults to `id` if omitted.
    label: Option<String>,
    /// Optional parsed OpenSSH alias; defaults to `id` if omitted.
    ssh_alias: Option<String>,
    /// Optional parsed `tmux` socket name (`-L`).
    tmux_socket: Option<String>,
    /// Optional parsed anchor `tmux` session name.
    tmux_session: Option<String>,
    /// Optional parsed `adopt_existing_sessions` override.
    adopt_existing_sessions: Option<bool>,
    /// Optional parsed OpenSSH `Compression` override.
    compression: Option<bool>,
    /// Optional parsed `ControlPersist` seconds override.
    control_persist_secs: Option<u64>,
    /// Optional parsed `ServerAliveInterval` seconds override.
    server_alive_interval_secs: Option<u64>,
    /// Optional parsed `ServerAliveCountMax` override.
    server_alive_count_max: Option<u32>,
    /// Optional parsed `tmux` `pause-after` seconds override.
    pause_after_secs: Option<u32>,
    /// Parsed OpenSSH `-L` local port-forwarding specs.
    local_forwards: Vec<String>,
    /// Optional parsed default remote working directory.
    default_working_directory: Option<String>,
    /// Optional parsed absolute remote directory override for Finder file drops.
    drop_staging_dir: Option<String>,
}

impl HostDraft {
    /// Initializes an empty `HostDraft`, optionally pre-populated with an id parsed from `[hosts.<id>]`.
    fn new(id: Option<String>, id_from_table_header: bool) -> Self {
        Self {
            id,
            id_from_table_header,
            seen_keys: HashSet::new(),
            label: None,
            ssh_alias: None,
            tmux_socket: None,
            tmux_session: None,
            adopt_existing_sessions: None,
            compression: None,
            control_persist_secs: None,
            server_alive_interval_secs: None,
            server_alive_count_max: None,
            pause_after_secs: None,
            local_forwards: Vec::new(),
            default_working_directory: None,
            drop_staging_dir: None,
        }
    }

    /// Returns the draft's configured host id or `"<unnamed>"` for error diagnostics.
    fn host_id_hint(&self) -> String {
        self.id.clone().unwrap_or_else(|| "<unnamed>".to_string())
    }

    /// Parses and records one `key = value` entry on this draft, rejecting duplicate or unknown keys.
    fn apply_field(&mut self, key: &str, value: &str, line: usize) -> Result<(), HostConfigError> {
        if !self.seen_keys.insert(key.to_string()) {
            return Err(HostConfigError::Parse {
                line,
                message: format!("duplicate key {key:?} in host section"),
            });
        }

        match key {
            "id" => {
                if self.id_from_table_header {
                    return Err(HostConfigError::Parse {
                        line,
                        message: "cannot override table header id inside [hosts.<id>]".into(),
                    });
                }
                self.id = Some(parse_toml_string(value, line)?);
            }
            "label" => self.label = Some(parse_toml_string(value, line)?),
            "ssh_alias" | "hostname" => {
                if self.ssh_alias.is_some() {
                    return Err(HostConfigError::Parse {
                        line,
                        message:
                            "cannot specify both \"ssh_alias\" and \"hostname\" in the same host section"
                                .into(),
                    });
                }
                self.ssh_alias = Some(parse_toml_string(value, line)?);
            }
            "user" => {
                let user = parse_toml_string(value, line)?;
                if user.is_empty()
                    || user.len() > 64
                    || !user.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
                {
                    return Err(HostConfigError::InvalidField {
                        host_id: self.host_id_hint(),
                        field: "user",
                        reason: "must match ^[A-Za-z0-9._-]{1,64}$".into(),
                    });
                }
            }
            "port" => {
                let port = parse_toml_uint::<u16>(value, line)?;
                if port == 0 {
                    return Err(HostConfigError::InvalidField {
                        host_id: self.host_id_hint(),
                        field: "port",
                        reason: "must be between 1 and 65535".into(),
                    });
                }
            }
            "identity_file" => {
                let path = parse_toml_string(value, line)?;
                validate_schema_string(&self.host_id_hint(), "identity_file", &path, 512)?;
            }
            "tmux_binary" => {
                let binary = parse_toml_string(value, line)?;
                validate_schema_string(&self.host_id_hint(), "tmux_binary", &binary, 256)?;
            }
            "macos_aqua_bootstrap" => {
                let _ = parse_toml_bool(value, line)?;
            }
            "tmux_socket" => self.tmux_socket = Some(parse_toml_string(value, line)?),
            "tmux_session" => self.tmux_session = Some(parse_toml_string(value, line)?),
            "adopt_existing_sessions" => {
                self.adopt_existing_sessions = Some(parse_toml_bool(value, line)?)
            }
            "compression" => self.compression = Some(parse_toml_bool(value, line)?),
            "control_persist_secs" => {
                self.control_persist_secs = Some(parse_toml_uint(value, line)?)
            }
            "server_alive_interval_secs" => {
                self.server_alive_interval_secs = Some(parse_toml_uint(value, line)?)
            }
            "server_alive_count_max" => {
                self.server_alive_count_max = Some(parse_toml_uint(value, line)?)
            }
            "pause_after_secs" => self.pause_after_secs = Some(parse_toml_uint(value, line)?),
            "local_forwards" => self.local_forwards = parse_toml_string_array(value, line)?,
            "default_working_directory" | "default_cwd" => {
                if self.default_working_directory.is_some() {
                    return Err(HostConfigError::Parse {
                        line,
                        message: "cannot specify both \"default_working_directory\" and \"default_cwd\" in the same host section".into(),
                    });
                }
                self.default_working_directory = Some(parse_toml_string(value, line)?);
            }
            "drop_staging_dir" => self.drop_staging_dir = Some(parse_toml_string(value, line)?),
            other => {
                return Err(HostConfigError::UnknownField {
                    host_id: self.host_id_hint(),
                    field: other.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Finalizes defaults and validates the completed `RemoteHostConfig`, failing if `id` or `ssh_alias` is missing.
    fn finish(self) -> Result<RemoteHostConfig, HostConfigError> {
        let host_id = self
            .id
            .ok_or_else(|| HostConfigError::MissingRequiredField {
                host_id: "<unnamed>".to_string(),
                field: "id",
            })?;
        let ssh_alias = self
            .ssh_alias
            .ok_or_else(|| HostConfigError::MissingRequiredField {
                host_id: host_id.clone(),
                field: "ssh_alias",
            })?;
        let label = self.label.unwrap_or_else(|| host_id.clone());

        let config = RemoteHostConfig {
            id: HostId::new(host_id),
            label,
            ssh_alias,
            tmux_socket: self.tmux_socket,
            tmux_session: self
                .tmux_session
                .unwrap_or_else(|| DEFAULT_TMUX_SESSION_NAME.to_string()),
            adopt_existing_sessions: self.adopt_existing_sessions.unwrap_or(true),
            compression: self.compression.unwrap_or(false),
            control_persist_secs: self
                .control_persist_secs
                .unwrap_or(DEFAULT_CONTROL_PERSIST_SECS),
            server_alive_interval_secs: self
                .server_alive_interval_secs
                .unwrap_or(DEFAULT_SERVER_ALIVE_INTERVAL_SECS),
            server_alive_count_max: self
                .server_alive_count_max
                .unwrap_or(DEFAULT_SERVER_ALIVE_COUNT_MAX),
            pause_after_secs: self.pause_after_secs.unwrap_or(DEFAULT_PAUSE_AFTER_SECS),
            local_forwards: self.local_forwards,
            default_working_directory: self.default_working_directory,
            drop_staging_dir: self.drop_staging_dir,
        };
        config.validate()?;
        Ok(config)
    }
}

/// Computes a deterministic 64-bit FNV-1a hash over `(first, NUL, second)` for short collision-resistant socket filenames.
fn fnv1a_64_pair(first: &str, second: &str) -> u64 {
    let mut hash = FNV1A_64_OFFSET_BASIS;
    for byte in first
        .as_bytes()
        .iter()
        .chain(std::iter::once(&0_u8))
        .chain(second.as_bytes().iter())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

/// Validates that `host_id` is non-empty, not `.` or `..`, does not start with `'-'`, and contains only ASCII `[A-Za-z0-9._-]`.
pub(crate) fn validate_host_id(host_id: &str) -> Result<(), HostConfigError> {
    if host_id.trim().is_empty()
        || host_id == "."
        || host_id == ".."
        || host_id.starts_with('-')
        || !host_id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.'
        })
    {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field: "id",
            reason:
                "must start with an ASCII letter, digit, '_', or '.' (not '.'/'..') and contain only ASCII letters, digits, '-', '_', or '.'"
                    .into(),
        });
    }
    Ok(())
}

/// Validates that `label` is non-blank and contains no ASCII control characters.
fn validate_host_label(host_id: &str, label: &str) -> Result<(), HostConfigError> {
    if label.trim().is_empty() || label.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field: "label",
            reason: "must be non-empty and free of control characters".into(),
        });
    }
    Ok(())
}

/// Validates a non-empty, control-char-free schema string bounded by `max_len` bytes.
fn validate_schema_string(
    host_id: &str,
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), HostConfigError> {
    if value.trim().is_empty()
        || value.len() > max_len
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field,
            reason: format!(
                "must be non-empty, at most {max_len} bytes, and free of control characters"
            ),
        });
    }
    Ok(())
}

/// Validates that an SSH argument token is non-empty, free of whitespace/control chars, and optionally not starting with `'-'`.
fn validate_ssh_token(
    host_id: &str,
    field: &'static str,
    value: &str,
    reject_leading_dash: bool,
) -> Result<(), HostConfigError> {
    if value.is_empty() {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field,
            reason: "cannot be empty".into(),
        });
    }
    if reject_leading_dash && value.starts_with('-') {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field,
            reason: "cannot start with '-'".into(),
        });
    }
    if value
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return Err(HostConfigError::InvalidField {
            host_id: host_id.to_string(),
            field,
            reason: "cannot contain whitespace or control characters".into(),
        });
    }
    Ok(())
}

/// Returns the prefix of `line` before the first unquoted `#` comment delimiter.
pub(crate) fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Parses a bare (`[A-Za-z0-9_-]+`) or quoted TOML table key, failing with `HostConfigError::Parse` on invalid syntax.
fn unquote_or_bare_key(raw: &str, line: usize) -> Result<String, HostConfigError> {
    if raw.starts_with('"') || raw.starts_with('\'') {
        parse_toml_string(raw, line)
    } else if is_bare_toml_key(raw) {
        Ok(raw.to_string())
    } else {
        Err(HostConfigError::Parse {
            line,
            message: format!("invalid table key {raw:?}"),
        })
    }
}

/// Parses a single-quoted literal or double-quoted escaped TOML string value.
pub(crate) fn parse_toml_string(raw: &str, line: usize) -> Result<String, HostConfigError> {
    if let Some(inner) = raw
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
    {
        if inner.contains('\'') {
            return Err(HostConfigError::Parse {
                line,
                message: format!("unexpected single quote inside literal string {raw:?}"),
            });
        }
        return Ok(inner.to_string());
    }
    let Some(inner) = raw
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Err(HostConfigError::Parse {
            line,
            message: format!("expected quoted string, got {raw:?}"),
        });
    };

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            return Err(HostConfigError::Parse {
                line,
                message: format!("unescaped quote inside double-quoted string {raw:?}"),
            });
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            other => {
                return Err(HostConfigError::Parse {
                    line,
                    message: format!("unsupported escape sequence \\{other:?}"),
                });
            }
        }
    }
    Ok(out)
}

/// Parses a strict TOML boolean literal (`"true"` or `"false"`).
fn parse_toml_bool(raw: &str, line: usize) -> Result<bool, HostConfigError> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(HostConfigError::Parse {
            line,
            message: format!("expected boolean true/false, got {raw:?}"),
        }),
    }
}

/// Parses an underscore-tolerant TOML unsigned integer into `T`.
fn parse_toml_uint<T: FromStr>(raw: &str, line: usize) -> Result<T, HostConfigError> {
    let cleaned = raw.replace('_', "");
    cleaned.parse::<T>().map_err(|_| HostConfigError::Parse {
        line,
        message: format!("expected unsigned integer, got {raw:?}"),
    })
}

/// Parses a single-line TOML string array `["a", "b"]` into a `Vec<String>`.
pub(crate) fn parse_toml_string_array(raw: &str, line: usize) -> Result<Vec<String>, HostConfigError> {
    let Some(inner) = raw
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return Err(HostConfigError::Parse {
            line,
            message: format!("expected string array '[...]', got {raw:?}"),
        });
    };
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut start = 0;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for (idx, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            ',' if !in_double && !in_single => {
                let piece = trimmed[start..idx].trim();
                if piece.is_empty() {
                    return Err(HostConfigError::Parse {
                        line,
                        message: "empty array element before ','".into(),
                    });
                }
                items.push(parse_toml_string(piece, line)?);
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = trimmed[start..].trim();
    if !tail.is_empty() {
        items.push(parse_toml_string(tail, line)?);
    }
    Ok(items)
}

/// Returns `true` when `key` can be serialized as an unquoted bare TOML table key (`[A-Za-z0-9_-]+`).
fn is_bare_toml_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Formats `value` as a double-quoted TOML string literal with standard escape sequences.
fn format_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Formats the `[hosts.<id>]` TOML table header, quoting `host_id` when it is not a bare key.
fn format_host_table_header(host_id: &str) -> String {
    if is_bare_toml_key(host_id) {
        format!("[hosts.{host_id}]")
    } else {
        format!("[hosts.{}]", format_toml_string(host_id))
    }
}

/// Formats a validated `RemoteHostConfig` as a minimal `[hosts.<id>]` TOML table block.
fn format_remote_host_toml_section(host: &RemoteHostConfig) -> String {
    let mut lines = Vec::new();
    lines.push(format_host_table_header(host.id.as_str()));
    lines.push(format!("label = {}", format_toml_string(&host.label)));
    lines.push(format!(
        "ssh_alias = {}",
        format_toml_string(&host.ssh_alias)
    ));
    if let Some(socket) = &host.tmux_socket {
        lines.push(format!("tmux_socket = {}", format_toml_string(socket)));
    }
    if host.tmux_session != DEFAULT_TMUX_SESSION_NAME {
        lines.push(format!(
            "tmux_session = {}",
            format_toml_string(&host.tmux_session)
        ));
    }
    if !host.adopt_existing_sessions {
        lines.push("adopt_existing_sessions = false".to_string());
    }
    if host.compression {
        lines.push("compression = true".to_string());
    }
    if host.control_persist_secs != DEFAULT_CONTROL_PERSIST_SECS {
        lines.push(format!(
            "control_persist_secs = {}",
            host.control_persist_secs
        ));
    }
    if host.server_alive_interval_secs != DEFAULT_SERVER_ALIVE_INTERVAL_SECS {
        lines.push(format!(
            "server_alive_interval_secs = {}",
            host.server_alive_interval_secs
        ));
    }
    if host.server_alive_count_max != DEFAULT_SERVER_ALIVE_COUNT_MAX {
        lines.push(format!(
            "server_alive_count_max = {}",
            host.server_alive_count_max
        ));
    }
    if host.pause_after_secs != DEFAULT_PAUSE_AFTER_SECS {
        lines.push(format!("pause_after_secs = {}", host.pause_after_secs));
    }
    if !host.local_forwards.is_empty() {
        let formatted_items: Vec<String> = host
            .local_forwards
            .iter()
            .map(|item| format_toml_string(item))
            .collect();
        lines.push(format!("local_forwards = [{}]", formatted_items.join(", ")));
    }
    if let Some(dir) = &host.default_working_directory {
        lines.push(format!(
            "default_working_directory = {}",
            format_toml_string(dir)
        ));
    }
    if let Some(dir) = &host.drop_staging_dir {
        lines.push(format!("drop_staging_dir = {}", format_toml_string(dir)));
    }
    lines.join("\n")
}

/// Ensures `source` declares a root-level `schema_version = 1` without duplicating an existing entry.
fn ensure_mux_toml_schema_version(source: &str) -> String {
    let has_root_schema_version = source
        .lines()
        .enumerate()
        .map(|(index, raw_line)| (index + 1, strip_toml_comment(raw_line).trim()))
        .take_while(|(_, stripped)| !stripped.starts_with('['))
        .filter(|(_, stripped)| !stripped.is_empty())
        .any(|(line_num, stripped)| {
            parse_key_value(stripped, line_num).is_ok_and(|(key, _)| key == "schema_version")
        });
    if has_root_schema_version {
        return source.to_string();
    }
    let trimmed = source.trim_start_matches(['\n', '\r']);
    if trimmed.trim().is_empty() {
        format!("schema_version = {MUX_CONFIG_SCHEMA_VERSION}\n")
    } else {
        format!("schema_version = {MUX_CONFIG_SCHEMA_VERSION}\n\n{trimmed}")
    }
}

/// Appends a validated `[hosts.<id>]` section to `source` while preserving all existing TOML sections verbatim (`PROG-064`, `PROG-075`).
///
/// Ensures root-level `schema_version = 1` is present in the output. Fails without mutating when
/// `host` is invalid, `source` is malformed TOML, `host.id` matches the resolved `[local]` Host ID,
/// or `host.id` already exists in `source`.
pub fn add_remote_host_to_toml(
    source: &str,
    host: &RemoteHostConfig,
) -> Result<String, HostConfigError> {
    host.validate()?;
    let existing = OwoMuxConfig::parse_toml(source)?;
    if existing.resolved_local_host().id == host.id {
        return Err(HostConfigError::InvalidField {
            host_id: host.id.to_string(),
            field: "id",
            reason: "cannot match the local host id".into(),
        });
    }
    if existing.hosts.iter().any(|entry| entry.id == host.id) {
        return Err(HostConfigError::DuplicateHostId(host.id.to_string()));
    }

    let section = format_remote_host_toml_section(host);
    let base = ensure_mux_toml_schema_version(source);
    let trimmed_end = base.trim_end_matches(['\n', '\r']);
    let updated = format!("{trimmed_end}\n\n{section}\n");
    OwoMuxConfig::parse_toml(&updated)?;
    Ok(updated)
}

/// Logical TOML section slice tracked while surgically removing one remote Host entry.
enum TomlSectionKind {
    /// Preamble or non-host section preserved verbatim.
    Other,
    /// Named `[hosts.<id>]` table with its parsed Host identifier.
    NamedHost(String),
    /// Array-of-tables `[[hosts]]` block whose `id = ...` key is resolved from its body.
    ArrayHost(Option<String>),
}

/// Removes the `[hosts.<id>]` or `[[hosts]]` table matching `host_id` from `source`, preserving all other sections verbatim.
///
/// Returns `(updated_toml, true)` when an entry was removed, or `(source, false)` when `host_id` was absent.
/// Fails without mutating if `source` is malformed TOML (`PROG-064`).
pub fn remove_remote_host_from_toml(
    source: &str,
    host_id: &HostId,
) -> Result<(String, bool), HostConfigError> {
    let existing = OwoMuxConfig::parse_toml(source)?;
    if !existing.hosts.iter().any(|entry| &entry.id == host_id) {
        return Ok((source.to_string(), false));
    }

    let mut sections: Vec<(TomlSectionKind, Vec<&str>)> = Vec::new();
    let mut current_kind = TomlSectionKind::Other;
    let mut current_lines: Vec<&str> = Vec::new();

    for (index, raw_line) in source.lines().enumerate() {
        let line_num = index + 1;
        let stripped = strip_toml_comment(raw_line).trim();
        if let Some(inner) = stripped
            .strip_prefix("[[")
            .and_then(|value| value.strip_suffix("]]"))
        {
            if !current_lines.is_empty() {
                sections.push((current_kind, current_lines));
                current_lines = Vec::new();
            }
            let header = inner.trim();
            current_kind = if header == "hosts" {
                TomlSectionKind::ArrayHost(None)
            } else {
                TomlSectionKind::Other
            };
            current_lines.push(raw_line);
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            if !current_lines.is_empty() {
                sections.push((current_kind, current_lines));
                current_lines = Vec::new();
            }
            let header = inner.trim();
            current_kind = if let Some(raw_id) = header.strip_prefix("hosts.") {
                TomlSectionKind::NamedHost(unquote_or_bare_key(raw_id.trim(), line_num)?)
            } else {
                TomlSectionKind::Other
            };
            current_lines.push(raw_line);
            continue;
        }

        if let TomlSectionKind::ArrayHost(ref mut resolved_id) = current_kind
            && !stripped.is_empty()
            && let Ok((key, value)) = parse_key_value(stripped, line_num)
            && key == "id"
        {
            *resolved_id = Some(parse_toml_string(value, line_num)?);
        }
        current_lines.push(raw_line);
    }
    if !current_lines.is_empty() {
        sections.push((current_kind, current_lines));
    }

    let mut kept_lines: Vec<&str> = Vec::new();
    let mut removed = false;
    for (kind, lines) in sections {
        let is_target = match kind {
            TomlSectionKind::NamedHost(id) => id == host_id.as_str(),
            TomlSectionKind::ArrayHost(Some(id)) => id == host_id.as_str(),
            TomlSectionKind::ArrayHost(None) | TomlSectionKind::Other => false,
        };
        if is_target {
            removed = true;
            let preserved_header = trailing_section_header_comments(&lines);
            if !preserved_header.is_empty() {
                if !kept_lines.is_empty()
                    && kept_lines
                        .last()
                        .is_some_and(|line| !line.trim().is_empty())
                {
                    kept_lines.push("");
                }
                kept_lines.extend_from_slice(preserved_header);
            }
            continue;
        }
        kept_lines.extend(lines);
    }

    while kept_lines
        .first()
        .is_some_and(|line| line.trim().is_empty())
    {
        kept_lines.remove(0);
    }
    while kept_lines.last().is_some_and(|line| line.trim().is_empty()) {
        kept_lines.pop();
    }

    let raw_updated = if kept_lines.is_empty() {
        String::new()
    } else {
        let mut joined = kept_lines.join("\n");
        joined.push('\n');
        joined
    };
    let updated = ensure_mux_toml_schema_version(&raw_updated);
    OwoMuxConfig::parse_toml(&updated)?;
    Ok((updated, removed))
}

/// Extracts a trailing contiguous `#` comment block separated by a blank line from a dropped table's keys
/// so comments placed immediately above the following TOML section survive removal.
fn trailing_section_header_comments<'a, 'b>(lines: &'b [&'a str]) -> &'b [&'a str] {
    let mut start = lines.len();
    while start > 0 && lines[start - 1].trim().starts_with('#') {
        start -= 1;
    }
    if start < lines.len() && start > 0 && lines[start - 1].trim().is_empty() {
        &lines[start..]
    } else {
        &[]
    }
}

/// Atomically writes `mux.toml` with root `schema_version = 1`, `0o700` parent directory permissions,
/// and `0o600` file permissions (safely tightening any legacy `0o644` file owned by the current UID),
/// invoking `before_write(&digest)` before the atomic rename and returning the lowercase hex BLAKE3 digest.
fn write_mux_config_atomic_with_hook(
    primary: &Path,
    content: &str,
    before_write: impl FnOnce(&str),
) -> Result<String, HostConfigError> {
    let normalized = ensure_mux_toml_schema_version(content);
    let digest = crate::blake3::blake3_hex(normalized.as_bytes());
    if let Some(parent) = primary.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        ensure_private_directory_strict(parent).map_err(|(context, err)| HostConfigError::Io {
            path: primary.display().to_string(),
            message: format!("{context}: {err}"),
        })?;
    }
    tighten_owned_config_file_permissions(primary);
    before_write(&digest);
    write_text_file_atomic(primary, &normalized).map_err(|(context, err)| HostConfigError::Io {
        path: primary.display().to_string(),
        message: format!("{context}: {err}"),
    })?;
    Ok(digest)
}

/// Reads `path` (creating it if absent), appends a validated `[hosts.<id>]` entry, invokes
/// `before_write(&blake3_hex)` before atomic rename (`0o600`, `sync_all`, `rename`), and returns the digest.
pub fn add_remote_host_to_config_path_with_hook(
    path: &Path,
    host: &RemoteHostConfig,
    before_write: impl FnOnce(&str),
) -> Result<String, HostConfigError> {
    host.validate()?;
    let existing = match read_default_config_file(path) {
        Ok(Some(content)) => content,
        Ok(None) => String::new(),
        Err((err_path, err)) => {
            return Err(HostConfigError::Io {
                path: err_path.display().to_string(),
                message: err.to_string(),
            });
        }
    };
    let updated = add_remote_host_to_toml(&existing, host)?;
    write_mux_config_atomic_with_hook(path, &updated, before_write)
}

/// Reads `path` (creating it if absent), appends a validated `[hosts.<id>]` entry, writes atomically
/// (`0o600`, `sync_all`, `rename`), and returns the written file's lowercase hex BLAKE3 digest.
pub fn add_remote_host_to_config_path_with_hash(
    path: &Path,
    host: &RemoteHostConfig,
) -> Result<String, HostConfigError> {
    add_remote_host_to_config_path_with_hook(path, host, |_| {})
}

/// Reads `path` (creating it if absent), appends a validated `[hosts.<id>]` entry, and writes atomically (`0o600`, `sync_all`, `rename`).
pub fn add_remote_host_to_config_path(
    path: &Path,
    host: &RemoteHostConfig,
) -> Result<(), HostConfigError> {
    add_remote_host_to_config_path_with_hash(path, host).map(|_| ())
}

/// Forwarding shim for `add_remote_host_to_config_path`; legacy config seeding has been retired.
pub fn add_remote_host_to_config_path_with_legacy(
    primary: &Path,
    _legacy: Option<&Path>,
    host: &RemoteHostConfig,
) -> Result<(), HostConfigError> {
    add_remote_host_to_config_path(primary, host)
}

/// Reads `path`, removes the remote Host matching `host_id` while preserving all other sections,
/// invokes `before_write(&blake3_hex)` before atomic rename if changed (`PROG-074`), and returns `Some(digest)`.
pub fn remove_remote_host_from_config_path_with_hook(
    path: &Path,
    host_id: &HostId,
    before_write: impl FnOnce(&str),
) -> Result<Option<String>, HostConfigError> {
    let existing = match read_default_config_file(path) {
        Ok(Some(content)) => content,
        Ok(None) => return Ok(None),
        Err((err_path, err)) => {
            return Err(HostConfigError::Io {
                path: err_path.display().to_string(),
                message: err.to_string(),
            });
        }
    };
    let (updated, removed) = remove_remote_host_from_toml(&existing, host_id)?;
    if removed {
        let digest = write_mux_config_atomic_with_hook(path, &updated, before_write)?;
        return Ok(Some(digest));
    }
    Ok(None)
}

/// Reads `path`, removes the remote Host matching `host_id` while preserving all other sections,
/// and writes atomically if changed (`PROG-074`), returning `Some(blake3_hex)` when written.
pub fn remove_remote_host_from_config_path_with_hash(
    path: &Path,
    host_id: &HostId,
) -> Result<Option<String>, HostConfigError> {
    remove_remote_host_from_config_path_with_hook(path, host_id, |_| {})
}

/// Reads `path`, removes the remote Host matching `host_id` while preserving all other sections, and writes atomically if changed (`PROG-074`).
pub fn remove_remote_host_from_config_path(
    path: &Path,
    host_id: &HostId,
) -> Result<bool, HostConfigError> {
    remove_remote_host_from_config_path_with_hash(path, host_id).map(|digest| digest.is_some())
}

/// Forwarding shim for `remove_remote_host_from_config_path`; legacy config seeding has been retired.
pub fn remove_remote_host_from_config_path_with_legacy(
    primary: &Path,
    _legacy: Option<&Path>,
    host_id: &HostId,
) -> Result<bool, HostConfigError> {
    remove_remote_host_from_config_path(primary, host_id)
}
