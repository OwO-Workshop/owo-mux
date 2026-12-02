use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
#[cfg(any(test, feature = "sim"))]
use std::sync::Mutex;

use crate::controller::CockpitController;
use crate::domain::{HostId, SessionId, Ticket, TicketId, TicketState};
use crate::error::CoreError;

/// Default Host alias used by the 1-click worktree Dispatch launcher when config omits one.
pub const DEFAULT_DISPATCH_HOST: &str = "mini";

/// Default coding agent CLI launched by 1-click worktree Dispatch when config omits one.
pub const DEFAULT_DISPATCH_AGENT: &str = "agy";

/// Config path relative to the user's home directory (`~/.config/code-buddy/config.toml`).
pub const CONFIG_RELATIVE_PATH: &str = ".config/code-buddy/config.toml";

/// Optional project-owned worktree bootstrap hook run after `git worktree add`.
pub const WORKTREE_SETUP_HOOK_RELATIVE_PATH: &str = ".code-buddy/setup.sh";

/// Canonical label marking a Frontier Ticket as ready for autonomous agent dispatch.
pub const READY_FOR_AGENT_LABEL: &str = "ready-for-agent";

/// Maximum length of the slugified title suffix in `cb/<n>-<slug>` worktree branches.
pub const MAX_BRANCH_SLUG_LEN: usize = 48;

/// Fallback branch slug when an issue title contains no ASCII alphanumeric characters.
pub const FALLBACK_BRANCH_SLUG: &str = "ticket";

/// Maximum display length of a Session title derived from a dispatched Ticket.
const MAX_DISPATCH_SESSION_TITLE_LEN: usize = 44;

/// Boxed `Send` future returned by async `TicketSource` trait methods so the trait stays object-safe.
pub type TicketFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, CoreError>> + Send + 'a>>;

/// Validated, ASCII-lowercased `owner/repo` GitHub repository slug.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoSlug {
    owner: String,
    name: String,
}

impl RepoSlug {
    /// Validates and normalizes an `owner/repo` repository slug, rejecting traversal or malformed input.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        let mut parts = trimmed.split('/');
        let Some(owner) = parts.next() else {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        };
        let Some(name) = parts.next() else {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        };
        if parts.next().is_some() || !is_valid_slug_segment(owner) || !is_valid_slug_segment(name) {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        }
        Ok(Self {
            owner: owner.to_ascii_lowercase(),
            name: name.to_ascii_lowercase(),
        })
    }

    /// Returns the normalized repository owner segment.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Returns the normalized repository name segment.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the canonical `owner/repo` string.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// Builds the canonical `TicketId` (`owner/repo#<number>`) for an issue in this repository.
    pub fn ticket_id(&self, number: u64) -> TicketId {
        TicketId::new(format!("{}/{}#{number}", self.owner, self.name))
    }

    /// Extracts the `RepoSlug` prefix from a canonical `TicketId` (`owner/repo#<number>`).
    pub fn from_ticket_id(ticket_id: &TicketId) -> Option<Self> {
        let (repo_part, _number_part) = ticket_id.as_str().rsplit_once('#')?;
        Self::parse(repo_part).ok()
    }
}

impl fmt::Display for RepoSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Returns `true` for non-empty GitHub owner/repo path segments containing only `[A-Za-z0-9._-]` (excluding `.` and `..`).
fn is_valid_slug_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    segment
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Returns `true` for non-empty Host aliases free of whitespace/control bytes and not starting with `'-'`.
fn is_valid_host_alias(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
}

/// Returns `true` for a single non-empty executable name or path without whitespace or control bytes.
pub fn is_valid_agent_command(command: &str) -> bool {
    !command.is_empty()
        && command
            .bytes()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
}

/// Rich Ticket metadata returned by a `TicketSource` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketRecord {
    pub id: TicketId,
    pub repository: RepoSlug,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub is_open: bool,
    pub parent_number: Option<u64>,
    pub sub_issue_total: u32,
    pub sub_issue_completed: u32,
    pub open_blocker_count: u32,
    pub blocked_by_numbers: Vec<u64>,
}

impl TicketRecord {
    /// Returns whether the Ticket carries `label` (ASCII case-insensitive).
    pub fn has_label(&self, label: &str) -> bool {
        self.labels
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(label))
    }

    /// Returns whether the Ticket carries the canonical `ready-for-agent` label.
    pub fn is_ready_for_agent(&self) -> bool {
        self.has_label(READY_FOR_AGENT_LABEL)
    }

    /// Projects this record into the lightweight `Ticket` summary tracked by `CockpitController`.
    pub fn to_domain_ticket(
        &self,
        state: TicketState,
        linked_session_id: Option<SessionId>,
    ) -> Ticket {
        Ticket {
            id: self.id.clone(),
            number: self.number,
            repository: self.repository.full_name(),
            title: self.title.clone(),
            state,
            linked_session_id,
        }
    }
}

