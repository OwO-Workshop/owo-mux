use crate::agent_detect::{classify_statusline_footer_line, DetectedAgentKind};
use crate::domain::SessionTelemetry;
use crate::telemetry::{
    is_agy_subagent_tray_line, is_statusline_row, parse_footer_telemetry_and_agent_with_keywords,
    FOOTER_TELEMETRY_TAIL_ROWS,
};
use crate::terminal::TerminalSnapshot;

/// Unicode braille spinner frames rendered by coding-agent TUIs while actively working.
const BRAILLE_SPINNER_CHARS: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Delimiters separating TUI statusline segments inside bottom viewport rows.
const STATUS_SEGMENT_DELIMITERS: [char; 3] = ['│', '·', '•'];
/// Leading active-status symbols stripped before matching `thinking…` / `working…` prefixes.
const ACTIVE_STATUS_LEADING_SYMBOLS: [char; 18] = [
    '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '·', '•', '✳', '✽', '✶', '✢', '✻', '●',
];
/// Case-insensitive interrupt hints rendered by coding-agent TUIs while an active turn is executing.
const ACTIVE_INTERRUPT_HINTS: &[&str] = &[
    "esc to interrupt",
    "ctrl+c to interrupt",
    "ctrl-c to interrupt",
    "ctrl+c to stop",
    "ctrl-c to stop",
    "ctrl+c to cancel",
    "ctrl-c to cancel",
];
/// Ambiguous cancel hint treated as active work only when no interactive prompt cue appears in the tail rows.
const ESC_TO_CANCEL_HINT: &str = "esc to cancel";
/// Canonical confirmation/selection/approval cues distinguishing interactive dialogs from active work.
const INTERACTIVE_PROMPT_CUES: &[&str] = &[
    "enter to confirm",
    "enter to select",
    "enter to submit",
    "enter to approve",
    "tab to amend",
    "tab amend",
    "to navigate",
    "↑/↓ navigate",
    "↑↓ navigate",
    "do you want to ",
    "yes, run command",
    "allow once",
    "allow always",
    "always allow",
    "allow for this session",
    "approve once",
    "approve always",
    "approve command",
    "approve edit",
    "y to approve",
    "[a]pprove",
    "yes, and don't ask again",
    "(y/n)",
    "[y/n]",
    "[y/n/a]",
    "(yes/no)",
    "yes/no",
];
/// Numbered/selected approval choice prefixes distinguishing live option menus from prose.
const INTERACTIVE_MENU_OPTION_PREFIXES: &[&str] = &[
    "> 1. yes",
    "❯ 1. yes",
    "› 1. yes",
    "> 1. approve",
    "❯ 1. approve",
    "› 1. approve",
];
/// Prompt glyphs marking bare coding-agent input boxes (`>` / `›` / `❯` / `✨`).
const BARE_TUI_PROMPT_GLYPHS: [&str; 4] = [">", "›", "❯", "✨"];

/// 3-way (+ `Unknown`) activity classification derived from bottom visible terminal rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportActivity {
    /// Active coding-agent execution (`● Agent(...)` tray rows, braille spinner, interrupt hints, or thinking/working status).
    ActiveWork,
    /// Explicit interactive permission, confirmation, or approval choice dialog.
    InteractivePrompt,
    /// Calm bare input box (`>` / `›` / `❯` / `✨` or shell prompt) with zero active work and no interactive prompt.
    IdlePrompt,
    /// Tail rows do not match a recognizable active work, interactive prompt, or idle prompt pattern.
    #[default]
    Unknown,
}

/// Combined read-only observation extracted from the bottom populated rows of a `TerminalSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewportObservation {
    /// Activity classification for Layer 2/3 state detection fallback.
    pub activity: ViewportActivity,
    /// Parsed footer telemetry (`context_used_percent`, `active_subagents`, token ratios).
    pub telemetry: SessionTelemetry,
    /// Coding agent matched strictly on statusline footer rows (Signal 3).
    pub detected_agent: Option<DetectedAgentKind>,
}

/// Read-only observer isolating all fallback viewport scraping on `&TerminalSnapshot`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewportObserver;

