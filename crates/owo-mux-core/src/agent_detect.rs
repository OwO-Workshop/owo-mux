use crate::buddies::BuddyError;
use crate::icon_packs::normalize_identifier;

/// Number of animation frames per pose for every built-in Pack 2 `"Agent (Auto)"` icon.
pub const AGENT_BUDDY_FRAME_COUNT: usize = 8;

/// Interactive shell executable basenames treated as an idle prompt by Signal 0 (`RULE-027`).
pub const INTERACTIVE_SHELL_COMMANDS: [&str; 4] = ["zsh", "bash", "fish", "sh"];

/// Live coding agent detected for a Session via multi-signal classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetectedAgentKind {
    /// Anthropic Claude Code CLI session.
    ClaudeCode,
    /// Google Antigravity (`agy`) CLI session.
    GeminiAntigravity,
    /// Standalone Google Gemini CLI (`gemini`) session.
    GeminiCli,
    /// OpenAI Codex CLI session.
    Codex,
    /// xAI Grok Build (`grok` / `grok-build`) CLI session.
    Grok,
    /// Moonshot AI Kimi CLI (`kimi` / `kimi-cli`) session.
    Kimi,
    /// Open-source CLI coding agent session (`opencode`, `goose`, `aider`).
    OpenCli,
    /// Plain interactive shell or unrecognized non-agent foreground process.
    #[default]
    Shell,
}

/// Ordered roster of the Big 5 first-class coding harnesses (`claude`, `agy`, `codex`, `grok`, `kimi`).
pub const BIG_FIVE_HARNESSES: [DetectedAgentKind; 5] = [
    DetectedAgentKind::ClaudeCode,
    DetectedAgentKind::GeminiAntigravity,
    DetectedAgentKind::Codex,
    DetectedAgentKind::Grok,
    DetectedAgentKind::Kimi,
];

/// Scroll stickiness behavior when new terminal output arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HarnessScrollBehavior {
    /// Stay pinned to the bottom when already at live output, preserving scrollback when scrolled up.
    #[default]
    StickyBottom,
    /// Keep the current viewport offset anchored even when at the bottom.
    PreserveViewport,
}

/// Path-quoting strategy applied when files are dropped onto a harness terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileDropQuoting {
    /// Quote/escape paths for POSIX shells and CLI prompts (`format_shell_path`).
    #[default]
    ShellEscaped,
    /// Insert raw unescaped filesystem paths.
    RawPath,
}

/// Declarative per-harness capability and interaction contract for Session (left panel),
/// Terminal (middle panel / status bar), and terminal input/scroll surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HarnessProfile {
    /// Canonical agent kind this profile describes.
    pub kind: DetectedAgentKind,
    /// Whether this harness is one of the Big 5 first-class coding harnesses.
    pub is_big_five: bool,
    /// Session (left panel): supports live `working` / `idle` / `needs_attention` status classification.
    pub supports_session_status: bool,
    /// Session (left panel): supports session naming (OSC / auto-title / first prompt, respecting `user_named`).
    pub supports_session_name: bool,
    /// Two-way rename sync: supports the `/rename <name>` slash command inside the agent TUI.
    pub supports_rename_slash_command: bool,
    /// Session (left panel): supports live active subagent counts.
    pub supports_subagents: bool,
    /// Terminal (middle panel): exposes an active model label.
    pub supports_model: bool,
    /// Terminal (middle panel): exposes context window utilization (`ctx%`).
    pub supports_context_percent: bool,
    /// Terminal (middle panel): exposes rolling plan quota/pace (`5h` / `7d` / `pace`).
    pub supports_quota_pace: bool,
    /// Terminal (middle panel): exposes workspace (`cwd` / repo) context.
    pub supports_workspace: bool,
    /// Supports injected lifecycle hooks (`--settings` hooks).
    pub supports_lifecycle_hooks: bool,
    /// Supports structured session-file / JSONL / statusline telemetry.
    pub supports_structured_telemetry: bool,
    /// Supports OSC title / status / shell integration signals.
    pub supports_osc_signals: bool,
    /// Supports viewport TUI prompt, spinner, and footer telemetry cues.
    pub supports_viewport_cues: bool,
    /// Scroll stickiness behavior on new terminal output.
    pub scroll_behavior: HarnessScrollBehavior,
    /// Whether paste uses bracketed-paste sequences when enabled by the TUI.
    pub bracketed_paste: bool,
    /// Quoting strategy applied when files are dropped onto the terminal.
    pub file_drop_quoting: FileDropQuoting,
}