/// Pluggable async port trait for fetching and updating Tickets from a tracker (`gh` CLI, Linear, Markdown, or sim).
pub trait TicketSource: Send + Sync {
    /// Lists open Tickets for `repo`.
    fn list_open<'a>(&'a self, repo: &'a RepoSlug) -> TicketFuture<'a, Vec<TicketRecord>>;

    /// Fetches a single Ticket by repository and number. Returns `Ok(None)` when not found (PROG-074).
    fn get<'a>(&'a self, repo: &'a RepoSlug, number: u64)
    -> TicketFuture<'a, Option<TicketRecord>>;

    /// Claims a Ticket for the current user (for example `gh issue edit <n> --add-assignee @me`).
    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()>;

    /// Posts a comment body onto a Ticket.
    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()>;
}

/// Filter controlling which Tickets appear in the Tickets Panel (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TicketFilter {
    /// Show only open Tickets belonging to the active Session's repository.
    CurrentRepo,
    /// Show open Tickets across all configured and discovered repositories.
    #[default]
    AllWatchedRepos,
    /// Show only unblocked, unclaimed Frontier Tickets.
    Frontier,
    /// Show only Active Tickets linked to a live Session.
    Active,
    /// Show only Blocked Tickets with open upstream blockers.
    Blocked,
}

impl TicketFilter {
    /// Parses a case-insensitive Tickets Panel filter wire name (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "all" | "all-watched-repos" => Some(Self::AllWatchedRepos),
            "current-repo" => Some(Self::CurrentRepo),
            "frontier" => Some(Self::Frontier),
            "active" => Some(Self::Active),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }

    /// Lowercase wire identifier for JSON responses and CLI parity (`PROG-012`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllWatchedRepos => "all",
            Self::CurrentRepo => "current-repo",
            Self::Frontier => "frontier",
            Self::Active => "active",
            Self::Blocked => "blocked",
        }
    }
}

/// A Ticket classified into a Tickets Panel section alongside any linked live Session and active blocker count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedTicket {
    pub record: TicketRecord,
    pub state: TicketState,
    pub linked_session_id: Option<SessionId>,
    /// Effective open blocker count (native GitHub count when nonzero, otherwise open fallback references).
    pub active_blocker_count: u32,
}

/// Open Tickets grouped into the three canonical Tickets Panel sections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupedTickets {
    pub frontier: Vec<GroupedTicket>,
    pub active: Vec<GroupedTicket>,
    pub blocked: Vec<GroupedTicket>,
}

impl GroupedTickets {
    /// Total count of visible open Tickets across Frontier, Active, and Blocked sections.
    pub fn total_count(&self) -> usize {
        self.frontier.len() + self.active.len() + self.blocked.len()
    }
}

