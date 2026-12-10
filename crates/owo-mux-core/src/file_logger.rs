//! Canonical OwO structured JSONL logger (`~/Library/Logs/OwO/mux.jsonl`) backed by `owo_ctl::logging`.
//!
//! Enforces `policies/logging.md` and `ADR-0002`:
//! - `0700` directory + `0600` `O_NOFOLLOW` JSONL files with size-based rotation
//! - Lock-free `AtomicU8` live level reload (`OWO_LOG` > `logging.services.mux` > `logging.level` > `info`)
//! - Strict `ADR-0002` redaction at all log levels (`trace`..`error`)
//! - Bounded in-memory ring buffer (`RECENT_LOG_CAPACITY`) and error counter for `get_recent_logs` / Debug HUD

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

pub use owo_ctl::{
    DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, LogContext, LogLevel, LoggerConfig, OwoLogger,
    REDACTED, format_rfc3339_utc, parse_owo_log_env, redact_fields,
};
use serde_json::{Map, Value};

use crate::SessionId;

/// Canonical OwO service identifier for `OwO Mux` (`~/Library/Logs/OwO/mux.jsonl`).
pub const MUX_LOG_SERVICE_ID: &str = "mux";
/// Default maximum log file size in bytes (10 MiB per `policies/logging.md` §2.1).
pub const DEFAULT_LOG_MAX_BYTES: u64 = DEFAULT_MAX_FILE_MB * 1024 * 1024;
/// Environment variable overriding the default log directory/file path (used by headless/test runs).
pub const LOG_PATH_ENV_VAR: &str = "OWO_MUX_LOG_PATH";
/// Environment variable mirroring emitted JSONL lines to stderr when set to `1`, `true`, or `yes`.
pub const LOG_STDERR_ENV_VAR: &str = "OWO_MUX_LOG_STDERR";
/// Maximum number of recent JSONL lines retained in memory for fast RPC / Debug HUD inspection.
pub const RECENT_LOG_CAPACITY: usize = 200;
/// Window during which identical `(level, source, msg)` repeats are coalesced into `repeated=N`.
pub const REPEAT_SUPPRESS_WINDOW: Duration = Duration::from_secs(5);
/// Relative canonical log directory inside `$HOME` (`~/Library/Logs/OwO`).
const DEFAULT_LOG_RELATIVE_DIR: &str = "Library/Logs/OwO";
/// Canonical active JSONL filename (`mux.jsonl`).
const DEFAULT_LOG_FILE_NAME: &str = "mux.jsonl";

static GLOBAL_RING_STATE: OnceLock<Mutex<LogRingState>> = OnceLock::new();
static GLOBAL_ERROR_COUNT: AtomicU64 = AtomicU64::new(0);
static SINK_ERROR_WARNED: AtomicBool = AtomicBool::new(false);

/// Coarse classification of keyboard/IME/focus events for structural `debug` diagnostics (`ADR-0002`).
///
/// Never carries raw typed characters or clipboard contents.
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
    /// Stable lowercase wire label for structured JSONL `key_kind` fields.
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
    /// Subsystem event slug (e.g. `input.key_down`, `input.ime_commit`, `input.focus_center`).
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

/// Parses a case-insensitive canonical OwO log level (`trace`, `debug`, `info`, `warn`/`warning`, `error`/`err`, `off`).
#[must_use]
pub fn parse_log_level(raw: &str) -> Option<LogLevel> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "warning" => Some(LogLevel::Warn),
        "err" => Some(LogLevel::Error),
        other => LogLevel::from_str(other).ok(),
    }
}

/// Pure log directory resolver preferring `OWO_MUX_LOG_PATH` over `$HOME/Library/Logs/OwO`.
///
/// When `override_path` points to a file (has a `.jsonl` or `.log` extension), its parent directory is used.
#[must_use]
pub fn resolve_log_dir_from(
    override_path: Option<&OsStr>,
    home_dir: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(raw) = override_path {
        let trimmed = raw.to_string_lossy();
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            let is_file_like = path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("jsonl") || ext.eq_ignore_ascii_case("log")
            });
            if is_file_like
                && let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                return Some(parent.to_path_buf());
            }
            return Some(path);
        }
    }
    let home = home_dir?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(DEFAULT_LOG_RELATIVE_DIR))
}