impl ViewportObserver {
    /// Extracts up to `max_rows` trimmed visible lines ending at the last non-empty row in `snapshot`.
    pub fn tail_visible_lines(snapshot: &TerminalSnapshot, max_rows: usize) -> Vec<String> {
        if max_rows == 0 || snapshot.row_count() == 0 {
            return Vec::new();
        }
        let lines: Vec<String> = (0..snapshot.row_count())
            .map(|row_idx| snapshot.row_text_trimmed(row_idx))
            .collect();
        let Some(last_non_empty) = lines.iter().rposition(|line| !line.is_empty()) else {
            return Vec::new();
        };
        let end = last_non_empty + 1;
        let start = end.saturating_sub(max_rows);
        lines[start..end].to_vec()
    }

    /// Observes bottom populated rows of `snapshot` for activity, fallback telemetry, and Signal 3 agent hints.
    pub fn observe(snapshot: &TerminalSnapshot, extra_keywords: &[String]) -> ViewportObservation {
        let tail_lines = Self::tail_visible_lines(snapshot, FOOTER_TELEMETRY_TAIL_ROWS);
        Self::observe_lines(&tail_lines, extra_keywords)
    }

    /// Observes pre-extracted bottom visible `lines` for activity, fallback telemetry, and Signal 3 agent hints.
    pub fn observe_lines(lines: &[String], extra_keywords: &[String]) -> ViewportObservation {
        let scan = parse_footer_telemetry_and_agent_with_keywords(lines, extra_keywords);
        let activity = Self::classify_activity(lines);
        ViewportObservation {
            activity,
            telemetry: scan.telemetry,
            detected_agent: scan.detected_agent,
        }
    }

    /// Classifies bottom visible terminal rows into `InteractivePrompt`, `ActiveWork`, `IdlePrompt`, or `Unknown`.
    pub fn classify_activity(lines: &[String]) -> ViewportActivity {
        let mut saw_esc_to_cancel = false;
        let mut saw_idle_prompt = false;

        for (index, line) in lines.iter().enumerate().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if line_has_interactive_prompt_cue(&lower) {
                return ViewportActivity::InteractivePrompt;
            }
            if is_agy_subagent_tray_line(trimmed)
                || ACTIVE_INTERRUPT_HINTS
                    .iter()
                    .any(|hint| lower.contains(hint))
                || line_has_braille_spinner(trimmed)
                || line_has_active_work_status(&lower)
            {
                return ViewportActivity::ActiveWork;
            }
            if lower.contains(ESC_TO_CANCEL_HINT) {
                saw_esc_to_cancel = true;
            }
            if !saw_idle_prompt
                && (is_tui_input_prompt_line(lines, index) || is_bare_shell_prompt_line(trimmed))
            {
                saw_idle_prompt = true;
            }
        }

        if saw_esc_to_cancel {
            return ViewportActivity::ActiveWork;
        }
        if saw_idle_prompt {
            return ViewportActivity::IdlePrompt;
        }
        ViewportActivity::Unknown
    }
}

/// Returns `true` when `lower` matches an explicit interactive permission, confirmation, or menu cue.
fn line_has_interactive_prompt_cue(lower: &str) -> bool {
    INTERACTIVE_PROMPT_CUES
        .iter()
        .any(|cue| lower.contains(cue))
        || INTERACTIVE_MENU_OPTION_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// Returns `true` when `trimmed` is a bare coding-agent input box (`>`, `›`, `❯`, or `✨`, optionally inside box borders).
fn is_bare_tui_prompt_line(trimmed: &str) -> bool {
    let inner = trimmed.trim_matches(['│', '┃']).trim();
    BARE_TUI_PROMPT_GLYPHS.contains(&inner)
}

/// Returns `true` when `lines[index]` is a coding-agent input box (bare glyph, rule-framed draft, or Codex/Kimi composer above statusline).
fn is_tui_input_prompt_line(lines: &[String], index: usize) -> bool {
    let Some(trimmed) = lines.get(index).map(|line| line.trim()) else {
        return false;
    };
    if is_bare_tui_prompt_line(trimmed) {
        return true;
    }
    let holds_text = BARE_TUI_PROMPT_GLYPHS.iter().any(|glyph| {
        trimmed
            .strip_prefix(glyph)
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    });
    let is_rule = |line: Option<&String>| {
        line.is_some_and(|line| line.trim().chars().all(|ch| matches!(ch, '─' | '━' | '═')))
    };
    let has_content = |line: &&String| !line.trim().is_empty();
    let ends_draft = |line: &&String| has_content(line) && !line.starts_with(char::is_whitespace);
    if holds_text
        && is_rule(lines[..index].iter().rev().find(has_content))
        && is_rule(lines[index + 1..].iter().find(ends_draft))
    {
        return true;
    }
    if trimmed
        .strip_prefix('›')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        && has_agent_statusline_below(&lines[index + 1..], DetectedAgentKind::Codex)
    {
        return true;
    }
    trimmed
        .strip_prefix('✨')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        && has_agent_statusline_below(&lines[index + 1..], DetectedAgentKind::Kimi)
}

/// Returns `true` when `line` is a statusline row matching `expected_agent`.
fn is_agent_statusline_row(line: &str, expected_agent: DetectedAgentKind) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    is_statusline_row(&lower, &[])
        && classify_statusline_footer_line(&lower) == Some(expected_agent)
}