/// Groups open Tickets into Active (linked to a live Session), Blocked, and Frontier sections.
///
/// Closed Tickets are omitted. Within Frontier, `ready-for-agent` Tickets sort first, followed by
/// deterministic `(repository, number)` order.
pub fn group_tickets(
    records: &[TicketRecord],
    linked_sessions: &HashMap<TicketId, SessionId>,
    filter: TicketFilter,
    current_repo: Option<&RepoSlug>,
) -> GroupedTickets {
    let mut open_numbers_by_repo: HashMap<&RepoSlug, HashSet<u64>> = HashMap::new();
    for record in records {
        if record.is_open {
            open_numbers_by_repo
                .entry(&record.repository)
                .or_default()
                .insert(record.number);
        }
    }

    let mut grouped = GroupedTickets::default();

    for record in records {
        if !record.is_open {
            continue;
        }
        if filter == TicketFilter::CurrentRepo {
            let Some(active_repo) = current_repo else {
                continue;
            };
            if &record.repository != active_repo {
                continue;
            }
        }

        let open_in_repo = open_numbers_by_repo.get(&record.repository);
        let open_fallback_count = record
            .blocked_by_numbers
            .iter()
            .filter(|&&blocker_number| {
                blocker_number != record.number
                    && open_in_repo.is_some_and(|open_set| open_set.contains(&blocker_number))
            })
            .count();
        let fallback_count_u32 = u32::try_from(open_fallback_count).unwrap_or(u32::MAX);
        let active_blocker_count = if record.open_blocker_count > 0 {
            record.open_blocker_count
        } else {
            fallback_count_u32
        };

        if let Some(&session_id) = linked_sessions.get(&record.id) {
            grouped.active.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Active,
                linked_session_id: Some(session_id),
                active_blocker_count,
            });
            continue;
        }

        if active_blocker_count > 0 {
            grouped.blocked.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Blocked,
                linked_session_id: None,
                active_blocker_count,
            });
        } else {
            grouped.frontier.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Frontier,
                linked_session_id: None,
                active_blocker_count: 0,
            });
        }
    }

    grouped.active.sort_by(|left, right| {
        left.record
            .repository
            .cmp(&right.record.repository)
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    grouped.frontier.sort_by(|left, right| {
        right
            .record
            .is_ready_for_agent()
            .cmp(&left.record.is_ready_for_agent())
            .then_with(|| left.record.repository.cmp(&right.record.repository))
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    grouped.blocked.sort_by(|left, right| {
        left.record
            .repository
            .cmp(&right.record.repository)
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    match filter {
        TicketFilter::AllWatchedRepos | TicketFilter::CurrentRepo => {}
        TicketFilter::Frontier => {
            grouped.active.clear();
            grouped.blocked.clear();
        }
        TicketFilter::Active => {
            grouped.frontier.clear();
            grouped.blocked.clear();
        }
        TicketFilter::Blocked => {
            grouped.frontier.clear();
            grouped.active.clear();
        }
    }

    grouped
}

/// Parses fallback `Blocked by: #12, #15` lines from an issue body when native dependencies are unavailable.
pub fn extract_fallback_blockers(body: &str) -> Vec<u64> {
    let mut blockers = Vec::new();
    for line in body.lines() {
        let lower = line.trim().to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("blocked by:") else {
            continue;
        };
        let bytes = rest.as_bytes();
        let mut cursor = 0;
        while cursor < bytes.len() {
            if bytes[cursor] == b'#' {
                let valid_boundary = cursor == 0
                    || matches!(bytes[cursor - 1], b' ' | b'\t' | b',' | b';' | b'(' | b'[');
                if valid_boundary {
                    let digit_start = cursor + 1;
                    let mut digit_end = digit_start;
                    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
                        digit_end += 1;
                    }
                    if digit_end > digit_start
                        && let Ok(number) = rest[digit_start..digit_end].parse::<u64>()
                        && number > 0
                        && !blockers.contains(&number)
                    {
                        blockers.push(number);
                    }
                    cursor = digit_end;
                    continue;
                }
            }
            cursor += 1;
        }
    }
    blockers
}

/// Parses a fallback `Part of #10` parent reference from an issue body when `parent_issue_url` is absent.
pub fn extract_fallback_parent(body: &str) -> Option<u64> {
    for line in body.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(after_prefix) = lower.strip_prefix("part of #") {
            let digits_len = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if digits_len > 0
                && let Ok(number) = after_prefix[..digits_len].parse::<u64>()
                && number > 0
            {
                return Some(number);
            }
        }
    }
    None
}

/// Parsed `~/.config/code-buddy/config.toml` settings for watched repositories and Dispatch defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketsConfig {
    pub watched_repos: Vec<RepoSlug>,
    pub default_host: HostId,
    pub default_agent: String,
    pub repo_paths: BTreeMap<RepoSlug, String>,
}

impl Default for TicketsConfig {
    fn default() -> Self {
        Self {
            watched_repos: Vec::new(),
            default_host: HostId::new(DEFAULT_DISPATCH_HOST),
            default_agent: DEFAULT_DISPATCH_AGENT.to_string(),
            repo_paths: BTreeMap::new(),
        }
    }
}

/// Resolves the canonical `~/.config/code-buddy/config.toml` path from `home_dir`.
pub fn default_config_path(home_dir: &Path) -> PathBuf {
    home_dir.join(CONFIG_RELATIVE_PATH)
}

/// Parses `~/.config/code-buddy/config.toml` into a validated `TicketsConfig` (PROG-075).
///
/// Strictly validates `[tickets]`, `[dispatch]`, `[repos]`, and top-level keys (`watched_repos`,
/// `default_host`, `default_agent`). Unrecognized sections (such as `[hosts]` or `[mcp]`) are
/// skipped cleanly so sibling features can store richer TOML in the same file.
// shortcut: minimal TOML subset parser avoids adding a `toml` dependency to zero-dep `code-buddy-core`.
pub fn parse_tickets_config(toml_source: &str) -> Result<TicketsConfig, CoreError> {
    let mut config = TicketsConfig::default();
    let mut current_section = String::new();
    let lines: Vec<&str> = toml_source.lines().collect();
    let mut line_index: usize = 0;

    while line_index < lines.len() {
        let line_number = line_index + 1;
        let stripped = strip_toml_comment(lines[line_index]).trim();
        if stripped.is_empty() {
            line_index += 1;
            continue;
        }

        if let Some(after_open) = stripped.strip_prefix('[') {
            if after_open.starts_with('[') {
                // Skip TOML array-of-tables headers such as `[[hosts]]` belonging to other modules.
                if let Some(inner) = after_open
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix("]]"))
                {
                    let trimmed_section = inner.trim();
                    if !trimmed_section.is_empty() {
                        current_section = format!("[[{trimmed_section}]]");
                        line_index += 1;
                        continue;
                    }
                }
            }
            let Some(section_name) = after_open.strip_suffix(']') else {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "unclosed table header".to_string(),
                });
            };
            let trimmed_section = section_name.trim();
            if trimmed_section.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "empty table header".to_string(),
                });
            }
            current_section = trimmed_section.to_string();
            line_index += 1;
            continue;
        }

        if !is_known_tickets_section(&current_section) {
            // Skip entries inside foreign sections (for example `[hosts]` or `[mcp]`) without failing on richer TOML.
            line_index += 1;
            continue;
        }

        let Some((raw_key, raw_value_first_line)) = split_toml_key_value(stripped) else {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: "expected `key = value` entry".to_string(),
            });
        };

        let key = parse_toml_key(raw_key, line_number)?;
        let mut combined_value = raw_value_first_line.trim().to_string();

        if combined_value.starts_with('[') && !array_brackets_balanced(&combined_value) {
            while !array_brackets_balanced(&combined_value) {
                line_index += 1;
                if line_index >= lines.len() {
                    return Err(CoreError::InvalidConfig {
                        key,
                        message: format!("unterminated array starting at line {line_number}"),
                    });
                }
                let continuation = strip_toml_comment(lines[line_index]).trim();
                if !continuation.is_empty() {
                    combined_value.push(' ');
                    combined_value.push_str(continuation);
                }
            }
        }

        apply_config_entry(
            &mut config,
            &current_section,
            &key,
            &combined_value,
            line_number,
        )?;
        line_index += 1;
    }

    Ok(config)
}

