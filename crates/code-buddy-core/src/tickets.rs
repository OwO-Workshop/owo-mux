use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
#[cfg(any(test, feature = "sim"))]
use std::sync::Mutex;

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

/// Validated `owner/repo` GitHub repository slug.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoSlug {
    owner: String,
    name: String,
}

impl RepoSlug {
    /// Validates and parses an `owner/repo` repository slug, rejecting traversal or malformed input.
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
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }

    /// Returns the repository owner segment.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Returns the repository name segment.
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
}

impl fmt::Display for RepoSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

fn is_valid_slug_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    segment
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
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

/// Filter controlling whether the Tickets Panel shows only the active Session's repo or all watched repos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TicketFilter {
    CurrentRepo,
    #[default]
    AllWatchedRepos,
}

/// A Ticket classified into a Tickets Panel section alongside any linked live Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedTicket {
    pub record: TicketRecord,
    pub state: TicketState,
    pub linked_session_id: Option<SessionId>,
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

        if let Some(&session_id) = linked_sessions.get(&record.id) {
            grouped.active.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Active,
                linked_session_id: Some(session_id),
            });
            continue;
        }

        let open_in_repo = open_numbers_by_repo.get(&record.repository);
        let has_open_fallback_blocker = record.blocked_by_numbers.iter().any(|blocker_number| {
            open_in_repo.is_some_and(|open_set| open_set.contains(blocker_number))
        });

        if record.open_blocker_count > 0 || has_open_fallback_blocker {
            grouped.blocked.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Blocked,
                linked_session_id: None,
            });
        } else {
            grouped.frontier.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Frontier,
                linked_session_id: None,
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

    grouped
}

/// Parses fallback `Blocked by: #12, #15` lines from an issue body when native dependencies are unavailable.
pub fn extract_fallback_blockers(body: &str) -> Vec<u64> {
    let mut blockers = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("blocked by:") else {
            continue;
        };
        let mut cursor = rest;
        while let Some(hash_index) = cursor.find('#') {
            let after_hash = &cursor[hash_index + 1..];
            let digits_len = after_hash.bytes().take_while(u8::is_ascii_digit).count();
            if digits_len > 0
                && let Ok(number) = after_hash[..digits_len].parse::<u64>()
                && number > 0
                && !blockers.contains(&number)
            {
                blockers.push(number);
            }
            cursor = &after_hash[digits_len..];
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
/// Supports `[tickets]`, `[dispatch]`, and `[repos]` tables (as well as top-level fallbacks for
/// `watched_repos`, `default_host`, and `default_agent`), single- and multi-line string arrays,
/// `#` comments, and quoted keys.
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

        let Some((raw_key, raw_value_first_line)) = split_toml_key_value(stripped) else {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: "expected `key = value` entry".to_string(),
            });
        };

        let key = parse_toml_key(raw_key, line_number)?;
        let mut combined_value = raw_value_first_line.trim().to_string();

        // Accumulate multi-line arrays until the closing `]` outside string literals.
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
            if trimmed.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!("default_host cannot be empty at line {line_number}"),
                });
            }
            config.default_host = HostId::new(trimmed);
        }
        ("" | "dispatch", "default_agent") => {
            let agent = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = agent.trim();
            if trimmed.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!("default_agent cannot be empty at line {line_number}"),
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
            if trimmed.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!("repo path cannot be empty at line {line_number}"),
                });
            }
            config.repo_paths.insert(slug, trimmed.to_string());
        }
        _ => {
            // Preserve forward compatibility with unrelated sections (such as [hosts] or [mcp]).
        }
    }

    Ok(())
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for (index, &byte) in bytes.iter().enumerate() {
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
            b'#' => return &line[..index],
            _ => {}
        }
    }
    line
}

