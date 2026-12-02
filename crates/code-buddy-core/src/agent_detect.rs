use crate::buddies::BuddyError;
use crate::icon_packs::normalize_identifier;

/// Number of animation frames per pose for every built-in Pack 3 `"Agent (Auto)"` icon.
pub const AGENT_BUDDY_FRAME_COUNT: usize = 8;

/// Interactive shell executable basenames treated as an idle prompt by Signal 0 (`RULE-027`).
pub const INTERACTIVE_SHELL_COMMANDS: [&str; 4] = ["zsh", "bash", "fish", "sh"];

/// Live coding agent detected for a Session via multi-signal classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetectedAgentKind {
    /// Anthropic Claude Code CLI session.
    ClaudeCode,
    /// Google Gemini CLI or Antigravity (`agy`) session.
    GeminiAntigravity,
    /// OpenAI Codex CLI session.
    Codex,
    /// Plain interactive shell or unrecognized non-agent foreground process.
    #[default]
    Shell,
}

impl DetectedAgentKind {
    /// Ordered roster of all 4 Pack 3 `"Agent (Auto)"` icons.
    pub const ALL: [Self; 4] = [
        Self::ClaudeCode,
        Self::GeminiAntigravity,
        Self::Codex,
        Self::Shell,
    ];

    /// Zero-based index matching `DetectedAgentKind::ALL`.
    pub const fn index(self) -> usize {
        match self {
            Self::ClaudeCode => 0,
            Self::GeminiAntigravity => 1,
            Self::Codex => 2,
            Self::Shell => 3,
        }
    }

    /// Number of deterministic animation frames per pose for this icon.
    pub const fn frame_count(self) -> usize {
        let _ = self;
        AGENT_BUDDY_FRAME_COUNT
    }

    /// Canonical snake_case identifier used in `"agent:<slug>"` wire IDs and MCP `detected_agent` fields.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::GeminiAntigravity => "gemini_antigravity",
            Self::Codex => "codex",
            Self::Shell => "shell",
        }
    }

    /// Concise human-readable display label rendered in the Buddy Character Picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude",
            Self::GeminiAntigravity => "Gemini",
            Self::Codex => "Codex",
            Self::Shell => "Shell",
        }
    }

    /// Parses a case-insensitive agent slug, short alias, or display label.
    ///
    /// Returns `Err(BuddyError::UnknownIconId)` when `raw` does not match any `DetectedAgentKind`.
    pub fn parse(raw: &str) -> Result<Self, BuddyError> {
        let normalized = normalize_identifier(raw);
        match normalized.as_str() {
            "claudecode" | "claude" => Ok(Self::ClaudeCode),
            "geminiantigravity" | "gemini" | "antigravity" | "agy" => Ok(Self::GeminiAntigravity),
            "codex" | "openai" => Ok(Self::Codex),
            "shell" | "terminal" | "terminalbuddy" => Ok(Self::Shell),
            _ => Err(BuddyError::UnknownIconId(raw.trim().to_string())),
        }
    }
}

/// Classification outcome for Signal 1 OS / `tmux` foreground command inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandClassification {
    /// Confidently matched a known coding agent executable.
    Agent(DetectedAgentKind),
    /// Matched an interactive login shell (`zsh`, `bash`, `fish`, `sh`), triggering Signal 0 reset.
    IdleShell,
    /// Generic runtime (`node`, `bun`, `python*`, versioned macOS binary `2.1.x`) or subcommand (`git`, `cargo`).
    Fallthrough,
}

/// Returns `true` when `command` names an idle interactive shell (`zsh`, `bash`, `fish`, `sh`, with optional path or leading `-`).
pub fn is_idle_shell_command(command: &str) -> bool {
    let normalized = normalize_command_basename(command);
    INTERACTIVE_SHELL_COMMANDS.contains(&normalized.as_str())
}

/// Classifies an OS `proc_name(tcgetpgrp)` or `tmux #{pane_current_command}` string for Signal 1.
///
/// Generic runtimes (`node`, `bun`, `python*`, versioned macOS Claude binaries `2.1.x`) and
/// tool subcommands (`git`, `cargo`) return `CommandClassification::Fallthrough` so title and
/// footer hints remain stable without flickering.
pub fn classify_foreground_command(command: &str) -> CommandClassification {
    let normalized = normalize_command_basename(command);
    if normalized.is_empty() {
        return CommandClassification::Fallthrough;
    }
    if INTERACTIVE_SHELL_COMMANDS.contains(&normalized.as_str()) {
        return CommandClassification::IdleShell;
    }
    if matches!(
        normalized.as_str(),
        "claude" | "claude-code" | "claude_code"
    ) || normalized.starts_with("claude-code-")
    {
        return CommandClassification::Agent(DetectedAgentKind::ClaudeCode);
    }
    if matches!(
        normalized.as_str(),
        "agy" | "agy-cli" | "gemini" | "gemini-cli" | "antigravity"
    ) || normalized.starts_with("gemini-cli-")
        || normalized.starts_with("antigravity-")
    {
        return CommandClassification::Agent(DetectedAgentKind::GeminiAntigravity);
    }
    if normalized == "codex" || normalized.starts_with("codex-") {
        return CommandClassification::Agent(DetectedAgentKind::Codex);
    }
    CommandClassification::Fallthrough
}