/// Returns `true` for sections owned by `TicketsConfig` (`""`, `"tickets"`, `"dispatch"`, or `"repos"`).
fn is_known_tickets_section(section: &str) -> bool {
    matches!(section, "" | "tickets" | "dispatch" | "repos")
}

/// Validates and applies one `key = value` entry from `section` into `config`, rejecting unknown keys in owned sections.
fn apply_config_entry(
    config: &mut TicketsConfig,
    section: &str,
    key: &str,
    raw_value: &str,
    line_number: usize,
) -> Result<(), CoreError> {
    let qualified_key = if section.is_empty() {
        key.to_string()
    } else {
        format!("{section}.{key}")
    };

    match (section, key) {
        ("" | "tickets", "watched_repos") => {
            let entries = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
            let mut slugs = Vec::with_capacity(entries.len());
            for entry in entries {
                let slug = RepoSlug::parse(&entry).map_err(|_| CoreError::InvalidConfig {
                    key: qualified_key.clone(),
                    message: format!("invalid repo slug `{entry}` at line {line_number}"),
                })?;
                if !slugs.contains(&slug) {
                    slugs.push(slug);
                }
            }
            config.watched_repos = slugs;
        }
        ("" | "dispatch", "default_host") => {
            let host = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = host.trim();
            if !is_valid_host_alias(trimmed) {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "default_host `{trimmed}` must be non-empty, contain no whitespace, and not start with `-` (line {line_number})"
                    ),
                });
            }
            config.default_host = HostId::new(trimmed);
        }
        ("" | "dispatch", "default_agent") => {
            let agent = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = agent.trim();
            if !is_valid_agent_command(trimmed) {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "default_agent `{trimmed}` must be a single command name or path without whitespace (line {line_number})"
                    ),
                });
            }
            config.default_agent = trimmed.to_string();
        }
        ("repos", repo_key) => {
            let slug = RepoSlug::parse(repo_key).map_err(|_| CoreError::InvalidConfig {
                key: qualified_key.clone(),
                message: format!("invalid repo slug `{repo_key}` at line {line_number}"),
            })?;
            let path = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = path.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "repo path cannot be empty or contain NUL at line {line_number}"
                    ),
                });
            }
            config.repo_paths.insert(slug, trimmed.to_string());
        }
        ("tickets" | "dispatch", _) => {
            return Err(CoreError::InvalidConfig {
                key: qualified_key,
                message: format!("unknown config key at line {line_number}"),
            });
        }
        _ => {
            // Top-level keys belonging to other features stay allowed for forward compatibility.
        }
    }

    Ok(())
}

/// Visits every byte in `input` outside single- and double-quoted TOML string literals.
fn find_unquoted_byte(input: &str, target: u8) -> Option<usize> {
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for (index, byte) in input.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double_quotes {
            if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_double_quotes = false;
            }
            continue;
        }
        if in_single_quotes {
            if byte == b'\'' {
                in_single_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => in_double_quotes = true,
            b'\'' => in_single_quotes = true,
            found if found == target => return Some(index),
            _ => {}
        }
    }
    None
}

/// Returns the prefix of `line` before the first unquoted `#` TOML comment marker.
fn strip_toml_comment(line: &str) -> &str {
    match find_unquoted_byte(line, b'#') {
        Some(comment_index) => &line[..comment_index],
        None => line,
    }
}

