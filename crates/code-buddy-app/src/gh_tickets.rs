use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use code_buddy_core::{
    CoreError, RepoSlug, TicketFuture, TicketRecord, TicketSource, TicketsConfig,
    default_config_path, extract_fallback_blockers, extract_fallback_parent, parse_tickets_config,
};

use crate::macos_qos::{ScopedThreadQos, ThreadQosClass};

/// Maximum JSON nesting depth allowed while parsing `gh` output so untrusted payloads cannot overflow the stack.
const MAX_JSON_DEPTH: usize = 64;

/// Maximum issues requested per page from the GitHub REST API.
const GH_ISSUES_PER_PAGE: usize = 100;

/// Fallback installation paths checked when the macOS desktop app runs without login-shell `$PATH`.
const FALLBACK_GH_PATHS: [&str; 2] = ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"];

/// Captured exit status and streams from a `gh` CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit code returned by the child process, or `None` if terminated by a signal (PROG-055).
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    fn is_success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// Transport seam behind `GhTicketSource` (PROG-043) so unit tests exercise the real parser and CLI arg builder.
pub trait GhCommandRunner: Send + Sync {
    /// Executes `gh` with `args` and optional `stdin`, returning captured output or a launch error.
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<CommandOutput, CoreError>;
}

/// Real `gh` CLI runner using the locally authenticated GitHub CLI keyring session.
#[derive(Debug, Clone)]
pub struct SystemGhRunner {
    binary_path: String,
}

impl Default for SystemGhRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemGhRunner {
    /// Resolves the `gh` binary across `$PATH`, `~/.local/bin/gh`, and Homebrew locations.
    pub fn new() -> Self {
        Self {
            binary_path: resolve_gh_binary(),
        }
    }
}

