//! Standardized structured JSONL logger backed by `owo_ctl::logging`
//! (`~/Library/Logs/OwO/mux.jsonl`, `0700` dir, `0600` `O_NOFOLLOW` files,
//! size-based rotation, live `[logging]` level reload, and `ADR-0002` redaction).

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use owo_ctl::logging::{
    self as ctl_logging, DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, LogContext,
    LogLevel as CtlLogLevel, LoggerConfig, OwoLogger,
};
use serde_json::{Map, Value};

use crate::SessionId;

/// Canonical OwO service identifier for OwO Mux (`policies/logging.md`).
pub const MUX_SERVICE_ID: &str = "mux";
/// Default maximum active JSONL log file size (10 MiB, matching `policies/logging.md` §2.1).
pub const DEFAULT_LOG_MAX_BYTES: u64 = DEFAULT_MAX_FILE_MB * 1024 * 1024;
/// Environment variable overriding the default log file path (used by headless/test runs).
pub const LOG_PATH_ENV_VAR: &str = "OWO_MUX_LOG_PATH";
/// Environment variable mirroring log lines to stderr when set to `1` or `true`.
pub const LOG_STDERR_ENV_VAR: &str = "OWO_MUX_LOG_STDERR";
/// Maximum number of recent log lines retained in memory for fast RPC / Debug HUD inspection.
pub const RECENT_LOG_CAPACITY: usize = 200;
/// Window during which identical `(level, source, msg)` repeats are coalesced into `repeated=N`.
pub const REPEAT_SUPPRESS_WINDOW: Duration = Duration::from_secs(5);
/// Relative canonical JSONL log path inside `$HOME` (`~/Library/Logs/OwO/mux.jsonl`).
const DEFAULT_LOG_RELATIVE_PATH: &str = "Library/Logs/OwO/mux.jsonl";

static GLOBAL_FILE_LOGGER: OnceLock<Mutex<RollingFileLogger>> = OnceLock::new();
static GLOBAL_ERROR_COUNT: AtomicU64 = AtomicU64::new(0);
static GLOBAL_CONFIGURED_LEVEL: AtomicU8 = AtomicU8::new(LogLevel::Info as u8);
static GLOBAL_ENV_LEVEL_OVERRIDE: OnceLock<Option<LogLevel>> = OnceLock::new();

/// Coarse classification of keyboard/IME/focus events for structural `debug` diagnostics.
///
/// Never carries raw typed characters or clipboard contents (`ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKeyKind {
    /// Printable text keystroke (letters, digits, punctuation, space).
    Printable,
    /// Non-printable control key (Enter, Tab, Backspace, Delete, Escape, Ctrl+key).
    Control,
    /// Cursor or viewport navigation key (arrows, Home, End, PageUp, PageDown, Insert).
    Navigation,
    /// Function key (`F1`..`F25`).
    Function,
    /// Command (`Cmd+...`) shortcut keystroke.
    Shortcut,
    /// Committed text delivered by GPUI `EntityInputHandler::replace_text_in_range`.
    ImeCommit,
    /// Marked composition update delivered by `EntityInputHandler::replace_and_mark_text_in_range`.
    ImeMarked,
    /// Focus transition between terminal panes or shell root.
    FocusChange,
    /// Clipboard paste dispatch.
    Paste,
}

impl InputKeyKind {
    /// Stable lowercase wire label for structured `debug` JSONL records.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Printable => "printable",
            Self::Control => "control",
            Self::Navigation => "navigation",
            Self::Function => "function",
            Self::Shortcut => "shortcut",
            Self::ImeCommit => "ime_commit",
            Self::ImeMarked => "ime_marked",
            Self::FocusChange => "focus_change",
            Self::Paste => "paste",
        }
    }
}

/// Structured focus/keyboard/IME debug record (zero raw keystroke payloads per `ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputDebugEvent<'a> {
    /// Subsystem source label (e.g. `input.key_down`, `input.ime_commit`, `input.focus`).
    pub source: &'a str,
    /// Active focused pane (`center`, `helper`, `shell_root`, `none`).
    pub focused_pane: &'a str,
    /// Coarse key/event kind without raw typed characters.
    pub key_kind: InputKeyKind,
    /// Whether the target pane's `EntityInputHandler` / IME path is active.
    pub ime_active: bool,
    /// Whether the event was handled and dispatched.
    pub handled: bool,
    /// Optional reason why the event was dropped, delegated, or healed.
    pub drop_reason: Option<&'a str>,
}

/// Canonical six-level OwO severity filter matching `owo_ctl::logging::LogLevel`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LogLevel {
    /// High-frequency internal state transitions and fine-grained structural diagnostics.
    Trace = 0,
    /// Subsystem decisions, focus/IME/DnD structural transitions, and IPC routing.
    Debug = 1,
    /// Lifecycle milestones (default).
    #[default]
    Info = 2,
    /// Recoverable anomalies and degraded fallbacks.
    Warn = 3,
    /// Actionable runtime errors, panics, or user-visible failures.
    Error = 4,
    /// Disables log emission.
    Off = 5,
}