impl DetectedAgentKind {
    /// Ordered roster of all 8 Pack 2 `"Agent (Auto)"` icons.
    pub const ALL: [Self; 8] = [
        Self::ClaudeCode,
        Self::GeminiAntigravity,
        Self::GeminiCli,
        Self::Codex,
        Self::Grok,
        Self::Kimi,
        Self::OpenCli,
        Self::Shell,
    ];

    /// Zero-based index matching `DetectedAgentKind::ALL`.
    pub const fn index(self) -> usize {
        match self {
            Self::ClaudeCode => 0,
            Self::GeminiAntigravity => 1,
            Self::GeminiCli => 2,
            Self::Codex => 3,
            Self::Grok => 4,
            Self::Kimi => 5,
            Self::OpenCli => 6,
            Self::Shell => 7,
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
            Self::GeminiCli => "gemini_cli",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Kimi => "kimi",
            Self::OpenCli => "open_cli",
            Self::Shell => "shell",
        }
    }

    /// Concise human-readable display label rendered in the Buddy Character Picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude",
            Self::GeminiAntigravity => "Antigravity",
            Self::GeminiCli => "Gemini CLI",
            Self::Codex => "Codex",
            Self::Grok => "Grok",
            Self::Kimi => "Kimi",
            Self::OpenCli => "Open CLI",
            Self::Shell => "Shell",
        }
    }

    /// Returns `true` when this agent is one of the Big 5 first-class coding harnesses.
    pub const fn is_big_five(self) -> bool {
        self.harness_profile().is_big_five
    }

    /// Returns the declarative `HarnessProfile` describing Session, Terminal, signal, and interaction contracts.
    pub const fn harness_profile(self) -> HarnessProfile {
        let base = HarnessProfile {
            kind: self,
            is_big_five: false,
            supports_session_status: true,
            supports_session_name: true,
            supports_rename_slash_command: false,
            supports_subagents: false,
            supports_model: true,
            supports_context_percent: true,
            supports_quota_pace: false,
            supports_workspace: true,
            supports_lifecycle_hooks: false,
            supports_structured_telemetry: false,
            supports_osc_signals: true,
            supports_viewport_cues: true,
            scroll_behavior: HarnessScrollBehavior::StickyBottom,
            bracketed_paste: true,
            file_drop_quoting: FileDropQuoting::ShellEscaped,
        };
        match self {
            Self::ClaudeCode => HarnessProfile {
                is_big_five: true,
                supports_rename_slash_command: true,
                supports_subagents: true,
                supports_quota_pace: true,
                supports_lifecycle_hooks: true,
                supports_structured_telemetry: true,
                ..base
            },
            Self::GeminiAntigravity => HarnessProfile {
                is_big_five: true,
                supports_rename_slash_command: true,
                supports_subagents: true,
                supports_quota_pace: true,
                supports_structured_telemetry: true,
                ..base
            },
            Self::Codex => HarnessProfile {
                is_big_five: true,
                supports_rename_slash_command: true,
                supports_subagents: true,
                supports_quota_pace: true,
                supports_structured_telemetry: true,
                ..base
            },
            Self::Grok => HarnessProfile {
                is_big_five: true,
                supports_rename_slash_command: true,
                supports_structured_telemetry: true,
                ..base
            },
            Self::Kimi => HarnessProfile {
                is_big_five: true,
                supports_rename_slash_command: true,
                ..base
            },
            Self::GeminiCli => HarnessProfile {
                supports_structured_telemetry: true,
                ..base
            },
            Self::OpenCli => base,
            Self::Shell => HarnessProfile {
                supports_model: false,
                supports_context_percent: false,
                supports_viewport_cues: false,
                ..base
            },
        }
    }

    /// Parses a case-insensitive agent slug, short alias, or display label.
    ///
    /// Uses a zero-allocation fast path for canonical slugs so 60 Hz `frame_signature` polling stays allocation-free.
    /// Returns `Err(BuddyError::UnknownIconId)` when `raw` does not match any `DetectedAgentKind`.
    pub fn parse(raw: &str) -> Result<Self, BuddyError> {
        match raw {
            "claude_code" | "claude" => return Ok(Self::ClaudeCode),
            "gemini_antigravity" | "antigravity" | "agy" => {
                return Ok(Self::GeminiAntigravity);
            }
            "gemini_cli" | "gemini" => return Ok(Self::GeminiCli),
            "codex" | "openai" => return Ok(Self::Codex),
            "grok" | "grok_build" | "grok-build" | "xai" => return Ok(Self::Grok),
            "kimi" | "kimi_cli" | "kimi-cli" | "moonshot" => return Ok(Self::Kimi),
            "open_cli" | "opencode" | "goose" | "aider" => return Ok(Self::OpenCli),
            "shell" | "terminal" => return Ok(Self::Shell),
            _ => {}
        }
        let normalized = normalize_identifier(raw);
        match normalized.as_str() {
            "claudecode" | "claude" => Ok(Self::ClaudeCode),
            "geminiantigravity" | "antigravity" | "agy" => Ok(Self::GeminiAntigravity),
            "geminicli" | "gemini" => Ok(Self::GeminiCli),
            "codex" | "openai" => Ok(Self::Codex),
            "grok" | "grokbuild" | "xai" => Ok(Self::Grok),
            "kimi" | "kimicli" | "moonshot" => Ok(Self::Kimi),
            "opencli" | "openagent" | "opencode" | "goose" | "aider" => Ok(Self::OpenCli),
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
    if matches!(normalized.as_str(), "agy" | "agy-cli" | "antigravity")
        || normalized.starts_with("antigravity-")
    {
        return CommandClassification::Agent(DetectedAgentKind::GeminiAntigravity);
    }
    if matches!(normalized.as_str(), "gemini" | "gemini-cli")
        || normalized.starts_with("gemini-cli-")
    {
        return CommandClassification::Agent(DetectedAgentKind::GeminiCli);
    }
    if normalized == "codex" || normalized.starts_with("codex-") {
        return CommandClassification::Agent(DetectedAgentKind::Codex);
    }
    if matches!(normalized.as_str(), "grok" | "grok-build" | "grok_build")
        || normalized.starts_with("grok-build-")
    {
        return CommandClassification::Agent(DetectedAgentKind::Grok);
    }
    if matches!(normalized.as_str(), "kimi" | "kimi-cli" | "kimi_cli")
        || normalized.starts_with("kimi-cli-")
    {
        return CommandClassification::Agent(DetectedAgentKind::Kimi);
    }
    if matches!(normalized.as_str(), "opencode" | "goose" | "aider")
        || normalized.starts_with("opencode-")
        || normalized.starts_with("goose-")
        || normalized.starts_with("aider-")
    {
        return CommandClassification::Agent(DetectedAgentKind::OpenCli);
    }
    CommandClassification::Fallthrough
}

/// Token patterns matched for Signal 2 terminal titles (`(needle, require_right_boundary, agent)`).
const TITLE_TOKEN_RULES: &[(&str, bool, DetectedAgentKind)] = &[
    ("claude-code", true, DetectedAgentKind::ClaudeCode),
    ("claude", true, DetectedAgentKind::ClaudeCode),
    ("antigravity", true, DetectedAgentKind::GeminiAntigravity),
    ("agy", true, DetectedAgentKind::GeminiAntigravity),
    ("gemini-cli", true, DetectedAgentKind::GeminiCli),
    ("gemini", true, DetectedAgentKind::GeminiCli),
    ("codex-cli", true, DetectedAgentKind::Codex),
    ("codex", true, DetectedAgentKind::Codex),
    ("grok-build", true, DetectedAgentKind::Grok),
    ("grok", true, DetectedAgentKind::Grok),
    ("kimi-cli", true, DetectedAgentKind::Kimi),
    ("kimi", true, DetectedAgentKind::Kimi),
    ("opencode", true, DetectedAgentKind::OpenCli),
    ("goose", true, DetectedAgentKind::OpenCli),
    ("aider", true, DetectedAgentKind::OpenCli),
];

/// Token patterns matched for Signal 3 `is_statusline_row` footers (`(needle, require_right_boundary, agent)`).
const FOOTER_TOKEN_RULES: &[(&str, bool, DetectedAgentKind)] = &[
    ("claude-code", true, DetectedAgentKind::ClaudeCode),
    ("claude", true, DetectedAgentKind::ClaudeCode),
    ("opus", true, DetectedAgentKind::ClaudeCode),
    ("sonnet", true, DetectedAgentKind::ClaudeCode),
    ("haiku", true, DetectedAgentKind::ClaudeCode),
    ("claude-opus", false, DetectedAgentKind::ClaudeCode),
    ("claude-sonnet", false, DetectedAgentKind::ClaudeCode),
    ("claude-haiku", false, DetectedAgentKind::ClaudeCode),
    ("claude-3", false, DetectedAgentKind::ClaudeCode),
    ("claude-4", false, DetectedAgentKind::ClaudeCode),
    ("antigravity", true, DetectedAgentKind::GeminiAntigravity),
    ("agy", true, DetectedAgentKind::GeminiAntigravity),
    ("gemini-cli", true, DetectedAgentKind::GeminiCli),
    ("gemini", true, DetectedAgentKind::GeminiCli),
    ("gemini-", false, DetectedAgentKind::GeminiCli),
    ("codex", true, DetectedAgentKind::Codex),
    ("openai", true, DetectedAgentKind::Codex),
    ("o4-mini", true, DetectedAgentKind::Codex),
    ("o3-mini", true, DetectedAgentKind::Codex),
    ("o3-pro", true, DetectedAgentKind::Codex),
    ("o3", true, DetectedAgentKind::Codex),
    ("o4", true, DetectedAgentKind::Codex),
    ("codex-", false, DetectedAgentKind::Codex),
    ("gpt-", false, DetectedAgentKind::Codex),
    ("grok-build", true, DetectedAgentKind::Grok),
    ("grok", true, DetectedAgentKind::Grok),
    ("grok-", false, DetectedAgentKind::Grok),
    ("kimi-cli", true, DetectedAgentKind::Kimi),
    ("kimi", true, DetectedAgentKind::Kimi),
    ("kimi-", false, DetectedAgentKind::Kimi),
    ("opencode", true, DetectedAgentKind::OpenCli),
    ("goose", true, DetectedAgentKind::OpenCli),
    ("aider", true, DetectedAgentKind::OpenCli),
];

/// Classifies a terminal OSC 0/2 title or `tmux #{pane_title}` string for Signal 2.
///
/// Uses earliest-token-position precedence and connector-aware boundaries so repo directories
/// (`3-key-claude`, `~/.gemini/config`), filenames (`CLAUDE.md`), and task summaries mentioning
/// another agent after the host agent (`"✦ Antigravity — Fix Claude icon"`) classify accurately.
pub fn classify_title(title: &str) -> Option<DetectedAgentKind> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match_earliest_agent_token(&lower, TITLE_TOKEN_RULES)
}