impl GhCommandRunner for SystemGhRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<CommandOutput, CoreError> {
        let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
        let mut command = Command::new(&self.binary_path);
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if stdin.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }

        let mut child = command.spawn().map_err(|err| {
            CoreError::backend(
                format!("spawn `{}`", self.binary_path),
                format!("failed to invoke gh CLI: {err}"),
            )
        })?;

        let mut write_error: Option<std::io::Error> = None;
        if let Some(body) = stdin
            && let Some(mut child_stdin) = child.stdin.take()
            && let Err(err) = child_stdin.write_all(body.as_bytes())
            && err.kind() != ErrorKind::BrokenPipe
        {
            write_error = Some(err);
        }

        // Always wait on the child process so zombies never leak and real `gh` stderr is preserved.
        let output = child
            .wait_with_output()
            .map_err(|err| CoreError::backend("wait for gh CLI", err.to_string()))?;

        if let Some(err) = write_error
            && output.status.success()
        {
            return Err(CoreError::backend("write gh stdin", err.to_string()));
        }

        Ok(CommandOutput {
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn resolve_gh_binary() -> String {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("gh");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local_bin = PathBuf::from(home).join(".local/bin/gh");
        if local_bin.is_file() {
            return local_bin.to_string_lossy().into_owned();
        }
    }
    for fallback in FALLBACK_GH_PATHS {
        if Path::new(fallback).is_file() {
            return fallback.to_string();
        }
    }
    "gh".to_string()
}

/// `TicketSource` adapter backed by the locally authenticated `gh` CLI (ADR-0003).
///
/// Blocking subprocess execution is intended to be awaited inside a background executor thread pool.
pub struct GhTicketSource<R: GhCommandRunner = SystemGhRunner> {
    runner: R,
}

impl Default for GhTicketSource<SystemGhRunner> {
    fn default() -> Self {
        Self::new()
    }
}

impl GhTicketSource<SystemGhRunner> {
    /// Creates a `GhTicketSource` backed by the system `gh` CLI binary.
    pub fn new() -> Self {
        Self {
            runner: SystemGhRunner::new(),
        }
    }
}

impl<R: GhCommandRunner> GhTicketSource<R> {
    /// Creates a `GhTicketSource` with an injected `GhCommandRunner` seam.
    pub fn with_runner(runner: R) -> Self {
        Self { runner }
    }

    /// Returns a reference to the underlying command runner.
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn run_list_open(&self, repo: &RepoSlug) -> Result<Vec<TicketRecord>, CoreError> {
        let endpoint = format!("repos/{repo}/issues?state=open&per_page={GH_ISSUES_PER_PAGE}");
        let args = vec![
            "api".to_string(),
            "--paginate".to_string(),
            "--slurp".to_string(),
            endpoint,
        ];
        let output = self.runner.run(&args, None)?;
        if !output.is_success() {
            return Err(CoreError::backend(
                format!("gh list_open {repo}"),
                non_empty_error(&output),
            ));
        }
        parse_gh_issues_json(repo, &output.stdout)
    }

    fn run_get(&self, repo: &RepoSlug, number: u64) -> Result<Option<TicketRecord>, CoreError> {
        if number == 0 {
            return Err(CoreError::InvalidDispatchRequest {
                field: "issue_number".to_string(),
                message: "issue number must be positive".to_string(),
            });
        }
        let endpoint = format!("repos/{repo}/issues/{number}");
        let args = vec!["api".to_string(), endpoint];
        let output = self.runner.run(&args, None)?;
        if !output.is_success() {
            if is_not_found_stderr(&output.stderr) {
                return Ok(None);
            }
            return Err(CoreError::backend(
                format!("gh get {repo}#{number}"),
                non_empty_error(&output),
            ));
        }
        parse_gh_issue_json(repo, &output.stdout)
    }

    fn run_claim(&self, repo: &RepoSlug, number: u64) -> Result<(), CoreError> {
        if number == 0 {
            return Err(CoreError::InvalidDispatchRequest {
                field: "issue_number".to_string(),
                message: "issue number must be positive".to_string(),
            });
        }
        let args = vec![
            "issue".to_string(),
            "edit".to_string(),
            number.to_string(),
            "--repo".to_string(),
            repo.full_name(),
            "--add-assignee".to_string(),
            "@me".to_string(),
        ];
        let output = self.runner.run(&args, None)?;
        if !output.is_success() {
            return Err(CoreError::backend(
                format!("gh claim {repo}#{number}"),
                non_empty_error(&output),
            ));
        }
        Ok(())
    }

    fn run_comment(&self, repo: &RepoSlug, number: u64, body: &str) -> Result<(), CoreError> {
        if number == 0 {
            return Err(CoreError::InvalidDispatchRequest {
                field: "issue_number".to_string(),
                message: "issue number must be positive".to_string(),
            });
        }
        if body.trim().is_empty() {
            return Err(CoreError::InvalidDispatchRequest {
                field: "comment_body".to_string(),
                message: "comment body cannot be empty".to_string(),
            });
        }
        let args = vec![
            "issue".to_string(),
            "comment".to_string(),
            number.to_string(),
            "--repo".to_string(),
            repo.full_name(),
            "--body-file".to_string(),
            "-".to_string(),
        ];
        let output = self.runner.run(&args, Some(body))?;
        if !output.is_success() {
            return Err(CoreError::backend(
                format!("gh comment {repo}#{number}"),
                non_empty_error(&output),
            ));
        }
        Ok(())
    }
}

impl<R: GhCommandRunner> TicketSource for GhTicketSource<R> {
    fn list_open<'a>(&'a self, repo: &'a RepoSlug) -> TicketFuture<'a, Vec<TicketRecord>> {
        Box::pin(async move { self.run_list_open(repo) })
    }

    fn get<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
    ) -> TicketFuture<'a, Option<TicketRecord>> {
        Box::pin(async move { self.run_get(repo, number) })
    }

    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()> {
        Box::pin(async move { self.run_claim(repo, number) })
    }

    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()> {
        Box::pin(async move { self.run_comment(repo, number, body) })
    }
}

fn non_empty_error(output: &CommandOutput) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = output.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    match output.exit_code {
        Some(code) => format!("gh exited with code {code}"),
        None => "gh terminated by signal".to_string(),
    }
}