impl LogLevel {
    /// Returns the canonical lowercase level token (`"trace"` .. `"off"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.to_ctl().as_str()
    }

    /// Converts to the canonical `owo_ctl::logging::LogLevel`.
    #[must_use]
    pub const fn to_ctl(self) -> CtlLogLevel {
        match self {
            Self::Trace => CtlLogLevel::Trace,
            Self::Debug => CtlLogLevel::Debug,
            Self::Info => CtlLogLevel::Info,
            Self::Warn => CtlLogLevel::Warn,
            Self::Error => CtlLogLevel::Error,
            Self::Off => CtlLogLevel::Off,
        }
    }

    /// Converts from `owo_ctl::logging::LogLevel`.
    #[must_use]
    pub const fn from_ctl(level: CtlLogLevel) -> Self {
        match level {
            CtlLogLevel::Trace => Self::Trace,
            CtlLogLevel::Debug => Self::Debug,
            CtlLogLevel::Info => Self::Info,
            CtlLogLevel::Warn => Self::Warn,
            CtlLogLevel::Error => Self::Error,
            CtlLogLevel::Off => Self::Off,
        }
    }

    /// Converts a raw `u8` (from `AtomicU8`) back to [`LogLevel`], defaulting to `Info`.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Self {
        Self::from_ctl(CtlLogLevel::from_u8(raw))
    }

    /// Returns `true` when a logger configured at `self` should emit a record at `record_level`.
    #[must_use]
    pub const fn allows(self, record_level: Self) -> bool {
        self.to_ctl().allows(record_level.to_ctl())
    }

    /// Parses a case-insensitive log level name (`trace`, `debug`, `info`, `warn`, `warning`, `error`, `err`, `off`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trace" => Some(Self::Trace),
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" | "warning" => Some(Self::Warn),
            "error" | "err" => Some(Self::Error),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Parses an `OWO_LOG` environment value for OwO Mux (`mux=<lvl>`, bare `<lvl>`, or legacy `input=debug` aliases).
#[must_use]
pub fn parse_owo_log_env_for_mux(raw: &str) -> Option<LogLevel> {
    let mut specific: Option<LogLevel> = None;
    for token in raw.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let lower = token.to_ascii_lowercase();
        if let Some((svc, lvl)) = lower.split_once('=') {
            let svc = svc.trim();
            if matches!(svc, "mux" | "owo_mux" | "owo-mux" | "input" | "focus")
                && let Some(parsed) = LogLevel::parse(lvl)
            {
                specific = Some(parsed);
            }
        } else if matches!(lower.as_str(), "all" | "1" | "true") {
            specific = Some(LogLevel::Debug);
        }
    }
    specific.or_else(|| {
        ctl_logging::parse_owo_log_env(raw, MUX_SERVICE_ID).map(LogLevel::from_ctl)
    })
}

/// Returns `true` when an `OWO_LOG` environment variable value enables `debug`-level input/focus logging.
#[must_use]
pub fn is_owo_log_debug_enabled_value(value: Option<&str>) -> bool {
    value
        .and_then(parse_owo_log_env_for_mux)
        .is_some_and(|level| level.allows(LogLevel::Debug))
}

fn global_env_level_override() -> Option<LogLevel> {
    *GLOBAL_ENV_LEVEL_OVERRIDE.get_or_init(|| {
        std::env::var("OWO_LOG")
            .ok()
            .and_then(|raw| parse_owo_log_env_for_mux(&raw))
    })
}

/// Returns the active configured (hot-reloadable) log level before `OWO_LOG` override.
#[must_use]
pub fn configured_log_level() -> LogLevel {
    LogLevel::from_u8(GLOBAL_CONFIGURED_LEVEL.load(Ordering::Relaxed))
}

/// Returns the effective log level (`OWO_LOG` > live `[logging]` level > `info`).
#[must_use]
pub fn effective_log_level() -> LogLevel {
    global_env_level_override().unwrap_or_else(configured_log_level)
}

/// Atomically updates the process-wide runtime log level (called on `owod` `StateTable` /
/// `logging.changed` updates and standalone `kqueue` `owo.toml` reloads) with zero restart.
pub fn set_log_level(level: LogLevel) {
    GLOBAL_CONFIGURED_LEVEL.store(level as u8, Ordering::Relaxed);
    if let Some(ctl) = OwoLogger::global() {
        ctl.set_level(level.to_ctl());
    }
    if let Some(logger) = GLOBAL_FILE_LOGGER.get() {
        let mut guard = logger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.set_level(level);
    }
}

/// Returns `true` when the live effective log level allows `debug` structural input/focus logging.
#[must_use]
pub fn is_input_debug_logging_enabled() -> bool {
    effective_log_level().allows(LogLevel::Debug)
}

