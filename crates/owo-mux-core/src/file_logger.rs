//! Lightweight rolling file logger (`~/Library/Logs/owo-mux.log`, `0600`, ~5 MiB rotation with 1 backup).

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::SessionId;

/// Default maximum log file size (~5 MiB) before rotating to `owo-mux.log.1`.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Environment variable overriding the default log file path (used by headless/test runs).
pub const LOG_PATH_ENV_VAR: &str = "OWO_MUX_LOG_PATH";
/// Environment variable mirroring log lines to stderr when set to `1` or `true`.
pub const LOG_STDERR_ENV_VAR: &str = "OWO_MUX_LOG_STDERR";
/// Maximum number of recent log lines retained in memory for fast RPC / Debug HUD inspection.
pub const RECENT_LOG_CAPACITY: usize = 200;
/// Window during which identical `(level, source, msg)` repeats are coalesced into `repeated=N`.
pub const REPEAT_SUPPRESS_WINDOW: Duration = Duration::from_secs(5);
/// Relative log path inside `$HOME` for macOS GUI `.app` launches.
const DEFAULT_LOG_RELATIVE_PATH: &str = "Library/Logs/owo-mux.log";

static GLOBAL_FILE_LOGGER: OnceLock<Mutex<RollingFileLogger>> = OnceLock::new();
static GLOBAL_ERROR_COUNT: AtomicU64 = AtomicU64::new(0);
static INPUT_DEBUG_LOGGING_ENABLED: OnceLock<bool> = OnceLock::new();

/// Coarse classification of keyboard/IME/focus events for `OWO_LOG=debug` diagnostics.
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
    /// Stable lowercase wire label for structured `DEBUG` log lines.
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

/// Returns `true` when an `OWO_LOG` environment variable value enables `debug`-level input/focus logging.
#[must_use]
pub fn is_owo_log_debug_enabled_value(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    raw.split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .any(|token| {
            let lower = token.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "debug"
                    | "trace"
                    | "all"
                    | "1"
                    | "true"
                    | "input=debug"
                    | "input=trace"
                    | "focus=debug"
                    | "focus=trace"
                    | "owo_mux=debug"
                    | "owo_mux=trace"
                    | "owo-mux=debug"
                    | "owo-mux=trace"
            )
        })
}

/// Returns `true` when `OWO_LOG` enables structured `debug` input/focus logging (cached once per process).
#[must_use]
pub fn is_input_debug_logging_enabled() -> bool {
    *INPUT_DEBUG_LOGGING_ENABLED.get_or_init(|| {
        let env_val = std::env::var("OWO_LOG").ok();
        is_owo_log_debug_enabled_value(env_val.as_deref())
    })
}

/// Appends a structured `DEBUG` focus/keyboard/IME log line when `OWO_LOG` enables debug logging.
pub fn log_input_debug(event: &InputDebugEvent<'_>) {
    if !is_input_debug_logging_enabled() {
        return;
    }
    let timestamp = format_utc_timestamp(SystemTime::now());
    let line = format_input_debug_line(&timestamp, event);
    if let Some(logger) = GLOBAL_FILE_LOGGER.get() {
        let mut guard = match logger.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let _ = guard.append_line(&line);
    } else {
        eprintln!("{line}");
    }
}

/// Formats one single-line structured `DEBUG` record for focus/keyboard/IME diagnostics.
#[must_use]
pub fn format_input_debug_line(timestamp_utc: &str, event: &InputDebugEvent<'_>) -> String {
    let drop_reason = event
        .drop_reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    format!(
        "{timestamp_utc} DEBUG source={} focused_pane={} key_kind={} ime_active={} handled={} drop_reason={drop_reason}",
        event.source,
        event.focused_pane,
        event.key_kind.as_str(),
        event.ime_active,
        event.handled,
    )
}

/// Severity level for structured entries written to `owo-mux.log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// Actionable runtime error, panic, or user-visible failure.
    Error,
    /// Recoverable anomaly or degraded fallback.
    Warn,
    /// Lifecycle marker such as process startup.
    Info,
}

impl LogLevel {
    /// Returns the uppercase wire/log token (`"ERROR"`, `"WARN"`, or `"INFO"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
        }
    }

    /// Parses a case-insensitive log level name (`error`, `warn`, `warning`, `info`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            _ => None,
        }
    }
}

/// Pure path resolver preferring `OWO_MUX_LOG_PATH` over `$HOME/Library/Logs/owo-mux.log`.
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

/// Resolves the default log path (`OWO_MUX_LOG_PATH` or `~/Library/Logs/owo-mux.log`), returning `None` when unset.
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