/// Splits `line` at its first unquoted `=` into trimmed `(key, value)`.
fn split_toml_key_value(line: &str) -> Option<(&str, &str)> {
    let equals_index = find_unquoted_byte(line, b'=')?;
    Some((line[..equals_index].trim(), line[equals_index + 1..].trim()))
}

/// Parses a bare or quoted TOML key before `=`, returning `CoreError::InvalidConfig` on invalid syntax.
fn parse_toml_key(raw: &str, line_number: usize) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: "empty key before `=`".to_string(),
        });
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        parse_toml_string(trimmed, &format!("line {line_number}"), line_number)
    } else if trimmed
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Ok(trimmed.to_string())
    } else {
        Err(CoreError::InvalidConfig {
            key: trimmed.to_string(),
            message: format!("invalid bare key at line {line_number}"),
        })
    }
}

/// Returns `true` once `[` / `]` brackets outside quotes return to depth 0, supporting multi-line TOML arrays.
fn array_brackets_balanced(value: &str) -> bool {
    let mut depth: usize = 0;
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for byte in value.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double_quotes {
            if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_double_quotes = false;
            }
            continue;
        }
        if in_single_quotes {
            if byte == b'\'' {
                in_single_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => in_double_quotes = true,
            b'\'' => in_single_quotes = true,
            b'[' => {
                // Clamp nesting depth to usize::MAX rather than wrapping on pathological input.
                depth = depth.saturating_add(1);
            }
            b']' => {
                // Clamp unmatched closing brackets to 0 so balance check remains panic-free.
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Parses a comma-separated TOML string array `["a", "b"]` into a `Vec<String>`.
fn parse_toml_string_array(
    raw: &str,
    key: &str,
    line_number: usize,
) -> Result<Vec<String>, CoreError> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("expected string array `[...]` at line {line_number}"),
        });
    };

    let mut items = Vec::new();
    let mut cursor = inner.trim();

    while !cursor.is_empty() {
        let (parsed, rest) = consume_toml_string(cursor, key, line_number)?;
        items.push(parsed);
        let after_ws = rest.trim_start();
        if after_ws.is_empty() {
            break;
        }
        let Some(after_comma) = after_ws.strip_prefix(',') else {
            return Err(CoreError::InvalidConfig {
                key: key.to_string(),
                message: format!("expected `,` between array items at line {line_number}"),
            });
        };
        cursor = after_comma.trim_start();
    }

    Ok(items)
}

/// Parses a single TOML quoted string value, rejecting unexpected trailing tokens.
fn parse_toml_string(raw: &str, key: &str, line_number: usize) -> Result<String, CoreError> {
    let (parsed, rest) = consume_toml_string(raw.trim(), key, line_number)?;
    if !rest.trim().is_empty() {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("unexpected trailing characters after string at line {line_number}"),
        });
    }
    Ok(parsed)
}

/// Consumes one leading single- or double-quoted TOML string from `input`, returning `(decoded, remainder)`.
fn consume_toml_string<'a>(
    input: &'a str,
    key: &str,
    line_number: usize,
) -> Result<(String, &'a str), CoreError> {
    if let Some(after_quote) = input.strip_prefix('\'') {
        let Some(end_index) = after_quote.find('\'') else {
            return Err(CoreError::InvalidConfig {
                key: key.to_string(),
                message: format!("unterminated single-quoted string at line {line_number}"),
            });
        };
        return Ok((
            after_quote[..end_index].to_string(),
            &after_quote[end_index + 1..],
        ));
    }

    let Some(after_quote) = input.strip_prefix('"') else {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("expected quoted string at line {line_number}"),
        });
    };

    let mut output = String::new();
    let mut chars = after_quote.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => return Ok((output, &after_quote[index + 1..])),
            '\\' => {
                let Some((_, escaped)) = chars.next() else {
                    return Err(CoreError::InvalidConfig {
                        key: key.to_string(),
                        message: format!("unterminated escape sequence at line {line_number}"),
                    });
                };
                match escaped {
                    '"' => output.push('"'),
                    '\\' => output.push('\\'),
                    'n' => output.push('\n'),
                    'r' => output.push('\r'),
                    't' => output.push('\t'),
                    other => {
                        return Err(CoreError::InvalidConfig {
                            key: key.to_string(),
                            message: format!(
                                "unsupported escape `\\{other}` at line {line_number}"
                            ),
                        });
                    }
                }
            }
            other => output.push(other),
        }
    }

    Err(CoreError::InvalidConfig {
        key: key.to_string(),
        message: format!("unterminated double-quoted string at line {line_number}"),
    })
}