/// Pure parser extracting the effective `[logging]` level for `service` from `owo.toml` text.
///
/// Precedence: `[logging.services].<service>` > `[logging].level`.
#[must_use]
pub fn parse_owo_toml_logging_level(raw: &str, service: &str) -> Option<LogLevel> {
    let mut section = String::new();
    let mut global_level: Option<LogLevel> = None;
    let mut service_level: Option<LogLevel> = None;

    for raw_line in raw.lines() {
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') {
            section = stripped[1..stripped.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((key_raw, val_raw)) = stripped.split_once('=') else {
            continue;
        };
        let key = key_raw.trim().trim_matches('"').trim_matches('\'');
        let value = val_raw.trim().trim_matches('"').trim_matches('\'');
        let Some(parsed) = LogLevel::parse(value) else {
            continue;
        };
        match section.as_str() {
            "logging" => {
                if key.eq_ignore_ascii_case("level") {
                    global_level = Some(parsed);
                } else if let Some(svc) = key.strip_prefix("services.")
                    && svc.eq_ignore_ascii_case(service)
                {
                    service_level = Some(parsed);
                }
            }
            "logging.services" => {
                if key.eq_ignore_ascii_case(service) {
                    service_level = Some(parsed);
                }
            }
            "" => {
                if key.eq_ignore_ascii_case("logging.level") {
                    global_level = Some(parsed);
                } else if let Some(svc) = key.strip_prefix("logging.services.")
                    && svc.eq_ignore_ascii_case(service)
                {
                    service_level = Some(parsed);
                }
            }
            _ => {}
        }
    }

    service_level.or(global_level)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Reads `<config_dir>/owo.toml` and applies `[logging]` to the global logger (standalone `kqueue` fallback).
///
/// Falls back to `LogLevel::Info` when `[logging]` is removed or `owo.toml` is absent.
pub fn reload_log_level_from_owo_toml(config_dir: &Path) -> LogLevel {
    let owo_path = config_dir.join(crate::OWO_SHARED_CONFIG_FILE_NAME);
    let resolved = fs::read_to_string(&owo_path)
        .ok()
        .and_then(|raw| parse_owo_toml_logging_level(&raw, MUX_SERVICE_ID))
        .unwrap_or(LogLevel::Info);
    set_log_level(resolved);
    resolved
}

/// Reloads `[logging]` from the default OwO config directory (`~/.config/owo/owo.toml`).
pub fn reload_log_level_from_default_owo_toml() -> Option<LogLevel> {
    let dir = crate::default_owo_config_dir()?;
    Some(reload_log_level_from_owo_toml(&dir))
}

/// Appends a structured `debug` focus/keyboard/IME JSONL record when live debug logging is enabled.
pub fn log_input_debug(event: &InputDebugEvent<'_>) {
    if !is_input_debug_logging_enabled() {
        return;
    }
    let mut fields = Map::new();
    fields.insert(
        "focused_pane".into(),
        Value::String(event.focused_pane.to_owned()),
    );
    fields.insert(
        "key_kind".into(),
        Value::String(event.key_kind.as_str().to_owned()),
    );
    fields.insert("ime_active".into(), Value::Bool(event.ime_active));
    fields.insert("handled".into(), Value::Bool(event.handled));
    if let Some(reason) = event
        .drop_reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        fields.insert("drop_reason".into(), Value::String(reason.to_owned()));
    }
    log_structured(LogLevel::Debug, "mux::input", event.source, None, fields);
}

/// Formats one single-line structured `debug` JSONL record for focus/keyboard/IME diagnostics.
#[must_use]
pub fn format_input_debug_line(timestamp_utc: &str, event: &InputDebugEvent<'_>) -> String {
    let mut fields = Map::new();
    fields.insert(
        "focused_pane".into(),
        Value::String(event.focused_pane.to_owned()),
    );
    fields.insert(
        "key_kind".into(),
        Value::String(event.key_kind.as_str().to_owned()),
    );
    fields.insert("ime_active".into(), Value::Bool(event.ime_active));
    fields.insert("handled".into(), Value::Bool(event.handled));
    if let Some(reason) = event
        .drop_reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        fields.insert("drop_reason".into(), Value::String(reason.to_owned()));
    }
    format_jsonl_record(
        timestamp_utc,
        LogLevel::Debug,
        "mux::input",
        event.source,
        None,
        fields,
    )
}

/// Pure path resolver preferring `OWO_MUX_LOG_PATH` over `$HOME/Library/Logs/OwO/mux.jsonl`.
#[must_use]
pub fn resolve_log_path_from(
    override_path: Option<&OsStr>,
    home_dir: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(raw) = override_path {
        let trimmed = raw.to_string_lossy();
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let home = home_dir?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(DEFAULT_LOG_RELATIVE_PATH))
}

/// Resolves the default log path (`OWO_MUX_LOG_PATH` or `~/Library/Logs/OwO/mux.jsonl`), returning `None` when unset.
#[must_use]
pub fn default_log_path() -> Option<PathBuf> {
    let override_path = std::env::var_os(LOG_PATH_ENV_VAR);
    let home = std::env::var_os("HOME");
    resolve_log_path_from(override_path.as_deref(), home.as_deref())
}