/// Initializes the global rolling file logger at `OWO_MUX_LOG_PATH` or `~/Library/Logs/owo-mux.log` (`0600`, ~5 MiB).
///
/// Safe to call multiple times; subsequent calls are no-ops once initialized.
pub fn init_default_file_logger() -> Option<PathBuf> {
    let path = default_log_path()?;
    init_file_logger(path.clone(), DEFAULT_LOG_MAX_BYTES);
    Some(path)
}

/// Initializes the global rolling file logger at `path` with rotation threshold `max_bytes`.
pub fn init_file_logger(path: PathBuf, max_bytes: u64) {
    let mut logger = RollingFileLogger::new(path, max_bytes);
    logger.set_mirror_stderr(log_stderr_enabled());
    let _ = GLOBAL_FILE_LOGGER.set(Mutex::new(logger));
}

/// Returns the active global log file path if initialized, otherwise the resolved default log path.
#[must_use]
pub fn current_log_path() -> Option<PathBuf> {
    if let Some(logger) = GLOBAL_FILE_LOGGER.get() {
        let guard = match logger.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        return Some(guard.path().to_path_buf());
    }
    default_log_path()
}

/// Returns the total number of `LogLevel::Error` events logged in this process.
#[must_use]
pub fn error_count() -> u64 {
    GLOBAL_ERROR_COUNT.load(Ordering::Relaxed)
}

/// Returns up to `limit` most recent formatted log lines from the in-memory ring buffer, optionally filtered by `level`.
#[must_use]
pub fn recent_log_lines(limit: usize, level: Option<LogLevel>) -> Vec<String> {
    let Some(logger) = GLOBAL_FILE_LOGGER.get() else {
        return Vec::new();
    };
    let guard = match logger.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.recent_lines(limit, level)
}

/// Appends a structured log entry with `level` to the global rolling file logger when initialized.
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
    let Some(logger) = GLOBAL_FILE_LOGGER.get() else {
        return;
    };
    let mut guard = match logger.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let _ = guard.record_event_at(SystemTime::now(), level, source, session_id, host_id, message);
}

/// Appends a structured error entry to the global rolling file logger when initialized.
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

/// Formats one single-line structured log record with timestamp, `level`, `source`, `session_id`, `host_id`, and sanitized message.
#[must_use]
pub fn format_log_line_with_level(
    timestamp_utc: &str,
    level: LogLevel,
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) -> String {
    let session_part = session_id
        .map(|id| id.raw().to_string())
        .unwrap_or_else(|| "-".to_string());
    let host_part = host_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    let sanitized = sanitize_log_message(message);
    format!(
        "{timestamp_utc} {} source={source} session_id={session_part} host_id={host_part} msg={sanitized}",
        level.as_str()
    )
}

/// Formats one single-line structured `ERROR` log record with timestamp, source, `session_id`, `host_id`, and sanitized message.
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

/// Single-backup size-bounded rolling file logger with `0600` Unix file permissions,
/// bounded in-memory ring buffer, and 5-second identical-event repeat suppression.
#[derive(Debug, Clone)]
pub struct RollingFileLogger {
    path: PathBuf,
    max_bytes: u64,
    mirror_stderr: bool,
    ring: VecDeque<(LogLevel, String)>,
    error_count: u64,
    last_event: Option<LastLogEvent>,
}

impl RollingFileLogger {
    /// Creates a rolling file logger writing to `path` and rotating to `<path>.1` once size exceeds `max_bytes`.
    #[must_use]
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes: max_bytes.max(1),
            mirror_stderr: false,
            ring: VecDeque::with_capacity(RECENT_LOG_CAPACITY),
            error_count: 0,
            last_event: None,
        }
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

    /// Returns the single rotated backup path (`<path>.1`).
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
            self.append_line(&summary_line)?;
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
            sanitized_msg: sanitized,
            window_start: now,
            suppressed_count: 0,
        });
        self.append_line(&line)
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

    /// Appends `line` (followed by `\n`) to `self.path`, rotating to `<path>.1` if the file would exceed `max_bytes`.
    pub fn append_line(&mut self, line: &str) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let incoming_bytes = (line.len() as u64).saturating_add(1);
        if let Ok(meta) = fs::metadata(&self.path)
            && meta.len() > 0
            && meta.len().saturating_add(incoming_bytes) > self.max_bytes
        {
            let backup = self.backup_path();
            if backup.exists() {
                let _ = fs::remove_file(&backup);
            }
            fs::rename(&self.path, &backup)?;
            enforce_owner_only_permissions(&backup)?;
        }

        let mut file = open_append_owner_only(&self.path)?;
        enforce_owner_only_permissions(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(())
    }
}