/// Returns `true` when a statusline row for `expected_agent` appears below a borderless composer without intervening non-indented prose.
fn has_agent_statusline_below(below: &[String], expected_agent: DetectedAgentKind) -> bool {
    for line in below {
        if is_agent_statusline_row(line, expected_agent) {
            return true;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && !line.starts_with(char::is_whitespace)
            && !trimmed.starts_with('?')
        {
            return false;
        }
    }
    false
}

/// Returns `true` when `trimmed` is an idle POSIX shell prompt ending with `%` or `$`.
fn is_bare_shell_prompt_line(trimmed: &str) -> bool {
    if matches!(trimmed, "$" | "%") {
        return true;
    }
    (trimmed.ends_with(" %") || trimmed.ends_with(" $"))
        && !trimmed.contains('│')
        && (trimmed.contains('@') || trimmed.contains('~') || trimmed.contains('/'))
}

/// Returns `true` when any status segment in `trimmed` begins with a Unicode braille spinner frame.
fn line_has_braille_spinner(trimmed: &str) -> bool {
    trimmed.split(STATUS_SEGMENT_DELIMITERS).any(|segment| {
        let cleaned = segment.trim_start().trim_start_matches(['[', '(']);
        cleaned
            .chars()
            .next()
            .is_some_and(|ch| BRAILLE_SPINNER_CHARS.contains(&ch))
    })
}

/// Returns `true` when `lower` contains an active coding-agent `thinking…` / `working…` / timed `working (` indicator.
fn line_has_active_work_status(lower: &str) -> bool {
    if lower.contains("· thinking)") || lower.contains("(thinking)") {
        return true;
    }
    lower.split(STATUS_SEGMENT_DELIMITERS).any(|segment| {
        let cleaned = segment
            .trim()
            .trim_start_matches(|ch: char| {
                ch.is_whitespace() || ACTIVE_STATUS_LEADING_SYMBOLS.contains(&ch)
            })
            .trim_start();
        let ellipsis_rest = cleaned
            .strip_prefix("thinking\u{2026}")
            .or_else(|| cleaned.strip_prefix("thinking..."))
            .or_else(|| cleaned.strip_prefix("working\u{2026}"))
            .or_else(|| cleaned.strip_prefix("working..."));
        if let Some(rest) = ellipsis_rest {
            let trimmed_rest = rest.trim_start();
            return trimmed_rest.is_empty() || trimmed_rest.starts_with('(');
        }
        let timed_paren_rest = cleaned
            .strip_prefix("working (")
            .or_else(|| cleaned.strip_prefix("thinking ("));
        timed_paren_rest
            .and_then(|rest| rest.as_bytes().first())
            .is_some_and(u8::is_ascii_digit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CoreError;
    use crate::terminal::{SimTerminalBackend, TerminalBackend, TerminalSize};

    #[test]
    fn viewport_observer_reads_snapshot_for_activity_telemetry_and_agent() -> Result<(), CoreError>
    {
        let size = TerminalSize::new(80, 10, 8, 16)?;
        let mut backend = SimTerminalBackend::new(size);
        backend.feed_bytes(
            b"output\r\n\xe2\x97\x8f Agent(worker)\r\n\xe2\x9d\xaf\r\nclaude \xe2\x94\x82 ctx 42%",
        )?;
        let snapshot = backend.snapshot_shared()?;
        let obs = ViewportObserver::observe(&snapshot, &[]);
        assert_eq!(obs.activity, ViewportActivity::ActiveWork);
        assert_eq!(obs.telemetry.context_used_percent, Some(42));
        assert_eq!(obs.telemetry.active_subagents, Some(1));
        assert_eq!(obs.detected_agent, Some(DetectedAgentKind::ClaudeCode));
        Ok(())
    }
}