/// Pure active log file resolver preferring `OWO_MUX_LOG_PATH` over `$HOME/Library/Logs/OwO/mux.jsonl`.
#[must_use]
pub fn resolve_log_path_from(
    override_path: Option<&OsStr>,
    home_dir: Option<&OsStr>,
) -> Option<PathBuf> {
    resolve_log_dir_from(override_path, home_dir).map(|dir| dir.join(DEFAULT_LOG_FILE_NAME))
}

/// Resolves the default canonical log path (`~/Library/Logs/OwO/mux.jsonl` or `OWO_MUX_LOG_PATH` override).
#[must_use]
pub fn default_log_path() -> Option<PathBuf> {
    let override_path = std::env::var_os(LOG_PATH_ENV_VAR);
    let home = std::env::var_os("HOME");
    resolve_log_path_from(override_path.as_deref(), home.as_deref())
}

/// Returns whether `OWO_MUX_LOG_STDERR` requests mirroring emitted JSONL lines to `stderr`.
#[must_use]
fn log_stderr_enabled() -> bool {
    std::env::var(LOG_STDERR_ENV_VAR)
        .map(|val| {
            matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

/// Initializes the global `owo_ctl::logging` JSONL sink at `~/Library/Logs/OwO/mux.jsonl` with optional `[logging]` overrides.
///
/// Safe to call multiple times: if already initialized, updates the live level atomically.
pub fn init_mux_logger(
    level: LogLevel,
    max_file_mb: Option<u64>,
    max_rotated_files: Option<usize>,
) -> Option<PathBuf> {
    let override_path = std::env::var_os(LOG_PATH_ENV_VAR);
    let home = std::env::var_os("HOME");
    let log_dir = resolve_log_dir_from(override_path.as_deref(), home.as_deref())?;

    let mut config = LoggerConfig::for_service(MUX_LOG_SERVICE_ID);
    config.level = level;
    config.log_dir = Some(log_dir);
    if let Some(mb) = max_file_mb {
        config = config.with_max_file_mb(mb);
    }
    if let Some(count) = max_rotated_files {
        config = config.with_max_rotated_files(count);
    }

    let _ = GLOBAL_RING_STATE.set(Mutex::new(LogRingState::new(log_stderr_enabled())));
    match OwoLogger::init_global(config) {
        Ok(logger) => {
            logger.set_level(level);
            Some(logger.log_path())
        }
        Err(err) => {
            warn_sink_failure_once(&err);
            None
        }
    }
}

/// Initializes the global `owo_ctl::logging` JSONL sink with default settings (`info`, 10 MiB, 5 rotated backups).
pub fn init_default_file_logger() -> Option<PathBuf> {
    init_mux_logger(LogLevel::Info, None, None)
}

/// Atomically updates the runtime log level on the global `OwoLogger` (`OWO_LOG` still wins if set).
pub fn set_log_level(level: LogLevel) {
    if let Some(logger) = OwoLogger::global() {
        logger.set_level(level);
    }
}

/// Returns the effective active log level (`OWO_LOG` override > configured level > `info`).
#[must_use]
pub fn current_log_level() -> LogLevel {
    if let Some(logger) = OwoLogger::global() {
        return logger.effective_level();
    }
    std::env::var("OWO_LOG")
        .ok()
        .and_then(|raw| parse_owo_log_env(&raw, MUX_LOG_SERVICE_ID))
        .unwrap_or(LogLevel::Info)
}

/// Returns `true` when `record_level` passes the live lock-free global log filter.
#[must_use]
pub fn is_log_level_enabled(record_level: LogLevel) -> bool {
    current_log_level().allows(record_level)
}

/// Returns `true` when `debug`-level input/focus/IME diagnostics are currently enabled (live, lock-free).
#[must_use]
pub fn is_input_debug_logging_enabled() -> bool {
    is_log_level_enabled(LogLevel::Debug)
}

/// Returns the active global JSONL log path if initialized, otherwise the resolved default path.
#[must_use]
pub fn current_log_path() -> Option<PathBuf> {
    if let Some(logger) = OwoLogger::global() {
        return Some(logger.log_path());
    }
    default_log_path()
}

/// Returns the total number of `LogLevel::Error` events logged in this process.
#[must_use]
pub fn error_count() -> u64 {
    GLOBAL_ERROR_COUNT.load(Ordering::Relaxed)
}

/// Returns up to `limit` most recent JSONL lines from the in-memory ring buffer, optionally filtered by `level`.
#[must_use]
pub fn recent_log_lines(limit: usize, level: Option<LogLevel>) -> Vec<String> {
    let Some(state) = GLOBAL_RING_STATE.get() else {
        return Vec::new();
    };
    let guard = match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.recent_lines(limit, level)
}

/// Emits a structured JSONL record to `mux.jsonl` and the in-memory ring buffer with `ADR-0002` redaction.
///
/// Lock-free fast-path returns immediately when `level` is filtered out. Never panics.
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
    let Some(logger) = OwoLogger::global() else {
        return;
    };
    if !logger.is_enabled(level) {
        return;
    }
    let session_str = session_id.map(|id| id.raw().to_string());
    let ctx = LogContext {
        session_id: session_str.as_deref(),
        request_id: None,
    };
    let redacted = redact_fields(fields);
    let summary_line = build_ring_jsonl_line(
        SystemTime::now(),
        level,
        target,
        event,
        session_str.as_deref(),
        &redacted,
    );
    if let Err(err) = logger.emit(level, target, event, ctx, redacted) {
        warn_sink_failure_once(&err);
    }
    if let Some(state) = GLOBAL_RING_STATE.get() {
        let mut guard = match state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.push_ring(level, summary_line);
    }
}

/// Appends a structured focus/keyboard/IME `debug` JSONL record when `debug` logging is active (`ADR-0002`).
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
    fields.insert("ime_composing".into(), Value::Bool(event.ime_active));
    fields.insert("handled".into(), Value::Bool(event.handled));
    if let Some(reason) = event
        .drop_reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        fields.insert("drop_reason".into(), Value::String(reason.to_owned()));
    }
    let target = match event.key_kind {
        InputKeyKind::ImeCommit | InputKeyKind::ImeMarked => "mux::input::ime",
        _ => "mux::input",
    };
    log_structured(LogLevel::Debug, target, event.source, None, fields);
}