fn split_toml_key_value(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for (index, &byte) in bytes.iter().enumerate() {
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
            b'=' => return Some((line[..index].trim(), line[index + 1..].trim())),
            _ => {}
        }
    }
    None
}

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
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        Ok(trimmed.to_string())
    } else {
        Err(CoreError::InvalidConfig {
            key: trimmed.to_string(),
            message: format!("invalid bare key at line {line_number}"),
        })
    }
}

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
            b'[' => depth = depth.saturating_add(1),
            b']' => {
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
    pub setup_script_relative_path: String,
    pub host_id: HostId,
    pub agent_command: String,
    pub agent_args: Vec<String>,
    pub session_title: String,
    pub initial_prompt: String,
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
/// optional `.code-buddy/setup.sh` hook, and native CLI launch invocation.
pub fn plan_worktree_dispatch(request: &DispatchRequest) -> Result<DispatchPlan, CoreError> {
    let trimmed_root = request.repo_root.trim().trim_end_matches('/');
    if trimmed_root.is_empty() {
        return Err(CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: "repository checkout path cannot be empty".to_string(),
        });
    }
    if request.ticket.number == 0 {
        return Err(CoreError::InvalidDispatchRequest {
            field: "issue_number".to_string(),
            message: "issue number must be positive".to_string(),
        });
    }
    let trimmed_agent = request.agent_command.trim();
    if trimmed_agent.is_empty() {
        return Err(CoreError::InvalidDispatchRequest {
            field: "agent_command".to_string(),
            message: "agent command cannot be empty".to_string(),
        });
    }
    if request.host_id.as_str().trim().is_empty() {
        return Err(CoreError::InvalidDispatchRequest {
            field: "host_id".to_string(),
            message: "host cannot be empty".to_string(),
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
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: format!("repository path `{trimmed_root}` must have a parent directory"),
        })?;

    let wt_parent = parent_dir.join(format!("{repo_dir_name}-wt"));
    let wt_path = wt_parent.join(format!("issue-{}", request.ticket.number));
    let slug = slugify_issue_title(&request.ticket.title);
    let branch_name = format!("cb/{}-{slug}", request.ticket.number);

    let initial_prompt = format!(
        "Work on {} — {}",
        request.ticket.url,
        request.ticket.title.trim()
    );
    let agent_args = build_agent_invocation(trimmed_agent, &initial_prompt);

    let raw_session_title = format!("#{} {}", request.ticket.number, request.ticket.title.trim());
    let session_title = truncate_display_title(&raw_session_title, MAX_DISPATCH_SESSION_TITLE_LEN);
    let buddy_note = raw_session_title;

    Ok(DispatchPlan {
        ticket_id: request.ticket.id.clone(),
        repository: request.ticket.repository.clone(),
        issue_number: request.ticket.number,
        repo_root: trimmed_root.to_string(),
        worktree_parent_dir: wt_parent.to_string_lossy().into_owned(),
        worktree_path: wt_path.to_string_lossy().into_owned(),
        branch_name,
        setup_script_relative_path: WORKTREE_SETUP_HOOK_RELATIVE_PATH.to_string(),
        host_id: request.host_id.clone(),
        agent_command: trimmed_agent.to_string(),
        agent_args,
        session_title,
        initial_prompt,
        buddy_note,
    })
}

fn truncate_display_title(title: &str, max_chars: usize) -> String {
    let char_count = title.chars().count();
    if char_count <= max_chars {
        return title.to_string();
    }
    let prefix: String = title.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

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
    pub fn seed_ticket(&self, record: TicketRecord) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(existing) = guard.tickets.iter_mut().find(|candidate| {
                candidate.repository == record.repository && candidate.number == record.number
            }) {
                *existing = record;
            } else {
                guard.tickets.push(record);
            }
        }
    }

    /// Injects a failure on the next `TicketSource` call.
    pub fn fail_next_call(&self, context: impl Into<String>, message: impl Into<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_next = Some((context.into(), message.into()));
        }
    }

    /// Returns all `(repo, number)` pairs recorded by `claim`.
    pub fn claimed_tickets(&self) -> Vec<(RepoSlug, u64)> {
        self.state
            .lock()
            .map(|guard| guard.claimed.clone())
            .unwrap_or_default()
    }

    /// Returns all `(repo, number, body)` tuples recorded by `comment`.
    pub fn recorded_comments(&self) -> Vec<(RepoSlug, u64, String)> {
        self.state
            .lock()
            .map(|guard| guard.comments.clone())
            .unwrap_or_default()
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
        let result = self.lock_state().and_then(|mut guard| {
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            let open = guard
                .tickets
                .iter()
                .filter(|ticket| ticket.is_open && &ticket.repository == repo)
                .cloned()
                .collect();
            Ok(open)
        });
        Box::pin(async move { result })
    }

    fn get<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
    ) -> TicketFuture<'a, Option<TicketRecord>> {
        let result = self.lock_state().and_then(|mut guard| {
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            let found = guard
                .tickets
                .iter()
                .find(|ticket| &ticket.repository == repo && ticket.number == number)
                .cloned();
            Ok(found)
        });
        Box::pin(async move { result })
    }

    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()> {
        let result = self.lock_state().and_then(|mut guard| {
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard.claimed.push((repo.clone(), number));
            Ok(())
        });
        Box::pin(async move { result })
    }

    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()> {
        let result = self.lock_state().and_then(|mut guard| {
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard
                .comments
                .push((repo.clone(), number, body.to_string()));
            Ok(())
        });
        Box::pin(async move { result })
    }
}