/// Classifies a terminal OSC 0/2 title or `tmux #{pane_title}` string for Signal 2.
///
/// Uses path/slug connector-aware boundaries so repo directories (`3-key-claude`,
/// `~/.gemini/config`) and filenames (`CLAUDE.md`) do not trigger false positives.
pub fn classify_title(title: &str) -> Option<DetectedAgentKind> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if contains_isolated_token(&lower, "claude-code")
        || contains_isolated_token(&lower, "claude code")
        || contains_isolated_token(&lower, "claude")
    {
        return Some(DetectedAgentKind::ClaudeCode);
    }
    if contains_isolated_token(&lower, "antigravity")
        || contains_isolated_token(&lower, "gemini-cli")
        || contains_isolated_token(&lower, "gemini cli")
        || contains_isolated_token(&lower, "gemini")
        || contains_isolated_token(&lower, "agy")
    {
        return Some(DetectedAgentKind::GeminiAntigravity);
    }
    if contains_isolated_token(&lower, "openai codex")
        || contains_isolated_token(&lower, "codex-cli")
        || contains_isolated_token(&lower, "codex")
    {
        return Some(DetectedAgentKind::Codex);
    }
    None
}

/// Classifies an already-lowercased TUI statusline footer row (`is_statusline_row == true`) for Signal 3.
pub fn classify_statusline_footer_line(lower: &str) -> Option<DetectedAgentKind> {
    if contains_isolated_token(lower, "claude-code")
        || contains_isolated_token(lower, "claude code")
        || contains_isolated_token(lower, "claude")
        || contains_isolated_token(lower, "opus")
        || contains_isolated_token(lower, "sonnet")
        || contains_isolated_token(lower, "haiku")
        || contains_prefix_token(lower, "claude-opus")
        || contains_prefix_token(lower, "claude-sonnet")
        || contains_prefix_token(lower, "claude-haiku")
        || contains_prefix_token(lower, "claude-3")
        || contains_prefix_token(lower, "claude-4")
    {
        return Some(DetectedAgentKind::ClaudeCode);
    }
    if contains_isolated_token(lower, "antigravity")
        || contains_isolated_token(lower, "gemini")
        || contains_isolated_token(lower, "agy")
        || contains_prefix_token(lower, "gemini-")
    {
        return Some(DetectedAgentKind::GeminiAntigravity);
    }
    if contains_isolated_token(lower, "codex")
        || contains_isolated_token(lower, "openai")
        || contains_isolated_token(lower, "o4-mini")
        || contains_isolated_token(lower, "o3-mini")
        || contains_prefix_token(lower, "codex-")
        || contains_prefix_token(lower, "gpt-")
    {
        return Some(DetectedAgentKind::Codex);
    }
    None
}

/// Stateful per-Session multi-signal coding-agent classifier enforcing Signal 0..4 precedence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionAgentDetector {
    /// True when the Signal 0 idle-shell reset gate is active (`foreground_job_active == false` or `CommandFinished`).
    idle_shell: bool,
    /// Signal 1 cached agent from OS `proc_name` or `tmux #{pane_current_command}`.
    command_agent: Option<DetectedAgentKind>,
    /// Signal 2 cached agent from OSC 0/2 `TitleChanged` or `tmux #{pane_title}`.
    title_agent: Option<DetectedAgentKind>,
    /// Signal 3 cached agent from `is_statusline_row` footer scanning.
    footer_agent: Option<DetectedAgentKind>,
}

impl SessionAgentDetector {
    /// Creates a new detector starting at `DetectedAgentKind::Shell` with no cached hints.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves the effective `DetectedAgentKind` using strict Signal 0 > 1 > 2 > 3 > 4 precedence.
    pub const fn resolve(&self) -> DetectedAgentKind {
        if self.idle_shell {
            return DetectedAgentKind::Shell;
        }
        if let Some(kind) = self.command_agent {
            return kind;
        }
        if let Some(kind) = self.title_agent {
            return kind;
        }
        if let Some(kind) = self.footer_agent {
            return kind;
        }
        DetectedAgentKind::Shell
    }