/// Extracts a GitHub `RepoSlug` from standard HTTPS, SSH, or `git://` remote URLs.
pub fn parse_github_remote_url(remote_url: &str) -> Option<RepoSlug> {
    let trimmed = remote_url.trim();
    let path_part = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("git://github.com/"))?;

    let cleaned = path_part
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path_part.trim_end_matches('/'));
    RepoSlug::parse(cleaned).ok()
}

/// Merges pinned `config.toml` repos and auto-discovered Session repos without duplicates.
pub fn merge_watched_repos(pinned: &[RepoSlug], discovered: &[RepoSlug]) -> Vec<RepoSlug> {
    let mut merged = Vec::with_capacity(pinned.len() + discovered.len());
    for slug in pinned.iter().chain(discovered.iter()) {
        if !merged.contains(slug) {
            merged.push(slug.clone());
        }
    }
    merged
}

/// Normalizes a Session working directory string, decoding OSC 7 `file://<host>/<path>` URIs
/// and stripping redundant trailing slashes (preserving `"/"`).
pub fn decode_working_directory_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = if let Some(without_scheme) = trimmed.strip_prefix("file://") {
        let slash_index = without_scheme.find('/')?;
        let encoded_path = &without_scheme[slash_index..];
        percent_decode_path(encoded_path)?
    } else {
        trimmed.to_string()
    };

    if decoded.contains('\0') {
        return None;
    }

    let stripped = decoded.trim_end_matches('/');
    if stripped.is_empty() {
        if decoded.starts_with('/') {
            Some("/".to_string())
        } else {
            None
        }
    } else {
        Some(stripped.to_string())
    }
}

/// Percent-decodes an RFC 3986 URI path segment into valid UTF-8, returning `None` on malformed escapes.
fn percent_decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let hex_str = std::str::from_utf8(hex).ok()?;
            let value = u8::from_str_radix(hex_str, 16).ok()?;
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Matches a normalized working directory (or OSC 7 URI) against `[repos]` config entries.
///
/// Matches exact checkouts, nested subdirectories, and sibling `<repo>-wt` worktree folders,
/// preferring the longest matching path prefix so nested repositories resolve deterministically.
pub fn match_configured_repo_for_dir(
    dir: &str,
    repo_paths: &BTreeMap<RepoSlug, String>,
) -> Option<RepoSlug> {
    let normalized_dir = decode_working_directory_path(dir)?;
    let mut best: Option<(usize, RepoSlug)> = None;

    for (slug, raw_root) in repo_paths {
        let Some(normalized_root) = decode_working_directory_path(raw_root) else {
            continue;
        };
        if path_matches_prefix(&normalized_dir, &normalized_root) {
            let score = normalized_root.len();
            if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                best = Some((score, slug.clone()));
            }
        }
        if normalized_root != "/" {
            let worktree_parent = format!("{normalized_root}-wt");
            if path_matches_prefix(&normalized_dir, &worktree_parent) {
                let score = worktree_parent.len();
                if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                    best = Some((score, slug.clone()));
                }
            }
        }
    }

    best.map(|(_, slug)| slug)
}

/// Returns `true` when `path` equals `prefix` or sits beneath `prefix/` on a path-segment boundary.
fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    if prefix == "/" {
        return path.starts_with('/');
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Replaces cached `TicketRecord` entries for `repo` with `fresh` without touching other repositories.
pub fn merge_repo_ticket_records(
    records: &mut Vec<TicketRecord>,
    repo: &RepoSlug,
    mut fresh: Vec<TicketRecord>,
) {
    records.retain(|existing| &existing.repository != repo);
    records.append(&mut fresh);
}

/// Result of synchronously resolving the active Session's repository from cached and configured state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRepoResolution {
    /// Resolved immediately from a linked Ticket, `(host_id, normalized_dir)` cache hit, or `[repos]` config.
    Resolved(Option<RepoSlug>),
    /// Cache miss requiring a non-blocking background git/SSH probe for `(host_id, normalized_dir)`.
    NeedsBackgroundLookup {
        host_id: HostId,
        normalized_dir: String,
    },
}

/// Resolves the active Session's GitHub repository without performing blocking I/O.
///
/// Priority:
/// 1. Linked Ticket repository on the active Session.
/// 2. Cached `(session.host_id, normalized_working_dir)` lookup or `[repos]` config match.
/// 3. Background lookup request for an uncached `(session.host_id, normalized_working_dir)`.
/// 4. Process `fallback_process_cwd` on `local_host_id` only when no active Session exists or
///    the active local Session has not reported a working directory yet.
pub fn resolve_active_session_repo(
    controller: &CockpitController,
    repo_paths: &BTreeMap<RepoSlug, String>,
    dir_repo_cache: &HashMap<(HostId, String), Option<RepoSlug>>,
    local_host_id: &HostId,
    fallback_process_cwd: Option<&str>,
) -> ActiveRepoResolution {
    if let Some(session) = controller
        .active_session_id()
        .and_then(|active_id| controller.session(active_id))
    {
        if let Some(linked_repo) = session
            .linked_ticket_id
            .as_ref()
            .and_then(RepoSlug::from_ticket_id)
        {
            return ActiveRepoResolution::Resolved(Some(linked_repo));
        }

        if let Some(raw_dir) = session.working_directory.as_deref() {
            return resolve_host_dir_from_cache_or_config(
                &session.host_id,
                raw_dir,
                repo_paths,
                dir_repo_cache,
            );
        }

        if &session.host_id != local_host_id {
            return ActiveRepoResolution::Resolved(None);
        }
    }

    match fallback_process_cwd {
        Some(raw_cwd) => resolve_host_dir_from_cache_or_config(
            local_host_id,
            raw_cwd,
            repo_paths,
            dir_repo_cache,
        ),
        None => ActiveRepoResolution::Resolved(None),
    }
}