/// Returns whether `OWO_MUX_LOG_STDERR` requests mirroring log lines to `stderr`.
#[must_use]
fn log_stderr_enabled() -> bool {
    std::env::var(LOG_STDERR_ENV_VAR)
        .map(|val| matches!(val.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Initializes the global standardized JSONL logger at `OWO_MUX_LOG_PATH` or `~/Library/Logs/OwO/mux.jsonl`.
///
/// Safe to call multiple times; subsequent calls are no-ops once initialized.
pub fn init_default_file_logger() -> Option<PathBuf> {
    let path = default_log_path()?;
    init_file_logger(path.clone(), DEFAULT_LOG_MAX_BYTES);
    Some(path)
}

/// Initializes the global JSONL logger at `path` with rotation threshold `max_bytes`.
pub fn init_file_logger(path: PathBuf, max_bytes: u64) {
    let mut logger = RollingFileLogger::new(path.clone(), max_bytes);
    logger.set_level(configured_log_level());
    logger.set_mirror_stderr(log_stderr_enabled());
    if let Some(parent) = path.parent()
        && path.file_name().and_then(OsStr::to_str) == Some("mux.jsonl")
    {
        let mut cfg = LoggerConfig::for_service(MUX_SERVICE_ID);
        cfg.level = configured_log_level().to_ctl();
        cfg.log_dir = Some(parent.to_path_buf());
        cfg.max_file_bytes = max_bytes.max(1);
        cfg.max_rotated_files = DEFAULT_MAX_ROTATED_FILES;
        cfg.env_override = global_env_level_override().map(LogLevel::to_ctl);
        let _ = OwoLogger::init_global(cfg);
    }
    let _ = GLOBAL_FILE_LOGGER.set(Mutex::new(logger));
}

/// Returns the active global log file path if initialized, otherwise the resolved default log path.
#[must_use]
pub fn current_log_path() -> Option<PathBuf> {
    if let Some(logger) = GLOBAL_FILE_LOGGER.get() {
        let guard = logger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        return Some(guard.path().to_path_buf());
    }
    default_log_path()
}

/// Returns the total number of `LogLevel::Error` events logged in this process.
#[must_use]
pub fn error_count() -> u64 {
    GLOBAL_ERROR_COUNT.load(Ordering::Relaxed)
}

/// Returns up to `limit` most recent formatted JSONL log lines from the in-memory ring buffer, optionally filtered by `level`.
#[must_use]
pub fn recent_log_lines(limit: usize, level: Option<LogLevel>) -> Vec<String> {
    let Some(logger) = GLOBAL_FILE_LOGGER.get() else {
        return Vec::new();
    };
    let guard = logger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.recent_lines(limit, level)
}

/// Emits a structured JSONL event with explicit redacted `fields` to the global logger.
pub fn log_structured(
    level: LogLevel,
    target: &str,
    event: &str,
    session_id: Option<SessionId>,
    fields: Map<String, Value>,
) {
    if level == LogLevel::Error {
        GLOBAL_ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    if !effective_log_level().allows(level) {
        return;
    }
    if let Some(logger) = GLOBAL_FILE_LOGGER.get() {
        let mut guard = logger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = guard.record_structured_at(
            SystemTime::now(),
            level,
            target,
            event,
            session_id,
            fields,
        );
    }
}

/// Appends a structured JSONL log entry with `level` to the global logger when initialized and enabled.
pub fn log_event(
    level: LogLevel,
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) {
    if level == LogLevel::Error {
        GLOBAL_ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    if !effective_log_level().allows(level) {
        return;
    }
    let Some(logger) = GLOBAL_FILE_LOGGER.get() else {
        return;
    };
    let mut guard = logger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = guard.record_event_at(SystemTime::now(), level, source, session_id, host_id, message);
}

/// Appends a structured `error` entry to the global logger when initialized.
pub fn log_session_error(
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) {
    log_event(LogLevel::Error, source, session_id, host_id, message);
}

/// Flattens whitespace in `message` so each log entry occupies exactly one line.
#[must_use]
fn sanitize_log_message(message: &str) -> String {
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Maps a dotted or `::`-separated source slug to a canonical `(target, event)` pair.
#[must_use]
fn split_source_target_event(source: &str) -> (String, String) {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return ("mux".into(), "log".into());
    }
    let subsystem = trimmed
        .split(['.', ':'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or("general");
    (format!("mux::{subsystem}"), trimmed.to_owned())
}

/// Formats one canonical JSONL record (`policies/logging.md` §3.2) with `ADR-0002` redaction.
#[must_use]
pub fn format_jsonl_record(
    timestamp_utc: &str,
    level: LogLevel,
    target: &str,
    event: &str,
    session_id: Option<SessionId>,
    fields: Map<String, Value>,
) -> String {
    let redacted = ctl_logging::redact_fields(fields);
    let mut obj = Map::new();
    obj.insert("ts".into(), Value::String(timestamp_utc.to_owned()));
    obj.insert("level".into(), Value::String(level.as_str().to_owned()));
    obj.insert("service".into(), Value::String(MUX_SERVICE_ID.to_owned()));
    obj.insert("target".into(), Value::String(target.to_owned()));
    obj.insert("event".into(), Value::String(event.to_owned()));
    if let Some(id) = session_id {
        obj.insert("session_id".into(), Value::String(id.raw().to_string()));
    }
    obj.insert("fields".into(), Value::Object(redacted));
    serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| {
        format!(
            "{{\"ts\":\"{timestamp_utc}\",\"level\":\"{}\",\"service\":\"{MUX_SERVICE_ID}\",\"target\":\"mux::logger\",\"event\":\"logger.serialize_error\",\"fields\":{{}}}}",
            level.as_str()
        )
    })
}

/// Formats one single-line structured JSONL log record with timestamp, `level`, `source`, `session_id`, `host_id`, and `ADR-0002`-redacted message.
#[must_use]
pub fn format_log_line_with_level(
    timestamp_utc: &str,
    level: LogLevel,
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) -> String {
    let (target, event) = split_source_target_event(source);
    let mut fields = Map::new();
    if let Some(host) = host_id.map(str::trim).filter(|value| !value.is_empty()) {
        fields.insert("host_id".into(), Value::String(host.to_owned()));
    }
    fields.insert("msg".into(), Value::String(sanitize_log_message(message)));
    format_jsonl_record(timestamp_utc, level, &target, &event, session_id, fields)
}

/// Formats one single-line structured `error` JSONL log record.
#[must_use]
pub fn format_log_line(
    timestamp_utc: &str,
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) -> String {
    format_log_line_with_level(
        timestamp_utc,
        LogLevel::Error,
        source,
        session_id,
        host_id,
        message,
    )
}

/// Formats `now` as a UTC ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`) using only `std`.
#[must_use]
pub fn format_utc_timestamp(now: SystemTime) -> String {
    let duration = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = duration.as_secs();
    let millis = duration.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Converts days since `1970-01-01` into proleptic Gregorian `(year, month, day)`.
const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[derive(Debug, Clone)]
struct LastLogEvent {
    level: LogLevel,
    source: String,
    session_id: Option<SessionId>,
    host_id: Option<String>,
    sanitized_msg: String,
    window_start: SystemTime,
    suppressed_count: u64,
}

/// Standardized JSONL rolling file logger backed by `owo_ctl::logging::OwoLogger`
/// (when targeting `<dir>/mux.jsonl`) or hardened `0700`/`0600` `O_NOFOLLOW` JSONL files
/// (for custom `OWO_MUX_LOG_PATH` overrides), plus bounded in-memory ring buffer and
/// 5-second identical-event repeat suppression.
pub struct RollingFileLogger {
    path: PathBuf,
    max_bytes: u64,
    max_rotated_files: usize,
    level: LogLevel,
    env_override: Option<LogLevel>,
    mirror_stderr: bool,
    ring: VecDeque<(LogLevel, String)>,
    error_count: u64,
    last_event: Option<LastLogEvent>,
    ctl_logger: Option<OwoLogger>,
}

impl std::fmt::Debug for RollingFileLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RollingFileLogger")
            .field("path", &self.path)
            .field("max_bytes", &self.max_bytes)
            .field("max_rotated_files", &self.max_rotated_files)
            .field("level", &self.level)
            .field("env_override", &self.env_override)
            .field("error_count", &self.error_count)
            .finish()
    }
}

impl RollingFileLogger {
    /// Creates a standardized JSONL logger writing to `path` and rotating once size exceeds `max_bytes`.
    #[must_use]
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self::with_options(path, max_bytes, DEFAULT_MAX_ROTATED_FILES, LogLevel::Info, None)
    }

    /// Creates a standardized JSONL logger with explicit rotation count, level, and `OWO_LOG` override.
    #[must_use]
    pub fn with_options(
        path: PathBuf,
        max_bytes: u64,
        max_rotated_files: usize,
        level: LogLevel,
        env_override: Option<LogLevel>,
    ) -> Self {
        let clamped_bytes = max_bytes.max(1);
        let clamped_rot = max_rotated_files.clamp(
            ctl_logging::MIN_MAX_ROTATED_FILES,
            ctl_logging::MAX_MAX_ROTATED_FILES,
        );
        let ctl_logger = if path.file_name().and_then(OsStr::to_str) == Some("mux.jsonl") {
            path.parent().and_then(|parent| {
                if parent.as_os_str().is_empty() {
                    return None;
                }
                let mut cfg = LoggerConfig::for_service(MUX_SERVICE_ID);
                cfg.level = level.to_ctl();
                cfg.log_dir = Some(parent.to_path_buf());
                cfg.max_file_bytes = clamped_bytes;
                cfg.max_rotated_files = clamped_rot;
                cfg.env_override = env_override.map(LogLevel::to_ctl);
                OwoLogger::new(cfg).ok()
            })
        } else {
            None
        };
        Self {
            path,
            max_bytes: clamped_bytes,
            max_rotated_files: clamped_rot,
            level,
            env_override,
            mirror_stderr: false,
            ring: VecDeque::with_capacity(RECENT_LOG_CAPACITY),
            error_count: 0,
            last_event: None,
            ctl_logger,
        }
    }

    /// Updates the configured hot-reloadable log level on this logger instance.
    pub fn set_level(&mut self, level: LogLevel) {
        self.level = level;
        if let Some(ref ctl) = self.ctl_logger {
            ctl.set_level(level.to_ctl());
        }
    }

    /// Returns the effective log level (`env_override` > configured `level`).
    #[must_use]
    pub fn effective_level(&self) -> LogLevel {
        self.env_override.unwrap_or(self.level)
    }

    /// Enables or disables mirroring written log lines to `stderr`.
    pub fn set_mirror_stderr(&mut self, mirror: bool) {
        self.mirror_stderr = mirror;
    }

    /// Returns the active log file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the first rotated backup path (`<path>.1`).
    #[must_use]
    pub fn backup_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    /// Returns the number of `LogLevel::Error` events recorded by this logger instance.
    #[must_use]
    pub fn recorded_error_count(&self) -> u64 {
        self.error_count
    }

    /// Returns up to `limit` most recent formatted log lines from this logger's ring buffer, optionally filtered by `level`.
    #[must_use]
    pub fn recent_lines(&self, limit: usize, level: Option<LogLevel>) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }
        let mut selected: Vec<String> = self
            .ring
            .iter()
            .rev()
            .filter(|(entry_level, _)| level.is_none_or(|wanted| *entry_level == wanted))
            .take(limit)
            .map(|(_, line)| line.clone())
            .collect();
        selected.reverse();
        selected
    }

    /// Records a structured JSONL event with explicit `fields`, honoring the active level filter and `ADR-0002` redaction.
    pub fn record_structured_at(
        &mut self,
        now: SystemTime,
        level: LogLevel,
        target: &str,
        event: &str,
        session_id: Option<SessionId>,
        fields: Map<String, Value>,
    ) -> std::io::Result<()> {
        if level == LogLevel::Error {
            self.error_count = self.error_count.saturating_add(1);
        }
        if !self.effective_level().allows(level) {
            return Ok(());
        }
        let timestamp = format_utc_timestamp(now);
        let line = format_jsonl_record(&timestamp, level, target, event, session_id, fields.clone());
        self.push_ring(level, &line);
        if let Some(ref ctl) = self.ctl_logger {
            let sid = session_id.map(|id| id.raw().to_string());
            return ctl.emit(
                level.to_ctl(),
                target,
                event,
                LogContext {
                    session_id: sid.as_deref(),
                    request_id: None,
                },
                fields,
            );
        }
        self.append_line(&line)
    }

    /// Records a structured event at `now`, coalescing identical `(level, source, msg)` repeats within `REPEAT_SUPPRESS_WINDOW`.
    pub fn record_event_at(
        &mut self,
        now: SystemTime,
        level: LogLevel,
        source: &str,
        session_id: Option<SessionId>,
        host_id: Option<&str>,
        message: &str,
    ) -> std::io::Result<()> {
        if level == LogLevel::Error {
            self.error_count = self.error_count.saturating_add(1);
        }
        if !self.effective_level().allows(level) {
            return Ok(());
        }
        let sanitized = sanitize_log_message(message);
        if let Some(last) = self.last_event.as_mut()
            && last.level == level
            && last.source == source
            && last.sanitized_msg == sanitized
            && now
                .duration_since(last.window_start)
                .is_ok_and(|elapsed| elapsed < REPEAT_SUPPRESS_WINDOW)
        {
            last.suppressed_count = last.suppressed_count.saturating_add(1);
            return Ok(());
        }

        let timestamp = format_utc_timestamp(now);
        if let Some(prev) = self.last_event.take()
            && prev.suppressed_count > 0
        {
            let summary_msg = format!("{} repeated={}", prev.sanitized_msg, prev.suppressed_count);
            let summary_line = format_log_line_with_level(
                &timestamp,
                prev.level,
                &prev.source,
                prev.session_id,
                prev.host_id.as_deref(),
                &summary_msg,
            );
            self.push_ring(prev.level, &summary_line);
            self.write_event_sink(
                &summary_line,
                prev.level,
                &prev.source,
                prev.session_id,
                prev.host_id.as_deref(),
                &summary_msg,
            )?;
        }

        let line =
            format_log_line_with_level(&timestamp, level, source, session_id, host_id, &sanitized);
        self.push_ring(level, &line);
        self.last_event = Some(LastLogEvent {
            level,
            source: source.to_string(),
            session_id,
            host_id: host_id
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned),
            sanitized_msg: sanitized.clone(),
            window_start: now,
            suppressed_count: 0,
        });
        self.write_event_sink(&line, level, source, session_id, host_id, &sanitized)
    }

    fn write_event_sink(
        &mut self,
        formatted_line: &str,
        level: LogLevel,
        source: &str,
        session_id: Option<SessionId>,
        host_id: Option<&str>,
        sanitized_msg: &str,
    ) -> std::io::Result<()> {
        if let Some(ref ctl) = self.ctl_logger {
            let (target, event) = split_source_target_event(source);
            let mut fields = Map::new();
            if let Some(host) = host_id.map(str::trim).filter(|value| !value.is_empty()) {
                fields.insert("host_id".into(), Value::String(host.to_owned()));
            }
            fields.insert("msg".into(), Value::String(sanitized_msg.to_owned()));
            let sid = session_id.map(|id| id.raw().to_string());
            return ctl.emit(
                level.to_ctl(),
                &target,
                &event,
                LogContext {
                    session_id: sid.as_deref(),
                    request_id: None,
                },
                fields,
            );
        }
        self.append_line(formatted_line)
    }

    fn push_ring(&mut self, level: LogLevel, line: &str) {
        if self.ring.len() == RECENT_LOG_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back((level, line.to_string()));
        if self.mirror_stderr {
            eprintln!("{line}");
        }
    }

    /// Appends `line` (followed by `\n`) to `self.path` with `0700` dir, `0600` `O_NOFOLLOW` file,
    /// and multi-file size-based rotation.
    pub fn append_line(&mut self, line: &str) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_hardened_dir(parent)?;
        }

        let incoming_bytes = (line.len() as u64).saturating_add(1);
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.len() > 0
            && meta.len().saturating_add(incoming_bytes) > self.max_bytes
        {
            rotate_custom_files(&self.path, self.max_rotated_files)?;
        }

        let mut file = open_append_owner_only_nofollow(&self.path)?;
        enforce_owner_only_permissions(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(())
    }
}