fn open_append_owner_only(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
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
    fn format_log_line_includes_fields_and_flattens_multiline_messages() {
        let line = format_log_line(
            "2026-01-02T03:04:05.000Z",
            "SessionOutputEvent::Error",
            Some(SessionId::new(7)),
            Some("mini"),
            "ssh failed:\n  connection refused\t",
        );
        assert_eq!(
            line,
            "2026-01-02T03:04:05.000Z ERROR source=SessionOutputEvent::Error session_id=7 host_id=mini msg=ssh failed: connection refused"
        );

        let anonymous = format_log_line(
            "2026-01-02T03:04:05.000Z",
            "mark_disconnected",
            None,
            None,
            "eof",
        );
        assert_eq!(
            anonymous,
            "2026-01-02T03:04:05.000Z ERROR source=mark_disconnected session_id=- host_id=- msg=eof"
        );
    }

    #[test]
    fn log_level_parse_and_format_with_level() {
        assert_eq!(LogLevel::parse("error"), Some(LogLevel::Error));
        assert_eq!(LogLevel::parse("WARN"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("warning"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("Info"), Some(LogLevel::Info));
        assert_eq!(LogLevel::parse("debug"), None);

        let warn_line = format_log_line_with_level(
            "2026-01-02T03:04:05.000Z",
            LogLevel::Warn,
            "focus.recover",
            Some(SessionId::new(2)),
            None,
            "restored firstResponder",
        );
        assert_eq!(
            warn_line,
            "2026-01-02T03:04:05.000Z WARN source=focus.recover session_id=2 host_id=- msg=restored firstResponder"
        );
    }

    #[test]
    fn resolve_log_path_prefers_env_override_over_home() {
        assert_eq!(
            resolve_log_path_from(
                Some(OsStr::new("/Volumes/Disk/.tmp/custom.log")),
                Some(OsStr::new("/Users/tester"))
            ),
            Some(PathBuf::from("/Volumes/Disk/.tmp/custom.log"))
        );
        assert_eq!(
            resolve_log_path_from(Some(OsStr::new("   ")), Some(OsStr::new("/Users/tester"))),
            Some(PathBuf::from("/Users/tester/Library/Logs/owo-mux.log"))
        );
        assert_eq!(resolve_log_path_from(None, None), None);
    }

    #[test]
    fn ring_buffer_caps_at_200_filters_by_level_and_counts_only_errors() -> std::io::Result<()> {
        let dir = temp_log_dir("ring");
        let log_path = dir.join("owo-mux.log");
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
        assert!(all.first().is_some_and(|line| line.contains("msg=event-15")));
        assert!(all.last().is_some_and(|line| line.contains("msg=event-214")));

        let last_three_errors = logger.recent_lines(3, Some(LogLevel::Error));
        assert_eq!(last_three_errors.len(), 3);
        assert!(last_three_errors.iter().all(|line| line.contains(" ERROR ")));
        assert_eq!(logger.recorded_error_count(), 72);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn repeat_suppression_coalesces_identical_events_within_five_seconds() -> std::io::Result<()> {
        let dir = temp_log_dir("repeat");
        let log_path = dir.join("owo-mux.log");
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
        assert!(lines[0].contains("msg=glyph fail"));
        assert!(lines[1].contains("msg=glyph fail repeated=2"));
        assert!(lines[2].contains("INFO source=startup"));

        let disk_lines: Vec<String> = fs::read_to_string(&log_path)?
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(disk_lines, lines);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rolling_file_logger_enforces_0600_permissions_and_rotates_with_one_backup()
    -> std::io::Result<()> {
        let dir = temp_log_dir("rotate");
        let log_path = dir.join("owo-mux.log");
        let mut logger = RollingFileLogger::new(log_path.clone(), 64);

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
    fn owo_log_debug_gate_and_input_debug_line_format() {
        assert!(!is_owo_log_debug_enabled_value(None));
        assert!(!is_owo_log_debug_enabled_value(Some("")));
        assert!(!is_owo_log_debug_enabled_value(Some("info")));
        assert!(!is_owo_log_debug_enabled_value(Some("warn,error")));
        assert!(is_owo_log_debug_enabled_value(Some("debug")));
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
        assert_eq!(
            line,
            "2026-01-02T03:04:05.000Z DEBUG source=input.key_down focused_pane=center key_kind=printable ime_active=true handled=false drop_reason=delegated_to_ime"
        );
    }
}