/// Appends a structured log entry with `level` to `mux.jsonl` with 5-second identical-event coalescing.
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
    let Some(logger) = OwoLogger::global() else {
        return;
    };
    if !logger.is_enabled(level) {
        return;
    }
    let now = SystemTime::now();
    let sanitized = sanitize_log_message(message);
    let mut to_emit: Vec<PendingEvent> = Vec::with_capacity(2);
    if let Some(state) = GLOBAL_RING_STATE.get() {
        let mut guard = match state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(flushed) =
            guard.coalesce_or_flush(now, level, source, session_id, host_id, &sanitized)
        {
            to_emit.extend(flushed);
        } else {
            return;
        }
    } else {
        to_emit.push(PendingEvent {
            level,
            source: source.to_owned(),
            session_id,
            host_id: host_id
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned),
            message: sanitized,
        });
    }

    for item in to_emit {
        emit_event_item(logger, now, &item);
    }
}

/// Appends a structured `error` entry to `mux.jsonl` when initialized.
pub fn log_session_error(
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) {
    log_event(LogLevel::Error, source, session_id, host_id, message);
}

/// Formats `now` as a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
#[must_use]
pub fn format_utc_timestamp(now: SystemTime) -> String {
    format_rfc3339_utc(now)
}

fn warn_sink_failure_once(err: &std::io::Error) {
    if !SINK_ERROR_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("owo-mux: structured log sink warning (continuing): {err}");
    }
}