fn ensure_hardened_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !dir.exists() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let meta = fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to write logs into symlink directory: {}", dir.display()),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn rotate_custom_files(base: &Path, max_rotated_files: usize) -> std::io::Result<()> {
    for idx in (1..=max_rotated_files).rev() {
        let src = if idx == 1 {
            base.to_path_buf()
        } else {
            let mut os = base.as_os_str().to_os_string();
            os.push(format!(".{}", idx - 1));
            PathBuf::from(os)
        };
        let mut dst_os = base.as_os_str().to_os_string();
        dst_os.push(format!(".{idx}"));
        let dst = PathBuf::from(dst_os);
        if src.exists() {
            if idx == max_rotated_files && dst.exists() {
                let _ = fs::remove_file(&dst);
            }
            fs::rename(&src, &dst)?;
            enforce_owner_only_permissions(&dst)?;
        }
    }
    Ok(())
}

fn open_append_owner_only_nofollow(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(target_os = "macos")]
        {
            options.custom_flags(0x0000_0100);
        }
    }
    options.open(path)
}

fn enforce_owner_only_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("invalid OwO log level: {s:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-file-logger-{label}-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn format_utc_timestamp_renders_epoch_and_known_dates() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let sample = UNIX_EPOCH + Duration::from_secs(1_767_323_045) + Duration::from_millis(678);
        assert_eq!(format_utc_timestamp(sample), "2026-01-02T03:04:05.678Z");
    }

    #[test]
    fn format_log_line_emits_canonical_jsonl_and_flattens_multiline_messages() {
        let line = format_log_line(
            "2026-01-02T03:04:05.000Z",
            "SessionOutputEvent::Error",
            Some(SessionId::new(7)),
            Some("mini"),
            "ssh failed:\n  connection refused\t",
        );
        let parsed: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        assert_eq!(parsed["ts"], "2026-01-02T03:04:05.000Z");
        assert_eq!(parsed["level"], "error");
        assert_eq!(parsed["service"], "mux");
        assert_eq!(parsed["event"], "SessionOutputEvent::Error");
        assert_eq!(parsed["session_id"], "7");
        assert_eq!(parsed["fields"]["host_id"], "mini");
        assert_eq!(parsed["fields"]["msg"], "ssh failed: connection refused");

        let anonymous = format_log_line(
            "2026-01-02T03:04:05.000Z",
            "mark_disconnected",
            None,
            None,
            "eof",
        );
        let parsed_anon: Value = serde_json::from_str(&anonymous).unwrap_or(Value::Null);
        assert!(parsed_anon.get("session_id").is_none());
        assert!(parsed_anon["fields"].get("host_id").is_none());
        assert_eq!(parsed_anon["fields"]["msg"], "eof");
    }

    #[test]
    fn log_level_parse_and_ordering_matches_canonical_six_levels() {
        assert_eq!(LogLevel::parse("trace"), Some(LogLevel::Trace));
        assert_eq!(LogLevel::parse("debug"), Some(LogLevel::Debug));
        assert_eq!(LogLevel::parse("Info"), Some(LogLevel::Info));
        assert_eq!(LogLevel::parse("WARN"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("warning"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("error"), Some(LogLevel::Error));
        assert_eq!(LogLevel::parse("off"), Some(LogLevel::Off));
        assert_eq!(LogLevel::parse("verbose"), None);

        assert!(LogLevel::Info.allows(LogLevel::Info));
        assert!(LogLevel::Info.allows(LogLevel::Error));
        assert!(!LogLevel::Info.allows(LogLevel::Debug));
        assert!(LogLevel::Debug.allows(LogLevel::Debug));
        assert!(!LogLevel::Off.allows(LogLevel::Error));
    }

    #[test]
    fn resolve_log_path_defaults_to_owo_mux_jsonl_and_prefers_env_override() {
        assert_eq!(
            resolve_log_path_from(
                Some(OsStr::new("/Volumes/Disk/.tmp/custom.jsonl")),
                Some(OsStr::new("/Users/tester"))
            ),
            Some(PathBuf::from("/Volumes/Disk/.tmp/custom.jsonl"))
        );
        assert_eq!(
            resolve_log_path_from(Some(OsStr::new("   ")), Some(OsStr::new("/Users/tester"))),
            Some(PathBuf::from("/Users/tester/Library/Logs/OwO/mux.jsonl"))
        );
        assert_eq!(resolve_log_path_from(None, None), None);
    }

    #[test]
    fn mux_jsonl_sink_enforces_0700_dir_0600_file_live_set_level_and_adr0002_redaction()
    -> std::io::Result<()> {
        let dir = temp_log_dir("mux-jsonl");
        let log_path = dir.join("mux.jsonl");
        let mut logger = RollingFileLogger::new(log_path.clone(), DEFAULT_LOG_MAX_BYTES);
        let base = UNIX_EPOCH + Duration::from_secs(1_767_323_000);

        logger.record_event_at(base, LogLevel::Debug, "dnd.hover", None, None, "suppressed")?;
        assert!(
            !log_path.exists(),
            "debug record must be suppressed while configured at info"
        );

        logger.set_level(LogLevel::Debug);
        let mut fields = Map::new();
        fields.insert("focused_pane".into(), Value::String("center".into()));
        fields.insert("key_kind".into(), Value::String("printable".into()));
        fields.insert("clipboard".into(), Value::String("secret clipboard text".into()));
        fields.insert("characters".into(), Value::String("hunter2".into()));
        fields.insert("token".into(), Value::String("ghp_1234567890abcdef".into()));
        fields.insert("note".into(), Value::String("Bearer eyJhbGciOiJIUzI1NiJ9".into()));
        logger.record_structured_at(
            base + Duration::from_secs(1),
            LogLevel::Debug,
            "mux::input",
            "input.key_down",
            Some(SessionId::new(42)),
            fields,
        )?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&dir)?.permissions().mode() & 0o777;
            let file_mode = fs::metadata(&log_path)?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let raw = fs::read_to_string(&log_path)?;
        assert!(!raw.contains("secret clipboard text"));
        assert!(!raw.contains("hunter2"));
        assert!(!raw.contains("ghp_1234567890abcdef"));
        assert!(!raw.contains("eyJhbGciOiJIUzI1NiJ9"));

        let line = raw.lines().next().unwrap_or("");
        let parsed: Value = serde_json::from_str(line).unwrap_or(Value::Null);
        assert_eq!(parsed["service"], "mux");
        assert_eq!(parsed["level"], "debug");
        assert_eq!(parsed["target"], "mux::input");
        assert_eq!(parsed["event"], "input.key_down");
        assert_eq!(parsed["session_id"], "42");
        assert_eq!(parsed["fields"]["focused_pane"], "center");
        assert_eq!(parsed["fields"]["clipboard"], ctl_logging::REDACTED);
        assert_eq!(parsed["fields"]["characters"], ctl_logging::REDACTED);
        assert_eq!(parsed["fields"]["token"], ctl_logging::REDACTED);
        assert_eq!(parsed["fields"]["note"], ctl_logging::REDACTED);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn env_override_takes_precedence_over_live_set_level() -> std::io::Result<()> {
        let dir = temp_log_dir("env-override");
        let log_path = dir.join("mux.jsonl");
        let mut logger = RollingFileLogger::with_options(
            log_path.clone(),
            DEFAULT_LOG_MAX_BYTES,
            DEFAULT_MAX_ROTATED_FILES,
            LogLevel::Info,
            Some(LogLevel::Trace),
        );
        logger.set_level(LogLevel::Error);
        assert_eq!(logger.effective_level(), LogLevel::Trace);

        logger.record_event_at(
            UNIX_EPOCH + Duration::from_secs(1_767_323_000),
            LogLevel::Trace,
            "tmux.ipc",
            None,
            None,
            "frame dispatched",
        )?;
        let raw = fs::read_to_string(&log_path)?;
        assert!(raw.contains("\"level\":\"trace\""));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn parse_owo_toml_logging_level_respects_service_over_global() {
        let toml = r#"
schema_version = 1

[logging]
level = "warn" # global fallback
max_file_mb = 10

[logging.services]
owod = "info"
mux = "trace"
"#;
        assert_eq!(
            parse_owo_toml_logging_level(toml, "mux"),
            Some(LogLevel::Trace)
        );
        assert_eq!(
            parse_owo_toml_logging_level(toml, "owod"),
            Some(LogLevel::Info)
        );
        assert_eq!(
            parse_owo_toml_logging_level(toml, "speak"),
            Some(LogLevel::Warn)
        );
    }

    #[test]
    fn ring_buffer_caps_at_200_filters_by_level_and_counts_only_errors() -> std::io::Result<()> {
        let dir = temp_log_dir("ring");
        let log_path = dir.join("custom.jsonl");
        let mut logger = RollingFileLogger::new(log_path, DEFAULT_LOG_MAX_BYTES);
        let base = UNIX_EPOCH + Duration::from_secs(1_767_323_000);

        for i in 0..215u64 {
            let level = match i % 3 {
                0 => LogLevel::Error,
                1 => LogLevel::Warn,
                _ => LogLevel::Info,
            };
            logger.record_event_at(
                base + Duration::from_secs(i),
                level,
                "test.ring",
                None,
                None,
                &format!("event-{i}"),
            )?;
        }

        let all = logger.recent_lines(500, None);
        assert_eq!(all.len(), RECENT_LOG_CAPACITY);
        assert!(all.first().is_some_and(|line| line.contains("event-15")));
        assert!(all.last().is_some_and(|line| line.contains("event-214")));

        let last_three_errors = logger.recent_lines(3, Some(LogLevel::Error));
        assert_eq!(last_three_errors.len(), 3);
        assert!(
            last_three_errors
                .iter()
                .all(|line| line.contains("\"level\":\"error\""))
        );
        assert_eq!(logger.recorded_error_count(), 72);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn repeat_suppression_coalesces_identical_events_within_five_seconds() -> std::io::Result<()> {
        let dir = temp_log_dir("repeat");
        let log_path = dir.join("custom.jsonl");
        let mut logger = RollingFileLogger::new(log_path.clone(), DEFAULT_LOG_MAX_BYTES);
        let base = UNIX_EPOCH + Duration::from_secs(1_767_323_000);

        logger.record_event_at(base, LogLevel::Error, "canvas.glyph", None, None, "glyph fail")?;
        logger.record_event_at(
            base + Duration::from_secs(1),
            LogLevel::Error,
            "canvas.glyph",
            None,
            None,
            "glyph fail",
        )?;
        logger.record_event_at(
            base + Duration::from_secs(4),
            LogLevel::Error,
            "canvas.glyph",
            None,
            None,
            "glyph fail",
        )?;

        assert_eq!(logger.recent_lines(10, None).len(), 1);
        assert_eq!(logger.recorded_error_count(), 3);

        logger.record_event_at(
            base + Duration::from_secs(5),
            LogLevel::Info,
            "startup",
            None,
            None,
            "next event",
        )?;

        let lines = logger.recent_lines(10, None);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("glyph fail"));
        assert!(lines[1].contains("glyph fail repeated=2"));
        assert!(lines[2].contains("\"level\":\"info\""));

        let disk_lines: Vec<String> = fs::read_to_string(&log_path)?
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(disk_lines, lines);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rolling_file_logger_enforces_0600_permissions_and_rotates_with_backup()
    -> std::io::Result<()> {
        let dir = temp_log_dir("rotate");
        let log_path = dir.join("custom.jsonl");
        let mut logger = RollingFileLogger::with_options(
            log_path.clone(),
            64,
            1,
            LogLevel::Info,
            None,
        );

        let first = "line-1-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let second = "line-2-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let third = "line-3-cccccccccccccccccccccccccccccccccccccccc";
        logger.append_line(first)?;
        assert_eq!(fs::read_to_string(&log_path)?, format!("{first}\n"));
        assert!(!logger.backup_path().exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&log_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        logger.append_line(second)?;
        assert_eq!(fs::read_to_string(&log_path)?, format!("{second}\n"));
        assert_eq!(
            fs::read_to_string(logger.backup_path())?,
            format!("{first}\n")
        );

        logger.append_line(third)?;
        assert_eq!(fs::read_to_string(&log_path)?, format!("{third}\n"));
        assert_eq!(
            fs::read_to_string(logger.backup_path())?,
            format!("{second}\n")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let active_mode = fs::metadata(&log_path)?.permissions().mode() & 0o777;
            let backup_mode = fs::metadata(logger.backup_path())?.permissions().mode() & 0o777;
            assert_eq!(active_mode, 0o600);
            assert_eq!(backup_mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn owo_log_debug_gate_and_input_debug_jsonl_format() {
        assert!(!is_owo_log_debug_enabled_value(None));
        assert!(!is_owo_log_debug_enabled_value(Some("")));
        assert!(!is_owo_log_debug_enabled_value(Some("info")));
        assert!(!is_owo_log_debug_enabled_value(Some("warn,error")));
        assert!(is_owo_log_debug_enabled_value(Some("debug")));
        assert!(is_owo_log_debug_enabled_value(Some("info,mux=trace")));
        assert!(is_owo_log_debug_enabled_value(Some("INFO, input=debug")));
        assert!(is_owo_log_debug_enabled_value(Some("owo_mux=trace")));

        let line = format_input_debug_line(
            "2026-01-02T03:04:05.000Z",
            &InputDebugEvent {
                source: "input.key_down",
                focused_pane: "center",
                key_kind: InputKeyKind::Printable,
                ime_active: true,
                handled: false,
                drop_reason: Some("delegated_to_ime"),
            },
        );
        let parsed: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        assert_eq!(parsed["ts"], "2026-01-02T03:04:05.000Z");
        assert_eq!(parsed["level"], "debug");
        assert_eq!(parsed["service"], "mux");
        assert_eq!(parsed["target"], "mux::input");
        assert_eq!(parsed["event"], "input.key_down");
        assert_eq!(parsed["fields"]["focused_pane"], "center");
        assert_eq!(parsed["fields"]["key_kind"], "printable");
        assert_eq!(parsed["fields"]["ime_active"], true);
        assert_eq!(parsed["fields"]["handled"], false);
        assert_eq!(parsed["fields"]["drop_reason"], "delegated_to_ime");
    }
}
