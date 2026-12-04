use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::input::shell_single_quote;
use crate::system_metrics::resolve_owo_home_from_env;
use crate::tickets::RepoSlug;

/// Canonical daily audit strategies rotated oldest / never-run first (`RULE-021`, `guides/audits.md`).
pub const DAILY_AUDIT_STRATEGIES: [&str; 4] = [
    "clean-slate-audit",
    "improve-codebase-architecture",
    "ponytail-audit",
    "agent-fuzzing",
];

/// Upper bound in bytes accepted when reading a project audit log under `$OWO_HOME/audits/` (`256 KiB`).
pub const MAX_AUDIT_LOG_FILE_BYTES: usize = 256 * 1024;

/// Gentle background refresh cadence in milliseconds while the Bottom Status Bar is visible and window-active (`10 minutes`).
pub const DAILY_AUDIT_REFRESH_INTERVAL_MS: u64 = 10 * 60 * 1_000;

/// Minimum whole days since the last audit entry classified as `AuditUrgency::Overdue` (red).
pub const DAILY_AUDIT_OVERDUE_THRESHOLD_DAYS: u32 = 3;

/// Maximum byte length accepted for an audit log filename slug (`[A-Za-z0-9._-]`).
const MAX_AUDIT_SLUG_LEN: usize = 80;

/// Maximum Unicode character length retained for sanitized prompt labels.
const MAX_PROMPT_LABEL_CHARS: usize = 128;

/// Subdirectory under `$OWO_HOME` storing per-project markdown audit logs (`RULE-020`).
const AUDITS_DIR_NAME: &str = "audits";

/// Canonical relative directory name for `$OWO_HOME` under `$HOME` (`~/.owo`).
const CANONICAL_OWO_HOME_DIR_NAME: &str = ".owo";

/// Legacy relative directory name for `$OWO_HOME` fallback under `$HOME` (`~/context`).
const LEGACY_OWO_HOME_DIR_NAME: &str = "context";

/// Delimiter marking the remote Host's local calendar date (`YYYY-MM-DD`).
const REMOTE_AUDIT_SECTION_TODAY: &str = "===AUDIT_TODAY===";

/// Delimiter marking the remote Host's discovered git repo folder label (non-GitHub fallback).
const REMOTE_AUDIT_SECTION_REPO_LABEL: &str = "===AUDIT_REPO_LABEL===";

/// Delimiter marking the remote Host's audit log body or status sentinel.
const REMOTE_AUDIT_SECTION_LOG: &str = "===AUDIT_LOG===";

/// Sentinel emitted when `$OWO_HOME/audits` exists on the remote Host but the project's log file does not yet exist.
const REMOTE_AUDIT_MISSING_SENTINEL: &str = "__OWO_MUX_AUDIT_MISSING__";

/// Sentinel emitted when no `$OWO_HOME/audits` directory exists on the remote Host.
const REMOTE_AUDIT_NO_AUDITS_DIR_SENTINEL: &str = "__OWO_MUX_AUDIT_NO_DIR__";

/// Sentinel emitted when the remote project audit log exceeds `MAX_AUDIT_LOG_FILE_BYTES` or is a symlink.
const REMOTE_AUDIT_OVERSIZED_SENTINEL: &str = "__OWO_MUX_AUDIT_OVERSIZED__";

/// Sentinel emitted when a non-GitHub CWD probe finds no enclosing git repository.
const REMOTE_AUDIT_NO_REPO_SENTINEL: &str = "__OWO_MUX_AUDIT_NO_REPO__";

/// macOS `<sys/fcntl.h>` `O_NOFOLLOW` refusing to follow symlinks atomically on `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;

/// macOS `<sys/fcntl.h>` `O_NONBLOCK` preventing blocking on unexpected FIFOs during `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;

/// Visual urgency level for the Bottom Status Bar Daily Audit indicator (`RULE-021`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditUrgency {
    /// Repository has an audit entry dated today (`0` days overdue); button stays hidden.
    UpToDate,
    /// Repository has never been audited or was last audited `1..=2` days ago; breathes yellow.
    DueSoon,
    /// Repository was last audited `3+` days ago; breathes red.
    Overdue,
}