fn sanitize_log_message(message: &str) -> String {
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn target_for_source(source: &str) -> String {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        MUX_LOG_SERVICE_ID.to_owned()
    } else if trimmed.starts_with("mux::") {
        trimmed.to_owned()
    } else {
        format!("{MUX_LOG_SERVICE_ID}::{trimmed}")
    }
}

fn build_ring_jsonl_line(
    now: SystemTime,
    level: LogLevel,
    target: &str,
    event: &str,
    session_id: Option<&str>,
    redacted_fields: &Map<String, Value>,
) -> String {
    let mut obj = Map::new();
    obj.insert("ts".into(), Value::String(format_rfc3339_utc(now)));
    obj.insert("level".into(), Value::String(level.as_str().to_owned()));
    obj.insert(
        "service".into(),
        Value::String(MUX_LOG_SERVICE_ID.to_owned()),
    );
    obj.insert("target".into(), Value::String(target.to_owned()));
    obj.insert("event".into(), Value::String(event.to_owned()));
    if let Some(sid) = session_id {
        obj.insert("session_id".into(), Value::String(sid.to_owned()));
    }
    obj.insert("fields".into(), Value::Object(redacted_fields.clone()));
    serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| {
        format!(
            "{{\"ts\":\"{}\",\"level\":\"{}\",\"service\":\"mux\",\"target\":\"{target}\",\"event\":\"{event}\",\"fields\":{{}}}}",
            format_rfc3339_utc(now),
            level.as_str()
        )
    })
}

fn emit_event_item(logger: &OwoLogger, now: SystemTime, item: &PendingEvent) {
    let target = target_for_source(&item.source);
    let session_str = item.session_id.map(|id| id.raw().to_string());
    let mut fields = Map::new();
    if let Some(ref host) = item.host_id {
        fields.insert("host_id".into(), Value::String(host.clone()));
    }
    fields.insert("msg".into(), Value::String(item.message.clone()));
    let redacted = redact_fields(fields);
    let ring_line = build_ring_jsonl_line(
        now,
        item.level,
        &target,
        &item.source,
        session_str.as_deref(),
        &redacted,
    );
    let ctx = LogContext {
        session_id: session_str.as_deref(),
        request_id: None,
    };
    if let Err(err) = logger.emit(item.level, &target, &item.source, ctx, redacted) {
        warn_sink_failure_once(&err);
    }
    if let Some(state) = GLOBAL_RING_STATE.get() {
        let mut guard = match state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.push_ring(item.level, ring_line);
    }
}

#[derive(Debug, Clone)]
struct PendingEvent {
    level: LogLevel,
    source: String,
    session_id: Option<SessionId>,
    host_id: Option<String>,
    message: String,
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

#[derive(Debug)]
struct LogRingState {
    mirror_stderr: bool,
    ring: VecDeque<(LogLevel, String)>,
    last_event: Option<LastLogEvent>,
}

impl LogRingState {
    fn new(mirror_stderr: bool) -> Self {
        Self {
            mirror_stderr,
            ring: VecDeque::with_capacity(RECENT_LOG_CAPACITY),
            last_event: None,
        }
    }