/// Matches explicit GitHub CLI HTTP 404 markers without false-matching issue `#404` URLs in other errors.
fn is_not_found_stderr(stderr: &str) -> bool {
    stderr.contains("HTTP 404") || stderr.contains("404 Not Found")
}

/// Loads `~/.config/code-buddy/config.toml`, returning default settings if the file does not exist (PROG-074).
pub fn load_tickets_config() -> Result<TicketsConfig, CoreError> {
    let Some(home) = std::env::var_os("HOME") else {
        return Ok(TicketsConfig::default());
    };
    let path = default_config_path(Path::new(&home));
    load_tickets_config_from_path(&path)
}

/// Loads a `TicketsConfig` from `path`, returning defaults on `NotFound` and errors on malformed TOML.
pub fn load_tickets_config_from_path(path: &Path) -> Result<TicketsConfig, CoreError> {
    let mut config = match fs::read_to_string(path) {
        Ok(contents) => parse_tickets_config(&contents)?,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(TicketsConfig::default()),
        Err(err) => {
            return Err(CoreError::InvalidConfig {
                key: path.to_string_lossy().into_owned(),
                message: err.to_string(),
            });
        }
    };

    if let Some(home) = std::env::var_os("HOME") {
        let home_str = home.to_string_lossy();
        for configured_path in config.repo_paths.values_mut() {
            if let Some(stripped) = configured_path.strip_prefix("~/") {
                *configured_path = format!("{home_str}/{stripped}");
            }
        }
    }

    Ok(config)
}

/// Parses a `gh api` open-issues JSON response (single array or `--paginate --slurp` nested page arrays).
///
/// Pull requests included by GitHub's `/issues` endpoint are filtered out automatically, and
/// duplicate issue numbers across offset pages are deduplicated.
pub fn parse_gh_issues_json(
    repo: &RepoSlug,
    json_source: &str,
) -> Result<Vec<TicketRecord>, CoreError> {
    let trimmed = json_source.trim();
    if trimmed.is_empty() {
        return Err(CoreError::backend(
            "parse gh issues JSON",
            "empty JSON response from gh CLI",
        ));
    }

    let root = parse_json(trimmed)?;
    let JsonValue::Array(items) = root else {
        return Err(CoreError::backend(
            "parse gh issues JSON",
            "expected top-level JSON array",
        ));
    };

    let mut records = Vec::new();
    let mut seen_numbers = HashSet::new();
    for item in items {
        match item {
            JsonValue::Array(page) => {
                for issue_value in page {
                    if let Some(record) = convert_issue_value(repo, &issue_value)?
                        && seen_numbers.insert(record.number)
                    {
                        records.push(record);
                    }
                }
            }
            JsonValue::Object(_) => {
                if let Some(record) = convert_issue_value(repo, &item)?
                    && seen_numbers.insert(record.number)
                {
                    records.push(record);
                }
            }
            _ => {
                return Err(CoreError::backend(
                    "parse gh issues JSON",
                    "expected issue object or paginated page array",
                ));
            }
        }
    }

    Ok(records)
}

/// Parses a single `gh api repos/<owner>/<repo>/issues/<n>` JSON object, returning `Ok(None)` for pull requests.
pub fn parse_gh_issue_json(
    repo: &RepoSlug,
    json_source: &str,
) -> Result<Option<TicketRecord>, CoreError> {
    let value = parse_json(json_source.trim())?;
    convert_issue_value(repo, &value)
}