/// Result of reading a local or remote `$OWO_HOME/audits/<slug>.md` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditLogReadOutcome {
    /// Regular UTF-8 audit log contents within `MAX_AUDIT_LOG_FILE_BYTES`.
    Present(String),
    /// `$OWO_HOME/audits/` exists, but no candidate log file exists yet for this repo.
    Missing,
    /// No `$OWO_HOME/audits/` directory exists on the target Host (daily audits not configured).
    NoAuditsDir,
    /// Candidate log file exists but was rejected (symlink, oversized, non-UTF-8, or I/O error).
    Unreadable,
}

/// Pure evaluated Daily Audit state for a repository on a given calendar day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyAuditStatus {
    /// Visual urgency driving visibility and breathing color.
    pub urgency: AuditUrgency,
    /// Whole calendar days since the latest valid audit entry, or `None` when never audited.
    pub days_since_last_audit: Option<u32>,
    /// Most recent valid `YYYY-MM-DD` date found in the log, if any.
    pub last_audit_date: Option<String>,
    /// Canonical next strategy to run (never-run first in `DAILY_AUDIT_STRATEGIES` order, else oldest).
    pub recommended_audit: &'static str,
}

/// View model for the clickable breathing Daily Audit button rendered in the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarAuditPill {
    /// Urgency tier driving breathing color (`DueSoon` yellow, `Overdue` red).
    pub urgency: AuditUrgency,
    /// Whole days since the last recorded audit entry, or `None` when never audited.
    pub days_overdue: Option<u32>,
    /// Recommended next audit strategy (`clean-slate-audit`, etc.).
    pub recommended_audit: String,
    /// Display label for the linked repository (`owner/repo` or folder slug).
    pub repo_label: String,
    /// Most recent `YYYY-MM-DD` audit date found in the log, if any.
    pub last_audit_date: Option<String>,
    /// Compact crisp status-bar button label (`"Audit"`, `"Audit 1d"`, `"Audit 4d"`).
    pub label: String,
    /// Hover tooltip describing repo, age, recommended next strategy, and click action.
    pub tooltip: String,
}

/// Parsed result of a remote SSH daily audit probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDailyAuditProbe {
    /// Calendar date reported by the remote Host (falling back to caller's date if missing/invalid).
    pub today_ymd: (i32, u32, u32),
    /// Optional git root folder label discovered by a non-GitHub CWD probe.
    pub repo_label: Option<String>,
    /// Audit log read outcome from the remote `$OWO_HOME/audits/` directory.
    pub outcome: AuditLogReadOutcome,
}

/// Returns `true` when `year` is a proleptic Gregorian leap year.
const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Returns the number of calendar days in `(year, month)`, or `0` when `month` is outside `1..=12`.
const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Returns `true` when `(year, month, day)` is a valid Gregorian calendar date in `1..=9999`.
pub const fn is_valid_civil_date(year: i32, month: u32, day: u32) -> bool {
    if year < 1 || year > 9_999 || month < 1 || month > 12 || day < 1 {
        return false;
    }
    day <= days_in_month(year, month)
}

/// Converts a valid Gregorian `(year, month, day)` date to signed days since `1970-01-01`.
pub fn civil_date_to_days_since_epoch(year: i32, month: u32, day: u32) -> Option<i64> {
    if !is_valid_civil_date(year, month, day) {
        return None;
    }
    let adjusted_year = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// Converts signed days since `1970-01-01` back into a Gregorian `(year, month, day)` tuple.
pub fn days_since_epoch_to_civil_date(days_since_epoch: i64) -> (i32, u32, u32) {
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year as i32, month as u32, day as u32)
}

/// Parses an exact 10-byte `YYYY-MM-DD` ASCII calendar date and validates leap-year / month bounds.
pub fn parse_iso_ymd(raw: &str) -> Option<(i32, u32, u32)> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year = raw.get(0..4)?.parse::<i32>().ok()?;
    let month = raw.get(5..7)?.parse::<u32>().ok()?;
    let day = raw.get(8..10)?.parse::<u32>().ok()?;
    is_valid_civil_date(year, month, day).then_some((year, month, day))
}