    fn recent_lines(&self, limit: usize, level: Option<LogLevel>) -> Vec<String> {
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

    fn push_ring(&mut self, level: LogLevel, line: String) {
        if self.mirror_stderr {
            eprintln!("{line}");
        }
        if self.ring.len() == RECENT_LOG_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back((level, line));
    }

    fn coalesce_or_flush(
        &mut self,
        now: SystemTime,
        level: LogLevel,
        source: &str,
        session_id: Option<SessionId>,
        host_id: Option<&str>,
        sanitized: &str,
    ) -> Option<Vec<PendingEvent>> {
        if let Some(last) = self.last_event.as_mut()
            && last.level == level
            && last.source == source
            && last.sanitized_msg == sanitized
            && now
                .duration_since(last.window_start)
                .is_ok_and(|elapsed| elapsed < REPEAT_SUPPRESS_WINDOW)
        {
            last.suppressed_count = last.suppressed_count.saturating_add(1);
            return None;
        }

        let mut out = Vec::with_capacity(2);
        if let Some(prev) = self.last_event.take()
            && prev.suppressed_count > 0
        {
            out.push(PendingEvent {
                level: prev.level,
                source: prev.source,
                session_id: prev.session_id,
                host_id: prev.host_id,
                message: format!("{} repeated={}", prev.sanitized_msg, prev.suppressed_count),
            });
        }
        let clean_host = host_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        self.last_event = Some(LastLogEvent {
            level,
            source: source.to_owned(),
            session_id,
            host_id: clean_host.clone(),
            sanitized_msg: sanitized.to_owned(),
            window_start: now,
            suppressed_count: 0,
        });
        out.push(PendingEvent {
            level,
            source: source.to_owned(),
            session_id,
            host_id: clean_host,
            message: sanitized.to_owned(),
        });
        Some(out)
    }
}

/// Isolated test/instance wrapper combining `OwoLogger` with an in-memory ring buffer and repeat suppression.
pub struct MuxLogSink {
    logger: OwoLogger,
    ring: LogRingState,
    error_count: u64,
}

impl MuxLogSink {
    /// Creates an isolated `mux` JSONL sink writing to `log_dir/mux.jsonl`.
    pub fn new(config: LoggerConfig) -> std::io::Result<Self> {
        let logger = OwoLogger::new(config)?;
        Ok(Self {
            logger,
            ring: LogRingState::new(false),
            error_count: 0,
        })
    }

    /// Returns the active JSONL file path (`<log_dir>/mux.jsonl`).
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.logger.log_path()
    }

    /// Atomically updates the runtime log level on this sink.
    pub fn set_level(&self, level: LogLevel) {
        self.logger.set_level(level);
    }

    /// Returns the effective active log level (`OWO_LOG` > configured level).
    #[must_use]
    pub fn effective_level(&self) -> LogLevel {
        self.logger.effective_level()
    }

    /// Returns the total number of `LogLevel::Error` events recorded by this sink.
    #[must_use]
    pub fn recorded_error_count(&self) -> u64 {
        self.error_count
    }

    /// Returns up to `limit` most recent JSONL lines from this sink's ring buffer.
    #[must_use]
    pub fn recent_lines(&self, limit: usize, level: Option<LogLevel>) -> Vec<String> {
        self.ring.recent_lines(limit, level)
    }

    /// Emits a structured JSONL record at `now`, enforcing `ADR-0002` redaction and live level filtering.
    pub fn record_structured(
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
        if !self.logger.is_enabled(level) {
            return Ok(());
        }
        let session_str = session_id.map(|id| id.raw().to_string());
        let redacted = redact_fields(fields);
        let ring_line =
            build_ring_jsonl_line(now, level, target, event, session_str.as_deref(), &redacted);
        let ctx = LogContext {
            session_id: session_str.as_deref(),
            request_id: None,
        };
        self.logger.emit(level, target, event, ctx, redacted)?;
        self.ring.push_ring(level, ring_line);
        Ok(())
    }

