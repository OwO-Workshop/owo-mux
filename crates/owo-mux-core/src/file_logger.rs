//! Lightweight rolling file logger (`~/Library/Logs/owo-mux.log`, `0600`, ~5 MiB rotation with 1 backup).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::SessionId;

/// Default maximum log file size (~5 MiB) before rotating to `owo-mux.log.1`.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Relative log path inside `$HOME` for macOS GUI `.app` launches.
const DEFAULT_LOG_RELATIVE_PATH: &str = "Library/Logs/owo-mux.log";

static GLOBAL_FILE_LOGGER: OnceLock<Mutex<RollingFileLogger>> = OnceLock::new();

/// Resolves the default log path (`~/Library/Logs/owo-mux.log`), returning `None` when `HOME` is unset.
#[must_use]
pub fn default_log_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(DEFAULT_LOG_RELATIVE_PATH))
}

/// Initializes the global rolling file logger at `~/Library/Logs/owo-mux.log` (`0600`, ~5 MiB).
///
/// Safe to call multiple times; subsequent calls are no-ops once initialized.
pub fn init_default_file_logger() -> Option<PathBuf> {
    let path = default_log_path()?;
    init_file_logger(path.clone(), DEFAULT_LOG_MAX_BYTES);
    Some(path)
}

/// Initializes the global rolling file logger at `path` with rotation threshold `max_bytes`.
pub fn init_file_logger(path: PathBuf, max_bytes: u64) {
    let _ = GLOBAL_FILE_LOGGER.set(Mutex::new(RollingFileLogger::new(path, max_bytes)));
}

/// Appends a structured error entry to the global rolling file logger when initialized.
pub fn log_session_error(
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: &str,
) {
    let Some(logger) = GLOBAL_FILE_LOGGER.get() else {
        return;
    };
    let timestamp = format_utc_timestamp(SystemTime::now());
    let line = format_log_line(&timestamp, source, session_id, host_id, message);
    let mut guard = match logger.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let _ = guard.append_line(&line);
}

/// Formats one single-line structured log record with timestamp, source, `session_id`, `host_id`, and sanitized message.
#[must_use]
pub fn format_log_line(
    timestamp_utc: &str,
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
    let sanitized = message.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{timestamp_utc} ERROR source={source} session_id={session_part} host_id={host_part} msg={sanitized}"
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

/// Single-backup size-bounded rolling file logger with `0600` Unix file permissions.
#[derive(Debug, Clone)]
pub struct RollingFileLogger {
    path: PathBuf,
    max_bytes: u64,
}

impl RollingFileLogger {
    /// Creates a rolling file logger writing to `path` and rotating to `<path>.1` once size exceeds `max_bytes`.
    #[must_use]
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes: max_bytes.max(1),
        }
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
    use std::time::Duration;

    #[test]
    fn format_utc_timestamp_renders_epoch_and_known_dates() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2026-01-02T03:04:05.678Z == 1767323045s + 678ms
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
    fn rolling_file_logger_enforces_0600_permissions_and_rotates_with_one_backup()
    -> std::io::Result<()> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-file-logger-{}-{nonce}", std::process::id()));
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

        // Second write exceeds 64 bytes -> rotates first into `.1`.
        logger.append_line(second)?;
        assert_eq!(fs::read_to_string(&log_path)?, format!("{second}\n"));
        assert_eq!(
            fs::read_to_string(logger.backup_path())?,
            format!("{first}\n")
        );

        // Third write rotates second into `.1`, overwriting first (only 1 backup kept).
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
}