fn convert_issue_value(
    repo: &RepoSlug,
    value: &JsonValue,
) -> Result<Option<TicketRecord>, CoreError> {
    let JsonValue::Object(map) = value else {
        return Err(CoreError::backend(
            "parse gh issue",
            "expected JSON object for issue entry",
        ));
    };

    // GitHub's `/issues` endpoint also returns pull requests carrying a non-null `pull_request` object.
    if map
        .get("pull_request")
        .is_some_and(|pr| !matches!(pr, JsonValue::Null))
    {
        return Ok(None);
    }

    let number = map
        .get("number")
        .and_then(JsonValue::as_u64)
        .filter(|&num| num > 0)
        .ok_or_else(|| CoreError::backend("parse gh issue", "missing positive integer `number`"))?;

    let title = map
        .get("title")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| CoreError::backend("parse gh issue", "missing string `title`"))?
        .to_string();

    let url = map
        .get("html_url")
        .and_then(JsonValue::as_str)
        .or_else(|| map.get("url").and_then(JsonValue::as_str))
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("https://github.com/{repo}/issues/{number}"));

    let body = map
        .get("body")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();

    let is_open = map
        .get("state")
        .and_then(JsonValue::as_str)
        .is_none_or(|state| state.eq_ignore_ascii_case("open"));

    let labels = map
        .get("labels")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| match entry {
                    JsonValue::Object(obj) => obj
                        .get("name")
                        .and_then(JsonValue::as_str)
                        .map(ToString::to_string),
                    JsonValue::String(name) => Some(name.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let assignees = map
        .get("assignees")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| match entry {
                    JsonValue::Object(obj) => obj
                        .get("login")
                        .and_then(JsonValue::as_str)
                        .map(ToString::to_string),
                    JsonValue::String(login) => Some(login.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let parent_number = map
        .get("parent_issue_url")
        .and_then(JsonValue::as_str)
        .and_then(parse_trailing_issue_number)
        .or_else(|| extract_fallback_parent(&body));

    let (sub_issue_total, sub_issue_completed) = map
        .get("sub_issues_summary")
        .and_then(JsonValue::as_object)
        .map(|summary| {
            let total = summary
                .get("total")
                .and_then(JsonValue::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0);
            let completed = summary
                .get("completed")
                .and_then(JsonValue::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0);
            (total, completed)
        })
        .unwrap_or((0, 0));

    let open_blocker_count = map
        .get("issue_dependencies_summary")
        .and_then(JsonValue::as_object)
        .and_then(|summary| summary.get("blocked_by"))
        .and_then(JsonValue::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0);

    let blocked_by_numbers = extract_fallback_blockers(&body);

    let updated_at = map
        .get("updated_at")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    let author = map
        .get("user")
        .and_then(|entry| match entry {
            JsonValue::Object(obj) => obj.get("login").and_then(JsonValue::as_str),
            JsonValue::String(login) => Some(login.as_str()),
            _ => None,
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    let comment_count = map
        .get("comments")
        .and_then(JsonValue::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0);

    Ok(Some(TicketRecord {
        id: repo.ticket_id(number),
        repository: repo.clone(),
        number,
        title,
        url,
        body,
        labels,
        assignees,
        is_open,
        parent_number,
        sub_issue_total,
        sub_issue_completed,
        open_blocker_count,
        blocked_by_numbers,
        updated_at,
        author,
        comment_count,
    }))
}

fn parse_trailing_issue_number(url: &str) -> Option<u64> {
    let segment = url.trim_end_matches('/').rsplit('/').next()?;
    segment.parse::<u64>().ok().filter(|&n| n > 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(Option<u64>),
    String(String),
    Array(Vec<JsonValue>),
    Object(HashMap<String, JsonValue>),
}

impl JsonValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(exact_u64) => *exact_u64,
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&HashMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

// shortcut: self-contained RFC 8259 parser keeps Cargo.toml/Cargo.lock untouched across parallel branches.
fn parse_json(input: &str) -> Result<JsonValue, CoreError> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let value = parser.parse_value(0)?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error("unexpected trailing data after JSON value"));
    }
    Ok(value)
}

impl<'a> JsonParser<'a> {
    fn error(&self, message: impl Into<String>) -> CoreError {
        CoreError::backend(
            "parse gh JSON",
            format!("{} at byte {}", message.into(), self.pos),
        )
    }

    fn skip_whitespace(&mut self) {
        while let Some(&byte) = self.bytes.get(self.pos) {
            if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, CoreError> {
        if depth > MAX_JSON_DEPTH {
            return Err(self.error("JSON nesting depth exceeded"));
        }
        self.skip_whitespace();
        let Some(byte) = self.peek() else {
            return Err(self.error("unexpected end of JSON input"));
        };
        match byte {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.consume_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.consume_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.consume_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(self.error(format!("unexpected byte 0x{other:02X}"))),
        }
    }

    fn consume_literal(
        &mut self,
        expected: &[u8],
        value: JsonValue,
    ) -> Result<JsonValue, CoreError> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(self.error("invalid JSON literal"))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, CoreError> {
        self.pos += 1;
        self.skip_whitespace();
        let mut map = HashMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }

        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected string object key"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(self.error("expected `:` after object key"));
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(self.error("expected `,` or `}` in object")),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, CoreError> {
        self.pos += 1;
        self.skip_whitespace();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            let value = self.parse_value(depth)?;
            items.push(value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.error("expected `,` or `]` in array")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, CoreError> {
        if self.peek() != Some(b'"') {
            return Err(self.error("expected opening `\"`"));
        }
        self.pos += 1;
        let mut output = String::new();

        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(output);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&escaped) = self.bytes.get(self.pos) else {
                        return Err(self.error("unterminated escape sequence"));
                    };
                    self.pos += 1;
                    match escaped {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'b' => output.push('\u{0008}'),
                        b'f' => output.push('\u{000C}'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        b'u' => {
                            let code_unit = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code_unit) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err(self.error("missing low surrogate escape"));
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.error("invalid low surrogate code unit"));
                                }
                                let scalar = 0x10000
                                    + (((u32::from(code_unit) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(scalar)
                                    .ok_or_else(|| self.error("invalid Unicode scalar"))?;
                                output.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                                return Err(self.error("unexpected lone low surrogate"));
                            } else {
                                let ch = char::from_u32(u32::from(code_unit))
                                    .ok_or_else(|| self.error("invalid Unicode escape"))?;
                                output.push(ch);
                            }
                        }
                        _ => return Err(self.error("invalid string escape character")),
                    }
                }
                0x00..=0x1F => return Err(self.error("unescaped control character in string")),
                _ => {
                    let start = self.pos;
                    while let Some(&next_byte) = self.bytes.get(self.pos) {
                        if next_byte == b'"' || next_byte == b'\\' || next_byte < 0x20 {
                            break;
                        }
                        self.pos += 1;
                    }
                    let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| self.error("invalid UTF-8 inside JSON string"))?;
                    output.push_str(slice);
                }
            }
        }

        Err(self.error("unterminated JSON string"))
    }

    fn parse_hex4(&mut self) -> Result<u16, CoreError> {
        let Some(hex_bytes) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(self.error("truncated \\uXXXX escape"));
        };
        if !hex_bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err(self.error("invalid hex digits in \\uXXXX escape"));
        }
        let hex_str =
            std::str::from_utf8(hex_bytes).map_err(|_| self.error("non-UTF-8 hex escape"))?;
        let value = u16::from_str_radix(hex_str, 16)
            .map_err(|_| self.error("invalid hex digits in \\uXXXX escape"))?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<JsonValue, CoreError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        if self.peek() == Some(b'0') {
            self.pos += 1;
            if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(self.error("leading zeros are not allowed in JSON numbers"));
            }
        } else {
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if self.pos == digits_start {
            return Err(self.error("expected digit in JSON number"));
        }
        let mut is_integer = true;
        if self.peek() == Some(b'.') {
            is_integer = false;
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == frac_start {
                return Err(self.error("expected fractional digit in JSON number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_integer = false;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(byte) = self.peek() {
                if byte.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == exp_start {
                return Err(self.error("expected exponent digit in JSON number"));
            }
        }

        let number_str = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.error("invalid UTF-8 in number"))?;
        let float_val = number_str
            .parse::<f64>()
            .map_err(|_| self.error("invalid floating-point JSON number"))?;
        if !float_val.is_finite() {
            return Err(self.error("non-finite JSON number"));
        }
        let exact_u64 = if is_integer && !number_str.starts_with('-') {
            number_str.parse::<u64>().ok()
        } else {
            None
        };
        Ok(JsonValue::Number(exact_u64))
    }
}