/// Classifies an already-lowercased TUI statusline footer row (`is_statusline_row == true`) for Signal 3.
pub(crate) fn classify_statusline_footer_line(lower: &str) -> Option<DetectedAgentKind> {
    match_earliest_agent_token(lower, FOOTER_TOKEN_RULES)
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

/// Scans `haystack` for the earliest matching rule in `rules` respecting connector-aware token boundaries.
fn match_earliest_agent_token(
    haystack: &str,
    rules: &[(&str, bool, DetectedAgentKind)],
) -> Option<DetectedAgentKind> {
    let mut best: Option<(usize, DetectedAgentKind)> = None;
    for &(needle, require_right_boundary, kind) in rules {
        if let Some(pos) = find_token(haystack, needle, require_right_boundary)
            && best.is_none_or(|(best_pos, _)| pos < best_pos)
        {
            best = Some((pos, kind));
        }
    }
    best.map(|(_, kind)| kind)
}

/// Returns the earliest byte offset of `needle` in `haystack` clear of left (and optionally right) connector bytes.
fn find_token(haystack: &str, needle: &str, require_right_boundary: bool) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = haystack[search_from..].find(needle) {
        let start = search_from + offset;
        let end = start + needle.len();
        search_from = end;
        if is_token_boundary(bytes, start, true)
            && (!require_right_boundary || is_token_boundary(bytes, end, false))
        {
            return Some(start);
        }
    }
    None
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