    /// Records a coalesced structured event at `now` (5-second identical-event suppression).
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
        if !self.logger.is_enabled(level) {
            return Ok(());
        }
        let sanitized = sanitize_log_message(message);
        let Some(items) = self
            .ring
            .coalesce_or_flush(now, level, source, session_id, host_id, &sanitized)
        else {
            return Ok(());
        };
        for item in items {
            let target = target_for_source(&item.source);
            let session_str = item.session_id.map(|id| id.raw().to_string());
            let mut fields = Map::new();
            if let Some(ref host) = item.host_id {
                fields.insert("host_id".into(), Value::String(host.clone()));
            }
            fields.insert("msg".into(), Value::String(item.message));
            let redacted = redact_fields(fields);
            let ring_line = build_ring_jsonl_line(
                now,
                item.level,
                &target,
                &item.source,
                session_str.as_deref(),
                &redacted,
            );
            let ctx = LogContext {
                session_id: session_str.as_deref(),
                request_id: None,
            };
            self.logger
                .emit(item.level, &target, &item.source, ctx, redacted)?;
            self.ring.push_ring(item.level, ring_line);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::UNIX_EPOCH;

    fn temp_log_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "test-mux-logger-{label}-{}-{nonce}",
                std::process::id()
            ))
    }

    #[test]
    fn parse_log_level_supports_all_canonical_levels_and_aliases() {
        assert_eq!(parse_log_level("trace"), Some(LogLevel::Trace));
        assert_eq!(parse_log_level("DEBUG"), Some(LogLevel::Debug));
        assert_eq!(parse_log_level("Info"), Some(LogLevel::Info));
        assert_eq!(parse_log_level("warn"), Some(LogLevel::Warn));
        assert_eq!(parse_log_level("warning"), Some(LogLevel::Warn));
        assert_eq!(parse_log_level("error"), Some(LogLevel::Error));
        assert_eq!(parse_log_level("err"), Some(LogLevel::Error));
        assert_eq!(parse_log_level("off"), Some(LogLevel::Off));
        assert_eq!(parse_log_level("verbose"), None);
    }

    #[test]
    fn resolve_log_path_defaults_to_canonical_owo_mux_jsonl() {
        assert_eq!(
            resolve_log_path_from(None, Some(OsStr::new("/Users/tester"))),
            Some(PathBuf::from("/Users/tester/Library/Logs/OwO/mux.jsonl"))
        );
        assert_eq!(
            resolve_log_path_from(Some(OsStr::new("   ")), Some(OsStr::new("/Users/tester"))),
            Some(PathBuf::from("/Users/tester/Library/Logs/OwO/mux.jsonl"))
        );
        assert_eq!(
            resolve_log_path_from(
                Some(OsStr::new("/Volumes/Disk/.tmp/custom.jsonl")),
                Some(OsStr::new("/Users/tester"))
            ),
            Some(PathBuf::from("/Volumes/Disk/.tmp/mux.jsonl"))
        );
        assert_eq!(
            resolve_log_path_from(
                Some(OsStr::new("/Volumes/Disk/.tmp/logs")),
                Some(OsStr::new("/Users/tester"))
            ),
            Some(PathBuf::from("/Volumes/Disk/.tmp/logs/mux.jsonl"))
        );
        assert_eq!(resolve_log_path_from(None, None), None);
    }

    #[test]
    fn mux_jsonl_emission_0700_0600_perms_live_set_level_and_adr0002_redaction()
    -> std::io::Result<()> {
        let root = temp_log_dir("jsonl");
        let log_dir = root.join("OwO");
        let mut sink = MuxLogSink::new(LoggerConfig {
            service: MUX_LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir.clone()),
            max_file_bytes: 1024 * 1024,
            max_rotated_files: 3,
            env_override: None,
        })?;
        assert_eq!(sink.path(), log_dir.join("mux.jsonl"));

        let base = UNIX_EPOCH + Duration::from_secs(1_796_922_000);
        // Debug filtered out at Info level
        sink.record_structured(
            base,
            LogLevel::Debug,
            "mux::input::ime",
            "input.key_drop",
            None,
            Map::new(),
        )?;
        assert!(!sink.path().exists());

        // Hot-reload level to Debug with zero restart
        sink.set_level(LogLevel::Debug);
        assert_eq!(sink.effective_level(), LogLevel::Debug);

        let mut fields = Map::new();
        fields.insert("focused_pane".into(), Value::String("center".into()));
        fields.insert("key_kind".into(), Value::String("printable".into()));
        fields.insert("ime_composing".into(), Value::Bool(true));
        fields.insert("handled".into(), Value::Bool(false));
        fields.insert(
            "drop_reason".into(),
            Value::String("ime_preedit_active".into()),
        );
        // ADR-0002 forbidden fields must be redacted at the sink boundary
        fields.insert(
            "characters".into(),
            Value::String("secret-typed-char".into()),
        );
        fields.insert(
            "clipboard_text".into(),
            Value::String("copied-secret".into()),
        );
        fields.insert("api_key".into(), Value::String("sk-test-value".into()));

        sink.record_structured(
            base + Duration::from_secs(1),
            LogLevel::Debug,
            "mux::input::ime",
            "input.key_drop",
            Some(SessionId::new(7)),
            fields,
        )?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&log_dir)?.permissions().mode() & 0o777;
            let file_mode = fs::metadata(sink.path())?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let content = fs::read_to_string(sink.path())?;
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed: Value = serde_json::from_str(lines[0])
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        assert_eq!(parsed["service"], "mux");
        assert_eq!(parsed["level"], "debug");
        assert_eq!(parsed["target"], "mux::input::ime");
        assert_eq!(parsed["event"], "input.key_drop");
        assert_eq!(parsed["session_id"], "7");
        assert_eq!(parsed["fields"]["focused_pane"], "center");
        assert_eq!(parsed["fields"]["key_kind"], "printable");
        assert_eq!(parsed["fields"]["ime_composing"], true);
        assert_eq!(parsed["fields"]["handled"], false);
        assert_eq!(parsed["fields"]["drop_reason"], "ime_preedit_active");
        assert_eq!(parsed["fields"]["characters"], REDACTED);
        assert_eq!(parsed["fields"]["clipboard_text"], REDACTED);
        assert_eq!(parsed["fields"]["api_key"], REDACTED);
        assert!(!content.contains("secret-typed-char"));
        assert!(!content.contains("copied-secret"));

        // Ring buffer also holds redacted JSONL
        let recent = sink.recent_lines(5, Some(LogLevel::Debug));
        assert_eq!(recent.len(), 1);
        assert!(!recent[0].contains("secret-typed-char"));
        assert!(!recent[0].contains("copied-secret"));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn env_override_takes_precedence_over_live_set_level() -> std::io::Result<()> {
        let root = temp_log_dir("env-override");
        let sink = MuxLogSink::new(LoggerConfig {
            service: MUX_LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(root.join("OwO")),
            max_file_bytes: 1024 * 1024,
            max_rotated_files: 2,
            env_override: Some(LogLevel::Trace),
        })?;
        sink.set_level(LogLevel::Error);
        assert_eq!(sink.effective_level(), LogLevel::Trace);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn ring_buffer_caps_at_200_filters_by_level_and_coalesces_repeats() -> std::io::Result<()> {
        let root = temp_log_dir("ring-repeat");
        let mut sink = MuxLogSink::new(LoggerConfig {
            service: MUX_LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(root.join("OwO")),
            max_file_bytes: 10 * 1024 * 1024,
            max_rotated_files: 2,
            env_override: None,
        })?;
        let base = UNIX_EPOCH + Duration::from_secs(1_796_922_000);

        for i in 0..215u64 {
            let level = match i % 3 {
                0 => LogLevel::Error,
                1 => LogLevel::Warn,
                _ => LogLevel::Info,
            };
            sink.record_event_at(
                base + Duration::from_secs(i),
                level,
                "test.ring",
                None,
                None,
                &format!("event-{i}"),
            )?;
        }

        let all = sink.recent_lines(500, None);
        assert_eq!(all.len(), RECENT_LOG_CAPACITY);
        assert!(all.first().is_some_and(|line| line.contains("event-15")));
        assert!(all.last().is_some_and(|line| line.contains("event-214")));
        assert_eq!(sink.recorded_error_count(), 72);

        let repeat_base = base + Duration::from_secs(500);
        sink.record_event_at(
            repeat_base,
            LogLevel::Error,
            "canvas.glyph",
            None,
            None,
            "glyph fail",
        )?;
        sink.record_event_at(
            repeat_base + Duration::from_secs(1),
            LogLevel::Error,
            "canvas.glyph",
            None,
            None,
            "glyph fail",
        )?;
        sink.record_event_at(
            repeat_base + Duration::from_secs(5),
            LogLevel::Info,
            "startup",
            None,
            None,
            "next event",
        )?;
        let tail = sink.recent_lines(3, None);
        assert!(tail[0].contains("glyph fail"));
        assert!(tail[1].contains("glyph fail repeated=1"));
        assert!(tail[2].contains("next event"));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