/// Formats `(year, month, day)` as canonical zero-padded `YYYY-MM-DD`.
pub fn format_iso_ymd(ymd: (i32, u32, u32)) -> String {
    format!("{:04}-{:02}-{:02}", ymd.0, ymd.1, ymd.2)
}

/// Returns `true` when `byte` belongs to the strict audit slug allowlist `[A-Za-z0-9._-]`.
const fn is_allowed_slug_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

/// Returns `true` when `slug` is a safe, non-empty, shell-safe audit filename stem (`[A-Za-z0-9._-]`, `<= 80` bytes, no `..`, no leading/trailing `.`).
pub fn is_valid_audit_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= MAX_AUDIT_SLUG_LEN
        && !slug.starts_with('.')
        && !slug.ends_with('.')
        && !slug.contains("..")
        && slug.bytes().all(is_allowed_slug_byte)
}

/// Sanitizes an untrusted repository or folder name into a safe audit log slug, failing closed on traversal (`..`), path separators, or control characters.
pub fn sanitize_audit_slug(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.contains("..")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    let filtered: String = raw
        .bytes()
        .filter(|b| is_allowed_slug_byte(*b))
        .take(MAX_AUDIT_SLUG_LEN)
        .map(char::from)
        .collect();
    let trimmed = filtered.trim_matches('.');
    is_valid_audit_slug(trimmed).then(|| trimmed.to_string())
}

/// Returns ordered unique audit log filename stems (`<owner>-<repo>` preferred, then `<folder>`).
pub fn audit_log_candidate_slugs(
    repo: Option<&RepoSlug>,
    folder_name: Option<&str>,
) -> Vec<String> {
    let mut slugs = Vec::with_capacity(2);
    if let Some(repo_slug) = repo
        && let Some(gh_slug) =
            sanitize_audit_slug(&format!("{}-{}", repo_slug.owner(), repo_slug.name()))
    {
        slugs.push(gh_slug);
    }
    if let Some(folder) = folder_name
        && let Some(folder_slug) = sanitize_audit_slug(folder)
        && !slugs.contains(&folder_slug)
    {
        slugs.push(folder_slug);
    }
    slugs
}

/// Returns ordered candidate audit log file paths under `owo_home/audits/`.
pub fn audit_log_candidate_paths(
    owo_home: &Path,
    repo: Option<&RepoSlug>,
    folder_name: Option<&str>,
) -> Vec<PathBuf> {
    let audits_dir = owo_home.join(AUDITS_DIR_NAME);
    audit_log_candidate_slugs(repo, folder_name)
        .into_iter()
        .map(|slug| audits_dir.join(format!("{slug}.md")))
        .collect()
}

/// Resolves the canonical audit log path under `owo_home/audits/`: prefers existing `<owner>-<repo>.md`,
/// else existing `<folder>.md`, else `<owner>-<repo>.md` (or `<folder>.md` when `repo` is `None`).
pub fn resolve_audit_log_path(
    owo_home: &Path,
    repo: Option<&RepoSlug>,
    folder_name: Option<&str>,
) -> Option<PathBuf> {
    let candidates = audit_log_candidate_paths(owo_home, repo, folder_name);
    for path in &candidates {
        if path.is_file() {
            return Some(path.clone());
        }
    }
    candidates.into_iter().next()
}