/// Synchronously resolves `(host_id, raw_dir)` from `dir_repo_cache` or `[repos]` config, otherwise requesting a background lookup.
fn resolve_host_dir_from_cache_or_config(
    host_id: &HostId,
    raw_dir: &str,
    repo_paths: &BTreeMap<RepoSlug, String>,
    dir_repo_cache: &HashMap<(HostId, String), Option<RepoSlug>>,
) -> ActiveRepoResolution {
    let Some(normalized_dir) = decode_working_directory_path(raw_dir) else {
        return ActiveRepoResolution::Resolved(None);
    };
    if let Some(cached) = dir_repo_cache.get(&(host_id.clone(), normalized_dir.clone())) {
        return ActiveRepoResolution::Resolved(cached.clone());
    }
    if let Some(configured) = match_configured_repo_for_dir(&normalized_dir, repo_paths) {
        return ActiveRepoResolution::Resolved(Some(configured));
    }
    ActiveRepoResolution::NeedsBackgroundLookup {
        host_id: host_id.clone(),
        normalized_dir,
    }
}

/// Input parameters for planning a 1-click worktree Dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRequest {
    pub ticket: TicketRecord,
    pub repo_root: String,
    pub host_id: HostId,
    pub agent_command: String,
}

/// Pure, transport-agnostic worktree & native CLI Session plan produced before running git/PTY effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub ticket_id: TicketId,
    pub repository: RepoSlug,
    pub issue_number: u64,
    pub repo_root: String,
    pub worktree_parent_dir: String,
    pub worktree_path: String,
    pub branch_name: String,
    pub host_id: HostId,
    pub agent_command: String,
    pub agent_args: Vec<String>,
    pub session_title: String,
    pub buddy_note: String,
}

/// Converts an issue title into a lowercase ASCII branch slug bounded to `MAX_BRANCH_SLUG_LEN`.
pub fn slugify_issue_title(title: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;

    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_was_dash = false;
        } else if !slug.is_empty() && !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
        if slug.len() >= MAX_BRANCH_SLUG_LEN {
            break;
        }
    }

    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        FALLBACK_BRANCH_SLUG.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Builds the unmodified native CLI arguments for launching an interactive agent seeded with `initial_prompt`.
pub fn build_agent_invocation(agent_command: &str, initial_prompt: &str) -> Vec<String> {
    let binary_name = Path::new(agent_command.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(agent_command.trim());

    match binary_name {
        "agy" => vec!["-i".to_string(), initial_prompt.to_string()],
        "zsh" | "bash" | "sh" | "fish" => Vec::new(),
        _ => vec![initial_prompt.to_string()],
    }
}

/// Validates `request` and computes the worktree path (`../<repo>-wt/issue-<n>`), branch (`cb/<n>-<slug>`),
/// and native CLI launch invocation.
pub fn plan_worktree_dispatch(request: &DispatchRequest) -> Result<DispatchPlan, CoreError> {
    let trimmed_root = request.repo_root.trim().trim_end_matches('/');
    if trimmed_root.is_empty() || trimmed_root.contains('\0') {
        return Err(CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: "repository checkout path cannot be empty or contain NUL".to_string(),
        });
    }
    if request.ticket.number == 0 {
        return Err(CoreError::InvalidDispatchRequest {
            field: "issue_number".to_string(),
            message: "issue number must be positive".to_string(),
        });
    }
    let trimmed_agent = request.agent_command.trim();
    if !is_valid_agent_command(trimmed_agent) {
        return Err(CoreError::InvalidDispatchRequest {
            field: "agent_command".to_string(),
            message: "agent command must be a single command name or path without whitespace"
                .to_string(),
        });
    }
    let trimmed_host = request.host_id.as_str().trim();
    if !is_valid_host_alias(trimmed_host) {
        return Err(CoreError::InvalidDispatchRequest {
            field: "host_id".to_string(),
            message: "host must be non-empty, contain no whitespace, and not start with `-`"
                .to_string(),
        });
    }

    let root_path = Path::new(trimmed_root);
    let repo_dir_name = root_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: format!("cannot derive repository folder name from `{trimmed_root}`"),
        })?;
    let parent_dir = root_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: format!("repository path `{trimmed_root}` must have a parent directory"),
        })?;

    let worktree_parent_dir = parent_dir.join(format!("{repo_dir_name}-wt"));
    let worktree_path = worktree_parent_dir.join(format!("issue-{}", request.ticket.number));
    let slug = slugify_issue_title(&request.ticket.title);
    let branch_name = format!("cb/{}-{slug}", request.ticket.number);

    let single_line_title: String = request
        .ticket
        .title
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let initial_prompt = format!("Work on {} — {single_line_title}", request.ticket.url);
    let agent_args = build_agent_invocation(trimmed_agent, &initial_prompt);

    let raw_session_title = format!("#{} {}", request.ticket.number, request.ticket.title.trim());
    let session_title = truncate_display_title(&raw_session_title, MAX_DISPATCH_SESSION_TITLE_LEN);
    let buddy_note = raw_session_title;

    Ok(DispatchPlan {
        ticket_id: request.ticket.id.clone(),
        repository: request.ticket.repository.clone(),
        issue_number: request.ticket.number,
        repo_root: trimmed_root.to_string(),
        worktree_parent_dir: worktree_parent_dir.to_string_lossy().into_owned(),
        worktree_path: worktree_path.to_string_lossy().into_owned(),
        branch_name,
        host_id: HostId::new(trimmed_host),
        agent_command: trimmed_agent.to_string(),
        agent_args,
        session_title,
        buddy_note,
    })
}