    /// Returns `true` when any non-`Shell` agent is currently detected.
    pub const fn has_detected_agent(&self) -> bool {
        !matches!(self.resolve(), DetectedAgentKind::Shell)
    }

    /// Signal 0 reset gate: clears all cached hints and marks the Session at an idle shell prompt.
    pub fn on_idle_shell_reset(&mut self) -> DetectedAgentKind {
        self.idle_shell = true;
        self.command_agent = None;
        self.title_agent = None;
        self.footer_agent = None;
        DetectedAgentKind::Shell
    }

    /// Clears stale hints when OSC 133 `CommandExecuted` begins a new command in the shell.
    pub fn on_command_started(&mut self) -> DetectedAgentKind {
        self.idle_shell = false;
        self.command_agent = None;
        self.title_agent = None;
        self.footer_agent = None;
        DetectedAgentKind::Shell
    }

    /// Lifts the idle-shell gate when the user submits Enter so immediate OSC title/footer updates register without waiting for the next liveness poll.
    pub fn on_user_enter(&mut self) -> DetectedAgentKind {
        self.idle_shell = false;
        self.resolve()
    }

    /// Applies Layer 2 `foreground_job_active` liveness (Signal 0 when `false`; preserves cached agent when `true`).
    pub fn on_foreground_liveness(&mut self, foreground_job_active: bool) -> DetectedAgentKind {
        if !foreground_job_active {
            return self.on_idle_shell_reset();
        }
        self.idle_shell = false;
        self.resolve()
    }

    /// Applies Signal 1 OS / `tmux` foreground command inspection.
    pub fn on_foreground_command(&mut self, command: Option<&str>) -> DetectedAgentKind {
        let Some(raw) = command else {
            return self.resolve();
        };
        match classify_foreground_command(raw) {
            CommandClassification::IdleShell => self.on_idle_shell_reset(),
            CommandClassification::Agent(kind) => {
                self.idle_shell = false;
                self.command_agent = Some(kind);
                self.resolve()
            }
            CommandClassification::Fallthrough => self.resolve(),
        }
    }

    /// Applies Signal 2 terminal title (`OSC 0/2` or `tmux #{pane_title}`) while not at an idle shell.
    pub fn on_title(&mut self, title: &str) -> DetectedAgentKind {
        if self.idle_shell {
            return DetectedAgentKind::Shell;
        }
        if let Some(kind) = classify_title(title) {
            self.title_agent = Some(kind);
        }
        self.resolve()
    }

    /// Applies Signal 3 footer statusline agent detection while not at an idle shell.
    pub fn on_footer_agent(&mut self, detected: Option<DetectedAgentKind>) -> DetectedAgentKind {
        if self.idle_shell {
            return DetectedAgentKind::Shell;
        }
        if let Some(kind) = detected {
            self.footer_agent = Some(kind);
        }
        self.resolve()
    }
}

/// Extracts the lowercased executable basename from `command`, stripping paths and leading login-shell `-`.
fn normalize_command_basename(command: &str) -> String {
    let trimmed = command.trim();
    let basename = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let unprefixed = basename.strip_prefix('-').unwrap_or(basename);
    unprefixed.to_ascii_lowercase()
}

/// Returns `true` when `needle` appears in `haystack` bounded on both sides by non-connector bytes.
fn contains_isolated_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = haystack[search_from..].find(needle) {
        let start = search_from + offset;
        let end = start + needle.len();
        search_from = end;
        if is_token_boundary(bytes, start, true) && is_token_boundary(bytes, end, false) {
            return true;
        }
    }
    false
}

/// Returns `true` when `prefix` appears in `haystack` bounded on the left by a non-connector byte.
fn contains_prefix_token(haystack: &str, prefix: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = haystack[search_from..].find(prefix) {
        let start = search_from + offset;
        let end = start + prefix.len();
        search_from = end;
        if is_token_boundary(bytes, start, true) {
            return true;
        }
    }
    false
}

/// Checks whether `index` sits on a left (`is_left == true`) or right boundary clear of identifier/path connectors.
fn is_token_boundary(bytes: &[u8], index: usize, is_left: bool) -> bool {
    if is_left {
        index == 0 || !is_connector_byte(bytes[index - 1])
    } else {
        index >= bytes.len() || !is_connector_byte(bytes[index])
    }
}

/// Returns `true` for bytes that join identifiers, repo slugs, filenames, or filesystem paths.
const fn is_connector_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'/' | b'\\' | b'.')
}