/// Resolves ordered candidate `$OWO_HOME/audits` directories honoring `$OWO_HOME`, `~/.owo`, and legacy `~/context`.
fn candidate_audits_dirs(owo_home_env: Option<&str>, home_dir: &Path) -> Vec<PathBuf> {
    let primary = resolve_owo_home_from_env(owo_home_env, home_dir).join(AUDITS_DIR_NAME);
    let mut dirs = vec![primary];
    if owo_home_env.is_none() {
        for rel in [CANONICAL_OWO_HOME_DIR_NAME, LEGACY_OWO_HOME_DIR_NAME] {
            let candidate = home_dir.join(rel).join(AUDITS_DIR_NAME);
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

/// Opens `path` without following symlinks, checks regular-file metadata, and reads at most `MAX_AUDIT_LOG_FILE_BYTES`.
fn read_audit_log_file_hardened(path: &Path) -> Result<Option<String>, ()> {
    if path
        .to_str()
        .is_some_and(|raw| raw.bytes().any(|b| b.is_ascii_control()))
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(());
            }
            if meta.len() > MAX_AUDIT_LOG_FILE_BYTES as u64 {
                return Err(());
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let metadata = file.metadata().map_err(|_| ())?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_AUDIT_LOG_FILE_BYTES as u64 {
        return Err(());
    }
    let capacity = usize::try_from(metadata.len())
        .unwrap_or(MAX_AUDIT_LOG_FILE_BYTES)
        .min(MAX_AUDIT_LOG_FILE_BYTES);
    let mut bytes = Vec::with_capacity(capacity);
    let mut limited = file.take((MAX_AUDIT_LOG_FILE_BYTES as u64).saturating_add(1));
    limited.read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() > MAX_AUDIT_LOG_FILE_BYTES {
        return Err(());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}

/// Finds `slug.md` inside `dir`, trying an exact O(1) lookup first and falling back to an ASCII case-insensitive directory scan for case-sensitive filesystems.
fn find_audit_log_path_in_dir(dir: &Path, slug: &str) -> Option<PathBuf> {
    let target_filename = format!("{slug}.md");
    let exact = dir.join(&target_filename);
    if fs::symlink_metadata(&exact).is_ok() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && name.eq_ignore_ascii_case(&target_filename)
        {
            return Some(entry.path());
        }
    }
    None
}

/// Reads the local project audit log from `$OWO_HOME/audits/` (with `~/.owo` and `~/context` fallbacks),
/// rejecting symlinks and oversized files fail-closed.
pub fn read_local_audit_log_from_env(
    owo_home_env: Option<&str>,
    home_dir: &Path,
    repo: Option<&RepoSlug>,
    folder_name: Option<&str>,
) -> AuditLogReadOutcome {
    let slugs = audit_log_candidate_slugs(repo, folder_name);
    if slugs.is_empty() {
        return AuditLogReadOutcome::Missing;
    }
    let existing_dirs: Vec<PathBuf> = candidate_audits_dirs(owo_home_env, home_dir)
        .into_iter()
        .filter(|dir| dir.is_dir())
        .collect();
    if existing_dirs.is_empty() {
        return AuditLogReadOutcome::NoAuditsDir;
    }
    let mut saw_unreadable = false;
    for dir in existing_dirs {
        for slug in &slugs {
            let Some(path) = find_audit_log_path_in_dir(&dir, slug) else {
                continue;
            };
            match read_audit_log_file_hardened(&path) {
                Ok(Some(contents)) => return AuditLogReadOutcome::Present(contents),
                Ok(None) => {}
                Err(()) => saw_unreadable = true,
            }
        }
    }
    if saw_unreadable {
        AuditLogReadOutcome::Unreadable
    } else {
        AuditLogReadOutcome::Missing
    }
}

/// Maps whole calendar days since the last audit entry (`None` when never audited) to `AuditUrgency`.
pub const fn classify_audit_urgency(days_since_last_audit: Option<u32>) -> AuditUrgency {
    match days_since_last_audit {
        Some(0) => AuditUrgency::UpToDate,
        None | Some(1..=2) => AuditUrgency::DueSoon,
        Some(DAILY_AUDIT_OVERDUE_THRESHOLD_DAYS..) => AuditUrgency::Overdue,
    }
}

/// Extracts all valid `YYYY-MM-DD` calendar dates delimited by non-digit boundaries on a single line.
fn extract_valid_dates_on_line(line: &str) -> Vec<(i64, (i32, u32, u32))> {
    let bytes = line.as_bytes();
    if bytes.len() < 10 {
        return Vec::new();
    }
    let mut dates = Vec::new();
    let mut idx = 0usize;
    while idx + 10 <= bytes.len() {
        let preceded_by_digit = idx > 0 && bytes[idx - 1].is_ascii_digit();
        let followed_by_digit = idx + 10 < bytes.len() && bytes[idx + 10].is_ascii_digit();
        if !preceded_by_digit
            && !followed_by_digit
            && bytes[idx + 4] == b'-'
            && bytes[idx + 7] == b'-'
            && let Some(slice) = line.get(idx..idx + 10)
            && let Some(ymd) = parse_iso_ymd(slice)
            && let Some(days) = civil_date_to_days_since_epoch(ymd.0, ymd.1, ymd.2)
        {
            dates.push((days, ymd));
            idx += 10;
            continue;
        }
        idx += 1;
    }
    dates
}

/// Parses an optional markdown audit log against `today_ymd`, computing overdue days, urgency,
/// and the next recommended audit strategy (never-run first in canonical order, else oldest).
pub fn parse_daily_audit_log(
    markdown: Option<&str>,
    today_ymd: (i32, u32, u32),
) -> DailyAuditStatus {
    let mut latest_any: Option<(i64, (i32, u32, u32))> = None;
    let mut latest_by_strategy: [Option<i64>; DAILY_AUDIT_STRATEGIES.len()] =
        [None; DAILY_AUDIT_STRATEGIES.len()];

    if let Some(content) = markdown {
        for line in content.lines() {
            let line_dates = extract_valid_dates_on_line(line);
            let Some(&(line_max_days, line_max_ymd)) =
                line_dates.iter().max_by_key(|(days, _)| *days)
            else {
                continue;
            };
            if latest_any.is_none_or(|(prev_days, _)| line_max_days > prev_days) {
                latest_any = Some((line_max_days, line_max_ymd));
            }
            for (slot_idx, strategy) in DAILY_AUDIT_STRATEGIES.iter().enumerate() {
                if line.contains(strategy)
                    && latest_by_strategy[slot_idx]
                        .is_none_or(|prev_days| line_max_days > prev_days)
                {
                    latest_by_strategy[slot_idx] = Some(line_max_days);
                }
            }
        }
    }

    let recommended_audit = select_recommended_audit(&latest_by_strategy);
    let today_days = civil_date_to_days_since_epoch(today_ymd.0, today_ymd.1, today_ymd.2);
    let days_since_last_audit = match (latest_any, today_days) {
        (Some((last_days, _)), Some(today)) => {
            let delta = today.saturating_sub(last_days).max(0);
            Some(u32::try_from(delta).unwrap_or(u32::MAX))
        }
        _ => None,
    };
    let last_audit_date = latest_any.map(|(_, ymd)| format_iso_ymd(ymd));
    let urgency = classify_audit_urgency(days_since_last_audit);

    DailyAuditStatus {
        urgency,
        days_since_last_audit,
        last_audit_date,
        recommended_audit,
    }
}

/// Selects the next audit strategy: first never-run strategy in canonical order, else the oldest run date.
fn select_recommended_audit(
    latest_by_strategy: &[Option<i64>; DAILY_AUDIT_STRATEGIES.len()],
) -> &'static str {
    for (idx, last_run) in latest_by_strategy.iter().enumerate() {
        if last_run.is_none() {
            return DAILY_AUDIT_STRATEGIES[idx];
        }
    }
    let mut best_idx = 0usize;
    let mut oldest_days = i64::MAX;
    for (idx, last_run) in latest_by_strategy.iter().enumerate() {
        if let Some(days) = *last_run
            && days < oldest_days
        {
            oldest_days = days;
            best_idx = idx;
        }
    }
    DAILY_AUDIT_STRATEGIES[best_idx]
}

/// Strips control characters and trims display strings used in tooltips and nudge prompts.
fn sanitize_display_label(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_PROMPT_LABEL_CHARS)
        .collect()
}

/// Projects `DailyAuditStatus` into a visible `StatusBarAuditPill`, returning `None` when up to date or unlinked.
pub fn project_status_bar_audit_pill(
    repo_label: &str,
    status: &DailyAuditStatus,
) -> Option<StatusBarAuditPill> {
    if status.urgency == AuditUrgency::UpToDate {
        return None;
    }
    let clean_repo = sanitize_display_label(repo_label);
    if clean_repo.is_empty() {
        return None;
    }
    let label = match status.days_since_last_audit {
        Some(days) => format!("Audit {days}d"),
        None => "Audit".to_string(),
    };
    let age_detail = match (status.days_since_last_audit, status.last_audit_date.as_deref()) {
        (Some(days), Some(date)) => format!("Last audited {date} ({days}d ago)"),
        (Some(1), None) => "1 day since last audit".to_string(),
        (Some(days), None) => format!("{days} days since last audit"),
        (None, _) => "Never audited".to_string(),
    };
    let tooltip = format!(
        "{clean_repo} \u{00b7} {age_detail} \u{00b7} Next: {} \u{00b7} Click to nudge active session to run daily audit",
        status.recommended_audit
    );

    Some(StatusBarAuditPill {
        urgency: status.urgency,
        days_overdue: status.days_since_last_audit,
        recommended_audit: status.recommended_audit.to_string(),
        repo_label: clean_repo,
        last_audit_date: status.last_audit_date.clone(),
        label,
        tooltip,
    })
}

/// Builds a concise single-line driver nudge prompt for an overdue `RULE-021` daily audit.
pub fn build_daily_audit_nudge_prompt(
    repo_label: &str,
    recommended_audit: &str,
    days_overdue: Option<u32>,
) -> String {
    let clean_repo = sanitize_display_label(repo_label);
    let repo = if clean_repo.is_empty() {
        "this repository"
    } else {
        clean_repo.as_str()
    };
    let clean_strategy = sanitize_display_label(recommended_audit);
    let strategy = if clean_strategy.is_empty() {
        DAILY_AUDIT_STRATEGIES[0]
    } else {
        clean_strategy.as_str()
    };
    let age_phrase = match days_overdue {
        None => "has not been audited yet".to_string(),
        Some(1) => "was last audited 1 day ago".to_string(),
        Some(days) => format!("was last audited {days} days ago"),
    };
    let execution_instruction = if strategy == "agent-fuzzing" {
        "run it in the driver (since agent-fuzzing dispatches its own subagents)"
    } else {
        "dispatch a subagent to run it"
    };
    format!(
        "Daily audit due for {repo} (RULE-021, {age_phrase}): please {execution_instruction} for `{strategy}` following guides/audits.md (append the RULE-022 log entry in $OWO_HOME/audits/ and add a new dated tab to the project's single RULE-046 audit artifact; findings are suggestions only per RULE-023)."
    )
}

/// Builds a safe POSIX shell snippet probing `$OWO_HOME/audits/<slug>.md` on a remote SSH Host
/// for validated `[A-Za-z0-9._-]` candidate slugs (`None` when empty or any slug fails validation).
pub fn build_remote_daily_audit_script(candidate_slugs: &[String]) -> Option<String> {
    if candidate_slugs.is_empty()
        || !candidate_slugs
            .iter()
            .all(|slug| is_valid_audit_slug(slug))
    {
        return None;
    }
    let quoted_slugs = candidate_slugs
        .iter()
        .map(|slug| shell_single_quote(slug))
        .collect::<Vec<_>>()
        .join(" ");
    let max_bytes = MAX_AUDIT_LOG_FILE_BYTES;
    Some(format!(
        "echo '{REMOTE_AUDIT_SECTION_TODAY}'; \
        date +%Y-%m-%d 2>/dev/null; \
        echo '{REMOTE_AUDIT_SECTION_LOG}'; \
        AUDITS_DIR=''; \
        if [ -n \"${{OWO_HOME:-}}\" ] && [ -d \"$OWO_HOME/{AUDITS_DIR_NAME}\" ]; then \
            AUDITS_DIR=\"$OWO_HOME/{AUDITS_DIR_NAME}\"; \
        elif [ -d \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\" ]; then \
            AUDITS_DIR=\"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\"; \
        elif [ -d \"$HOME/{LEGACY_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\" ]; then \
            AUDITS_DIR=\"$HOME/{LEGACY_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\"; \
        fi; \
        if [ -z \"$AUDITS_DIR\" ]; then \
            echo '{REMOTE_AUDIT_NO_AUDITS_DIR_SENTINEL}'; \
        else \
            FOUND=''; \
            BAD=''; \
            for SLUG in {quoted_slugs}; do \
                CAND=\"$AUDITS_DIR/$SLUG.md\"; \
                if [ ! -e \"$CAND\" ] && [ ! -L \"$CAND\" ]; then \
                    LOWER_TARGET=$(printf '%s.md' \"$SLUG\" | LC_ALL=C tr 'A-Z' 'a-z'); \
                    for ENTRY in \"$AUDITS_DIR\"/*.md; do \
                        [ -e \"$ENTRY\" ] || [ -L \"$ENTRY\" ] || continue; \
                        ENTRY_LOWER=$(basename -- \"$ENTRY\" | LC_ALL=C tr 'A-Z' 'a-z'); \
                        if [ \"$ENTRY_LOWER\" = \"$LOWER_TARGET\" ]; then CAND=\"$ENTRY\"; break; fi; \
                    done; \
                fi; \
                if [ -L \"$CAND\" ]; then \
                    BAD=1; \
                elif [ -f \"$CAND\" ]; then \
                    SIZE=$(wc -c < \"$CAND\" 2>/dev/null | tr -d ' '); \
                    case \"$SIZE\" in \
                        ''|*[!0-9]*) BAD=1 ;; \
                        *) if [ \"$SIZE\" -gt {max_bytes} ]; then BAD=1; else FOUND=\"$CAND\"; break; fi ;; \
                    esac; \
                fi; \
            done; \
            if [ -n \"$FOUND\" ]; then \
                head -c {max_bytes} \"$FOUND\" 2>/dev/null; \
            elif [ -n \"$BAD\" ]; then \
                echo '{REMOTE_AUDIT_OVERSIZED_SENTINEL}'; \
            else \
                echo '{REMOTE_AUDIT_MISSING_SENTINEL}'; \
            fi; \
        fi"
    ))
}

/// Builds a safe POSIX shell snippet for a remote non-GitHub git repository identified by `active_cwd`.
///
/// Walks upward from `active_cwd` for `.git`; when found, emits `===AUDIT_REPO_LABEL===` and reads
/// `$OWO_HOME/audits/<folder>.md`. Returns `None` when `active_cwd` is empty or contains control characters.
pub fn build_remote_daily_audit_script_for_cwd(active_cwd: &str) -> Option<String> {
    let trimmed = active_cwd.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let quoted_cwd = shell_single_quote(trimmed);
    let max_bytes = MAX_AUDIT_LOG_FILE_BYTES;
    Some(format!(
        "echo '{REMOTE_AUDIT_SECTION_TODAY}'; \
        date +%Y-%m-%d 2>/dev/null; \
        PROBE={quoted_cwd}; \
        REPO_ROOT=''; \
        while [ -n \"$PROBE\" ]; do \
            if [ -e \"$PROBE/.git\" ]; then REPO_ROOT=\"$PROBE\"; break; fi; \
            PARENT=$(dirname -- \"$PROBE\" 2>/dev/null); \
            if [ -z \"$PARENT\" ] || [ \"$PARENT\" = \"$PROBE\" ]; then break; fi; \
            PROBE=\"$PARENT\"; \
        done; \
        if [ -z \"$REPO_ROOT\" ]; then \
            echo '{REMOTE_AUDIT_SECTION_REPO_LABEL}'; \
            echo '{REMOTE_AUDIT_NO_REPO_SENTINEL}'; \
            echo '{REMOTE_AUDIT_SECTION_LOG}'; \
            echo '{REMOTE_AUDIT_MISSING_SENTINEL}'; \
        else \
            BASE=$(basename -- \"$REPO_ROOT\" 2>/dev/null); \
            SLUG=$(printf '%s' \"$BASE\" | LC_ALL=C tr -cd 'A-Za-z0-9._-' | cut -c1-{MAX_AUDIT_SLUG_LEN}); \
            while [ \"${{SLUG#.}}\" != \"$SLUG\" ]; do SLUG=\"${{SLUG#.}}\"; done; \
            while [ \"${{SLUG%.}}\" != \"$SLUG\" ]; do SLUG=\"${{SLUG%.}}\"; done; \
            echo '{REMOTE_AUDIT_SECTION_REPO_LABEL}'; \
            printf '%s\\n' \"$SLUG\"; \
            echo '{REMOTE_AUDIT_SECTION_LOG}'; \
            AUDITS_DIR=''; \
            if [ -n \"${{OWO_HOME:-}}\" ] && [ -d \"$OWO_HOME/{AUDITS_DIR_NAME}\" ]; then \
                AUDITS_DIR=\"$OWO_HOME/{AUDITS_DIR_NAME}\"; \
            elif [ -d \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\" ]; then \
                AUDITS_DIR=\"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\"; \
            elif [ -d \"$HOME/{LEGACY_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\" ]; then \
                AUDITS_DIR=\"$HOME/{LEGACY_OWO_HOME_DIR_NAME}/{AUDITS_DIR_NAME}\"; \
            fi; \
            if [ -z \"$AUDITS_DIR\" ]; then \
                echo '{REMOTE_AUDIT_NO_AUDITS_DIR_SENTINEL}'; \
            elif [ -z \"$SLUG\" ]; then \
                echo '{REMOTE_AUDIT_MISSING_SENTINEL}'; \
            else \
                CAND=\"$AUDITS_DIR/$SLUG.md\"; \
                if [ -L \"$CAND\" ]; then \
                    echo '{REMOTE_AUDIT_OVERSIZED_SENTINEL}'; \
                elif [ -f \"$CAND\" ]; then \
                    SIZE=$(wc -c < \"$CAND\" 2>/dev/null | tr -d ' '); \
                    case \"$SIZE\" in \
                        ''|*[!0-9]*) echo '{REMOTE_AUDIT_OVERSIZED_SENTINEL}' ;; \
                        *) if [ \"$SIZE\" -gt {max_bytes} ]; then echo '{REMOTE_AUDIT_OVERSIZED_SENTINEL}'; else head -c {max_bytes} \"$CAND\" 2>/dev/null; fi ;; \
                    esac; \
                else \
                    echo '{REMOTE_AUDIT_MISSING_SENTINEL}'; \
                fi; \
            fi; \
        fi"
    ))
}

/// Parses stdout emitted by `build_remote_daily_audit_script` or `build_remote_daily_audit_script_for_cwd`.
pub fn parse_remote_daily_audit_output(
    stdout: &str,
    fallback_today_ymd: (i32, u32, u32),
) -> RemoteDailyAuditProbe {
    #[derive(Clone, Copy)]
    enum Section {
        None,
        Today,
        RepoLabel,
        Log,
    }

    let mut section = Section::None;
    let mut today_raw = String::new();
    let mut repo_label_raw = String::new();
    let mut log_body = String::new();
    let mut saw_log_section = false;

    for line in stdout.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == REMOTE_AUDIT_SECTION_TODAY {
            section = Section::Today;
            continue;
        }
        if trimmed == REMOTE_AUDIT_SECTION_REPO_LABEL {
            section = Section::RepoLabel;
            continue;
        }
        if trimmed == REMOTE_AUDIT_SECTION_LOG {
            section = Section::Log;
            saw_log_section = true;
            continue;
        }
        match section {
            Section::None => {}
            Section::Today => {
                if today_raw.is_empty() && !trimmed.is_empty() {
                    today_raw.push_str(trimmed);
                }
            }
            Section::RepoLabel => {
                if repo_label_raw.is_empty() && !trimmed.is_empty() {
                    repo_label_raw.push_str(trimmed);
                }
            }
            Section::Log => {
                if log_body.len() <= MAX_AUDIT_LOG_FILE_BYTES {
                    log_body.push_str(line);
                }
            }
        }
    }

    let today_ymd = parse_iso_ymd(today_raw.trim()).unwrap_or(fallback_today_ymd);
    let repo_label = {
        let trimmed = repo_label_raw.trim();
        if trimmed.is_empty() || trimmed == REMOTE_AUDIT_NO_REPO_SENTINEL {
            None
        } else {
            sanitize_audit_slug(trimmed)
        }
    };
    let outcome = if !saw_log_section || log_body.len() > MAX_AUDIT_LOG_FILE_BYTES {
        AuditLogReadOutcome::Unreadable
    } else {
        match log_body.trim() {
            REMOTE_AUDIT_NO_AUDITS_DIR_SENTINEL => AuditLogReadOutcome::NoAuditsDir,
            REMOTE_AUDIT_MISSING_SENTINEL => AuditLogReadOutcome::Missing,
            REMOTE_AUDIT_OVERSIZED_SENTINEL => AuditLogReadOutcome::Unreadable,
            _ => AuditLogReadOutcome::Present(log_body),
        }
    };

    RemoteDailyAuditProbe {
        today_ymd,
        repo_label,
        outcome,
    }
}