/// Truncates `title` to at most `max_chars` Unicode scalar values, appending `'…'` when shortened.
fn truncate_display_title(title: &str, max_chars: usize) -> String {
    let char_count = title.chars().count();
    if char_count <= max_chars {
        return title.to_string();
    }
    // Clamp prefix length to 0 if max_chars is 0 so ellipsis rendering never underflows.
    let prefix: String = title.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Internal mutex-guarded state for `SimTicketSource`.
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Default)]
struct SimTicketState {
    tickets: Vec<TicketRecord>,
    claimed: Vec<(RepoSlug, u64)>,
    comments: Vec<(RepoSlug, u64, String)>,
    fail_next: Option<(String, String)>,
}

/// In-memory `TicketSource` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Default)]
pub struct SimTicketSource {
    state: Mutex<SimTicketState>,
}

#[cfg(any(test, feature = "sim"))]
impl SimTicketSource {
    /// Creates an empty in-memory simulated Ticket source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds or replaces a Ticket record in the simulated store.
    pub fn seed_ticket(&self, record: TicketRecord) -> Result<(), CoreError> {
        let mut guard = self.lock_state()?;
        if let Some(existing) = guard.tickets.iter_mut().find(|candidate| {
            candidate.repository == record.repository && candidate.number == record.number
        }) {
            *existing = record;
        } else {
            guard.tickets.push(record);
        }
        Ok(())
    }

    /// Injects a failure on the next `TicketSource` call.
    pub fn fail_next_call(
        &self,
        context: impl Into<String>,
        message: impl Into<String>,
    ) -> Result<(), CoreError> {
        let mut guard = self.lock_state()?;
        guard.fail_next = Some((context.into(), message.into()));
        Ok(())
    }

    /// Returns all `(repo, number)` pairs recorded by `claim`.
    pub fn claimed_tickets(&self) -> Result<Vec<(RepoSlug, u64)>, CoreError> {
        Ok(self.lock_state()?.claimed.clone())
    }

    /// Returns all `(repo, number, body)` tuples recorded by `comment`.
    pub fn recorded_comments(&self) -> Result<Vec<(RepoSlug, u64, String)>, CoreError> {
        Ok(self.lock_state()?.comments.clone())
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, SimTicketState>, CoreError> {
        self.state
            .lock()
            .map_err(|_| CoreError::backend("sim ticket source", "mutex poisoned"))
    }
}

#[cfg(any(test, feature = "sim"))]
impl TicketSource for SimTicketSource {
    fn list_open<'a>(&'a self, repo: &'a RepoSlug) -> TicketFuture<'a, Vec<TicketRecord>> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            Ok(guard
                .tickets
                .iter()
                .filter(|ticket| ticket.is_open && &ticket.repository == repo)
                .cloned()
                .collect())
        })
    }

    fn get<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
    ) -> TicketFuture<'a, Option<TicketRecord>> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            Ok(guard
                .tickets
                .iter()
                .find(|ticket| &ticket.repository == repo && ticket.number == number)
                .cloned())
        })
    }

    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard.claimed.push((repo.clone(), number));
            Ok(())
        })
    }

    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard
                .comments
                .push((repo.clone(), number, body.to_string()));
            Ok(())
        })
    }
}
