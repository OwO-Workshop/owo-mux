use crate::agent_detect::{DetectedAgentKind, classify_statusline_footer_line};
use crate::domain::SessionTelemetry;

/// Number of bottom visible terminal rows scanned for Layer 2 footer telemetry (14 rows covers stacked subagent tray lines, dividers, input box, and status bar without reaching deep scrollback).
pub const FOOTER_TELEMETRY_TAIL_ROWS: usize = 14;
/// Minimum interval in milliseconds between throttled Layer 2 footer telemetry scans (500 ms matches Layer 2 liveness cadence while capping FFI overhead).
pub const TELEMETRY_POLL_INTERVAL_MS: u64 = 500;

/// Upper inclusive percentage bound for valid context window usage readings (`0..=100`).
const MAX_PERCENT_VALUE: u8 = 100;
/// Maximum byte span allowed between `context left` / `ctx left` and `: <N>%` on the same footer row (48 bytes covers phrases like `until auto-compact`).
const MAX_CONTEXT_LEFT_BRIDGE_BYTES: usize = 48;
/// Rounded half-up threshold ASCII digit (`'5'`..=`'9'` rounds the integer percentage up by one).
const ROUND_HALF_UP_DIGIT: u8 = b'5';

/// Subagent qualifier words accepted immediately before `agent(s)` or `subagent(s)` on TUI footers.
const SUBAGENT_QUALIFIERS: &[&str] = &["local", "task", "background", "running", "active"];
/// Bullet glyphs marking live `agy` active subagent tray rows (`● Agent(...)`, `• Agent(...)`, `◉ Agent(...)`) (`PROG-051`).
const AGY_SUBAGENT_TRAY_BULLETS: [char; 3] = ['●', '•', '◉'];
/// Case-sensitive token immediately following bullet + whitespace on live `agy` subagent tray rows (`PROG-051`).
const AGY_SUBAGENT_TRAY_PREFIX: &str = "Agent(";

/// Case-insensitive keywords identifying an AI agent statusline row for bare `<N>% used` / `<N>% left` / `<N> agent(s)`.
const STATUSLINE_KEYWORDS: &[&str] = &[
    "ctx",
    "context",
    "claude",
    "codex",
    "grok",
    "grok-build",
    "agy",
    "antigravity",
    "opencode",
    "goose",
    "crush",
    "aider",
    "openai",
    "opus",
    "sonnet",
    "haiku",
    "gpt-",
    "o4-mini",
    "o3-mini",
    "gemini",
    "tokens",
    "auto-compact",
    "subagent",
    "subagents",
    "shortcuts",
    "model",
    "5h",
    "7d",
];

/// Returns `true` when `keyword` (ASCII case-insensitive) is already covered by built-in `STATUSLINE_KEYWORDS`.
pub fn is_builtin_statusline_keyword(keyword: &str) -> bool {
    STATUSLINE_KEYWORDS
        .iter()
        .any(|builtin| builtin.eq_ignore_ascii_case(keyword))
}

/// Returns `true` when `trimmed` is a live `agy` active subagent tray row (`● Agent(...)`, `• Agent(...)`, or `◉ Agent(...)`),
/// rejecting empty `Agent()` tokens and plural prose such as `• Agent(s)` (`RULE-027`).
pub(crate) fn is_agy_subagent_tray_line(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !AGY_SUBAGENT_TRAY_BULLETS.contains(&first) {
        return false;
    }
    let after_bullet = chars.as_str();
    let after_space = after_bullet.trim_start_matches([' ', '\t']);
    if after_space.len() == after_bullet.len() {
        return false;
    }
    let Some(inside_agent) = after_space.strip_prefix(AGY_SUBAGENT_TRAY_PREFIX) else {
        return false;
    };
    let trimmed_inside = inside_agent.trim_start();
    if trimmed_inside.is_empty() || trimmed_inside.starts_with(')') {
        return false;
    }
    let is_plural_prose = trimmed_inside
        .strip_prefix('s')
        .or_else(|| trimmed_inside.strip_prefix('S'))
        .is_some_and(|rest| rest.starts_with(')'));
    !is_plural_prose
}

/// Combined Layer 2 footer scan output extracted from a single `tail_visible_lines(FOOTER_TELEMETRY_TAIL_ROWS)` pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FooterScanResult {
    /// Parsed context window utilization % and active subagent count.
    pub telemetry: SessionTelemetry,
    /// Coding agent matched strictly on `is_statusline_row` footer lines (Signal 3).
    pub detected_agent: Option<DetectedAgentKind>,
}

/// Merges two `SessionTelemetry` snapshots field by field, preferring `primary` per field and falling back to `fallback`.
///
/// Ensures a TUI footer providing `context_used_percent` or `active_subagents` never discards structured
/// `model_label`, `effort_label`, `context_tokens`, `context_window`, `session_cost_microdollars`, or `quota_pool_label`.
pub fn merge_session_telemetry(
    primary: SessionTelemetry,
    fallback: SessionTelemetry,
) -> SessionTelemetry {
    SessionTelemetry {
        context_used_percent: primary
            .context_used_percent
            .or(fallback.context_used_percent),
        active_subagents: primary.active_subagents.or(fallback.active_subagents),
        model_label: primary.model_label.or(fallback.model_label),
        effort_label: primary.effort_label.or(fallback.effort_label),
        context_tokens: primary.context_tokens.or(fallback.context_tokens),
        context_window: primary.context_window.or(fallback.context_window),
        session_cost_microdollars: primary
            .session_cost_microdollars
            .or(fallback.session_cost_microdollars),
        quota_pool_label: primary.quota_pool_label.or(fallback.quota_pool_label),
    }
}

/// Parses live context % and active subagent count from the bottom visible terminal rows.
///
/// Delegates to `parse_footer_telemetry_and_agent_with_keywords` so telemetry and Signal 3 agent detection share one pass (`RULE-027`).
pub fn parse_footer_telemetry(lines: &[String]) -> SessionTelemetry {
    parse_footer_telemetry_and_agent_with_keywords(lines, &[]).telemetry
}

/// Parses live context % and active subagent count from the bottom visible terminal rows,
/// merging extra `AgentProfile::telemetry_keywords` alongside built-in `STATUSLINE_KEYWORDS` (`RULE-027`).
pub fn parse_footer_telemetry_with_keywords(
    lines: &[String],
    extra_keywords: &[String],
) -> SessionTelemetry {
    parse_footer_telemetry_and_agent_with_keywords(lines, extra_keywords).telemetry
}

/// Parses live context %, active subagent count, and Signal 3 coding-agent hints from the bottom visible terminal rows.
pub fn parse_footer_telemetry_and_agent(lines: &[String]) -> FooterScanResult {
    parse_footer_telemetry_and_agent_with_keywords(lines, &[])
}

/// Parses live context %, active subagent count, and Signal 3 coding-agent hints from the bottom visible terminal rows,
/// accepting extra configured `[agents.*]` `telemetry_keywords`.
///
/// Scans bottom-up so the lowest (most recent) matching footer row wins independently for
/// `context_used_percent`, `active_subagents`, and `detected_agent`, piggybacking agent detection
/// strictly on `is_statusline_row` lines so `cat`ing docs never triggers false positives.
pub fn parse_footer_telemetry_and_agent_with_keywords(
    lines: &[String],
    extra_keywords: &[String],
) -> FooterScanResult {
    let mut result = FooterScanResult::default();
    let mut explicit_subagents: Option<u16> = None;
    let mut agent_tray_count: u16 = 0;

    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_agy_subagent_tray_line(trimmed) {
            agent_tray_count = agent_tray_count.saturating_add(1);
        }
        let lower = trimmed.to_ascii_lowercase();
        let statusline_row = is_statusline_row(&lower, extra_keywords);
        if result.telemetry.context_used_percent.is_none() {
            result.telemetry.context_used_percent =
                parse_context_used_percent_line(&lower, statusline_row);
        }
        if (result.telemetry.context_used_percent.is_none()
            || result.telemetry.context_tokens.is_none())
            && let Some((ratio_pct, used_tokens, window_tokens)) =
                parse_token_ratio_line(&lower, statusline_row)
        {
            if result.telemetry.context_used_percent.is_none() {
                result.telemetry.context_used_percent = Some(ratio_pct);
            }
            if result.telemetry.context_tokens.is_none() {
                result.telemetry.context_tokens = Some(used_tokens);
            }
            if result.telemetry.context_window.is_none() {
                result.telemetry.context_window = Some(window_tokens);
            }
        }
        if explicit_subagents.is_none() {
            explicit_subagents = parse_active_subagents_line(&lower, statusline_row);
        }
        if result.detected_agent.is_none() && statusline_row {
            result.detected_agent = classify_statusline_footer_line(&lower);
        }
        if result.telemetry.context_used_percent.is_some()
            && explicit_subagents.is_some()
            && result.detected_agent.is_some()
        {
            break;
        }
    }

    result.telemetry.active_subagents =
        explicit_subagents.or_else(|| (agent_tray_count > 0).then_some(agent_tray_count));
    result
}

/// Converts a remaining/left context percentage (`0..=100`) into used context percentage (`100 - left_percent`).
fn invert_left_percent(left_percent: u8) -> Option<u8> {
    MAX_PERCENT_VALUE.checked_sub(left_percent)
}

/// Extracts context window usage percentage (`0..=100`) from a lowercased terminal footer line.
fn parse_context_used_percent_line(lower: &str, statusline_row: bool) -> Option<u8> {
    if is_diff_or_code_comment_line(lower) {
        return None;
    }
    if let Some(percent) = parse_labeled_context_percent(lower, statusline_row) {
        return Some(percent);
    }
    if let Some(percent) = parse_context_left_colon_percent(lower) {
        return Some(percent);
    }
    parse_percent_suffix_line(lower, statusline_row)
}

/// Parses `<used>[k|m] / <window>(k|m)` token ratios (e.g., Grok Build's `18k / 1.0M` or `120k / 500k`)
/// on statusline rows or standalone ratio lines, returning `(used_percent, used_tokens, window_tokens)`.
fn parse_token_ratio_line(lower: &str, statusline_row: bool) -> Option<(u8, u64, u64)> {
    if is_diff_or_code_comment_line(lower) {
        return None;
    }
    let bytes = lower.as_bytes();
    for (slash_idx, _) in lower.match_indices('/') {
        // Reject filesystem paths and URLs like `foo/bar` or `https://...` by requiring no adjacent `/`.
        if (slash_idx > 0 && bytes[slash_idx - 1] == b'/')
            || bytes.get(slash_idx + 1) == Some(&b'/')
        {
            continue;
        }
        let Some((used_tokens, lhs_start)) = parse_compact_token_before_slash(lower, slash_idx)
        else {
            continue;
        };
        let rhs_start = skip_ascii_spaces(bytes, slash_idx + 1);
        let Some((window_tokens, rhs_end)) = parse_compact_token_at_start(&lower[rhs_start..], true)
        else {
            continue;
        };
        if window_tokens == 0 || used_tokens > window_tokens.saturating_mul(2) {
            continue;
        }
        let standalone = lhs_start == 0 && lower[rhs_start + rhs_end..].trim().is_empty();
        if !statusline_row && !standalone {
            continue;
        }
        let rounded_pct = ((used_tokens.saturating_mul(100))
            .saturating_add(window_tokens / 2)
            / window_tokens)
            .min(u64::from(MAX_PERCENT_VALUE)) as u8;
        return Some((rounded_pct, used_tokens, window_tokens));
    }
    None
}

/// Parses `<N>[.<M>][k|m]` immediately preceding `/` at `slash_idx`, returning `(tokens, start_byte)`.
fn parse_compact_token_before_slash(lower: &str, slash_idx: usize) -> Option<(u64, usize)> {
    let bytes = lower.as_bytes();
    let mut end = slash_idx;
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let (unit_scale, num_end) = match bytes[end - 1] {
        b'k' => (1_000u64, end - 1),
        b'm' => (1_000_000u64, end - 1),
        _ => (1u64, end),
    };
    let mut cursor = num_end;
    while cursor > 0 && bytes[cursor - 1].is_ascii_digit() {
        cursor -= 1;
    }
    if cursor == num_end {
        return None;
    }
    let (whole_start, whole_end, frac_str) = if cursor > 0 && bytes[cursor - 1] == b'.' {
        let frac_start = cursor;
        let mut whole_cursor = cursor - 1;
        while whole_cursor > 0 && bytes[whole_cursor - 1].is_ascii_digit() {
            whole_cursor -= 1;
        }
        if whole_cursor == cursor - 1 {
            return None;
        }
        (
            whole_cursor,
            cursor - 1,
            Some(&lower[frac_start..num_end]),
        )
    } else {
        (cursor, num_end, None)
    };
    if !has_valid_number_left_boundary(bytes, whole_start) {
        return None;
    }
    let tokens = scale_decimal_tokens(&lower[whole_start..whole_end], frac_str, unit_scale)?;
    Some((tokens, whole_start))
}

/// Parses `<N>[.<M>](k|m)` starting at byte 0 of `input`, returning `(tokens, bytes_consumed)`.
fn parse_compact_token_at_start(input: &str, require_unit: bool) -> Option<(u64, usize)> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == 0 {
        return None;
    }
    let whole_str = &input[..idx];
    let mut frac_str: Option<&str> = None;
    if bytes.get(idx) == Some(&b'.') {
        let frac_start = idx + 1;
        let mut frac_end = frac_start;
        while frac_end < bytes.len() && bytes[frac_end].is_ascii_digit() {
            frac_end += 1;
        }
        if frac_end == frac_start {
            return None;
        }
        frac_str = Some(&input[frac_start..frac_end]);
        idx = frac_end;
    }
    let (unit_scale, consumed) = match bytes.get(idx) {
        Some(b'k') => (1_000u64, idx + 1),
        Some(b'm') => (1_000_000u64, idx + 1),
        _ if !require_unit => (1u64, idx),
        _ => return None,
    };
    if !has_right_word_boundary(bytes, consumed) {
        return None;
    }
    let tokens = scale_decimal_tokens(whole_str, frac_str, unit_scale)?;
    Some((tokens, consumed))
}

/// Converts `<whole>[.<frac>] * unit_scale` into an integer token count without floating-point drift.
fn scale_decimal_tokens(whole_str: &str, frac_str: Option<&str>, unit_scale: u64) -> Option<u64> {
    let whole = whole_str.parse::<u64>().ok()?;
    let mut total = whole.checked_mul(unit_scale)?;
    if let Some(frac) = frac_str {
        if unit_scale == 1 {
            return None;
        }
        let mut place = unit_scale / 10;
        for byte in frac.bytes() {
            if place == 0 {
                break;
            }
            let digit = u64::from(byte.checked_sub(b'0')?);
            total = total.checked_add(digit.checked_mul(place)?)?;
            place /= 10;
        }
    }
    Some(total)
}

/// Matches `ctx <N>%`, `ctx: <N>%`, `ctx <N.M>%`, and `context: <N>%` (inverting to `100 - N` when followed by `left`),
/// gated on `statusline_row` or a standalone labeled context line so terminal logs, diffs, and code never hijack `ctx%`.
fn parse_labeled_context_percent(lower: &str, statusline_row: bool) -> Option<u8> {
    let bytes = lower.as_bytes();
    for (keyword, require_colon) in [("ctx", false), ("context", true)] {
        let mut search_from = 0usize;
        while let Some(offset) = lower[search_from..].find(keyword) {
            let start = search_from + offset;
            let after_keyword = start + keyword.len();
            search_from = after_keyword;

            if !has_left_word_boundary(bytes, start) {
                continue;
            }
            let after_whitespace = skip_ascii_spaces(bytes, after_keyword);
            let value_start = if bytes.get(after_whitespace) == Some(&b':') {
                skip_ascii_spaces(bytes, after_whitespace + 1)
            } else if !require_colon && after_whitespace > after_keyword {
                after_whitespace
            } else {
                continue;
            };

            let value_slice = &lower[value_start..];
            if let Some((percent, consumed)) = parse_percent_at_start(value_slice) {
                let trailing = value_slice[consumed..].trim_start();
                let (inverted, rest_after_direction) = match take_ascii_word(trailing) {
                    Some(("left", rest)) => (true, rest.trim()),
                    Some(("used", rest)) => (false, rest.trim()),
                    _ => (false, trailing),
                };
                let standalone_line = start == 0 && rest_after_direction.is_empty();
                if !statusline_row && !standalone_line {
                    continue;
                }
                if inverted {
                    return invert_left_percent(percent);
                }
                return Some(percent);
            }
        }
    }
    None
}

/// Matches `context left.*: <N>%` and `ctx left.*: <N>%` within one column and converts to `100 - N`.
fn parse_context_left_colon_percent(lower: &str) -> Option<u8> {
    let bytes = lower.as_bytes();
    for keyword in ["context", "ctx"] {
        let mut search_from = 0usize;
        while let Some(offset) = lower[search_from..].find(keyword) {
            let start = search_from + offset;
            let after_keyword = start + keyword.len();
            search_from = after_keyword;

            if !has_left_word_boundary(bytes, start) {
                continue;
            }
            let after_whitespace = skip_ascii_spaces(bytes, after_keyword);
            if after_whitespace == after_keyword || !lower[after_whitespace..].starts_with("left") {
                continue;
            }
            let after_left = after_whitespace + "left".len();
            if !has_right_word_boundary(bytes, after_left) {
                continue;
            }

            let max_bridge_end = after_left
                .checked_add(MAX_CONTEXT_LEFT_BRIDGE_BYTES)
                .map_or(lower.len(), |limit| limit.min(lower.len()));
            let bounded_end = lower.floor_char_boundary(max_bridge_end);
            let raw_bridge = &lower[after_left..bounded_end];
            let column_bridge = raw_bridge.split('│').next().unwrap_or(raw_bridge);

            for (colon_offset, _) in column_bridge.match_indices(':') {
                let after_colon = lower[after_left + colon_offset + 1..].trim_start();
                if let Some((left_percent, _consumed)) = parse_percent_at_start(after_colon) {
                    return invert_left_percent(left_percent);
                }
            }
        }
    }
    None
}

/// Matches `<N>% context used` / `<N>% context left`, plus bare `<N>% used` / `<N>% left` on statusline rows
/// (excluding quota-window percentages like `5h 80% left` / `7d 60% left`).
fn parse_percent_suffix_line(lower: &str, statusline_row: bool) -> Option<u8> {
    for (percent_index, _) in lower.match_indices('%') {
        let Some((percent, number_start)) = parse_percent_before_sign(lower, percent_index) else {
            continue;
        };
        let after_percent = lower[percent_index + 1..].trim_start();
        let Some((first_word, rest)) = take_ascii_word(after_percent) else {
            continue;
        };
        if first_word == "context" {
            match next_ascii_word(rest.trim_start()) {
                Some("used") => return Some(percent),
                Some("left") => return invert_left_percent(percent),
                _ => continue,
            }
        }
        if statusline_row && !is_preceded_by_quota_window_label(lower, number_start) {
            match first_word {
                "used" => return Some(percent),
                "left" => return invert_left_percent(percent),
                _ => {}
            }
        }
    }
    None
}

/// Returns `true` when the token immediately before `number_start` (ignoring spaces and an optional `:`)
/// is a rolling quota/plan window label such as `5h`, `7d`, `5hr`, `weekly`, `quota`, `plan`, or `limit`.
fn is_preceded_by_quota_window_label(lower: &str, number_start: usize) -> bool {
    let prefix = lower[..number_start].trim_end();
    let prefix = prefix.strip_suffix(':').map_or(prefix, str::trim_end);
    let bytes = prefix.as_bytes();
    let mut start = bytes.len();
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'-') {
        start -= 1;
    }
    matches!(
        &prefix[start..],
        "5h" | "7d" | "5hr" | "5-hour" | "weekly" | "quota" | "plan" | "limit"
    )
}

/// Returns `true` when `lower` begins with a unified-diff marker or source code comment prefix.
fn is_diff_or_code_comment_line(lower: &str) -> bool {
    lower.starts_with('+')
        || lower.starts_with('-')
        || lower.starts_with("//")
        || lower.starts_with("/*")
        || lower.starts_with("@@")
}

/// Returns `true` when `lower` carries TUI box/chrome delimiters or built-in/configured agent statusline keywords alongside separators.
pub(crate) fn is_statusline_row(lower: &str, extra_keywords: &[String]) -> bool {
    if is_diff_or_code_comment_line(lower) {
        return false;
    }
    if lower.contains('│')
        || lower.contains('·')
        || lower.contains('─')
        || lower.contains('╰')
        || lower.contains('╭')
    {
        return true;
    }
    if !(lower.contains('•') || lower.contains(" | ")) {
        return false;
    }
    if STATUSLINE_KEYWORDS
        .iter()
        .any(|keyword| contains_word(lower, keyword))
    {
        return true;
    }
    extra_keywords.iter().any(|keyword| {
        let trimmed = keyword.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.bytes().any(|byte| byte.is_ascii_uppercase()) {
            contains_word(lower, &trimmed.to_ascii_lowercase())
        } else {
            contains_word(lower, trimmed)
        }
    })
}

/// Extracts active subagent count (`u16`) from a lowercased terminal footer line.
fn parse_active_subagents_line(lower: &str, statusline_row: bool) -> Option<u16> {
    if let Some(count) = parse_subagent_colon_count(lower) {
        return Some(count);
    }
    if let Some(count) = parse_number_followed_by_agent_phrase(lower, statusline_row) {
        return Some(count);
    }
    if lower.contains('│') {
        return parse_pipe_statusline_sub_count(lower);
    }
    None
}

/// Matches `subagent: <N>` and `subagents: <N>`.
fn parse_subagent_colon_count(lower: &str) -> Option<u16> {
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = lower[search_from..].find("subagent") {
        let start = search_from + offset;
        let mut cursor = start + "subagent".len();
        search_from = cursor;

        if !has_left_word_boundary(bytes, start) {
            continue;
        }
        if bytes.get(cursor) == Some(&b's') {
            cursor += 1;
        }
        cursor = skip_ascii_spaces(bytes, cursor);
        if bytes.get(cursor) != Some(&b':') {
            continue;
        }
        let after_colon = lower[cursor + 1..].trim_start();
        if let Some(count) = parse_u16_at_start(after_colon) {
            return Some(count);
        }
    }
    None
}

/// Matches `<N> subagent(s)`, `<N> <qualifier> (sub)?agent(s)`, and standalone/statusline `<N> agent(s)`.
fn parse_number_followed_by_agent_phrase(lower: &str, statusline_row: bool) -> Option<u16> {
    let bytes = lower.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let number_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let number_end = index;

        if !has_valid_number_left_boundary(bytes, number_start) {
            continue;
        }
        let after_whitespace = skip_ascii_spaces(bytes, number_end);
        if after_whitespace == number_end {
            continue;
        }
        let Some((first_word, rest)) = take_ascii_word(&lower[after_whitespace..]) else {
            continue;
        };

        let matched = if matches!(first_word, "subagent" | "subagents") {
            true
        } else if matches!(first_word, "agent" | "agents") {
            statusline_row || (number_start == 0 && rest.trim().is_empty())
        } else if SUBAGENT_QUALIFIERS.contains(&first_word) {
            matches!(
                next_ascii_word(rest.trim_start()),
                Some("agent" | "agents" | "subagent" | "subagents")
            )
        } else {
            false
        };

        if matched && let Ok(count) = lower[number_start..number_end].parse::<u16>() {
            return Some(count);
        }
    }
    None
}

/// Matches `sub <N>` or `sub: <N>` strictly inside a `│`-delimited statusline segment.
fn parse_pipe_statusline_sub_count(lower: &str) -> Option<u16> {
    for segment in lower.split('│') {
        let trimmed = segment.trim();
        let bytes = trimmed.as_bytes();
        let mut search_from = 0usize;
        while let Some(offset) = trimmed[search_from..].find("sub") {
            let start = search_from + offset;
            let after_sub = start + "sub".len();
            search_from = after_sub;

            if !has_left_word_boundary(bytes, start) {
                continue;
            }
            let after_whitespace = skip_ascii_spaces(bytes, after_sub);
            let value_start = if bytes.get(after_whitespace) == Some(&b':') {
                skip_ascii_spaces(bytes, after_whitespace + 1)
            } else if after_whitespace > after_sub {
                after_whitespace
            } else {
                continue;
            };
            if let Some(count) = parse_u16_at_start(&trimmed[value_start..]) {
                return Some(count);
            }
        }
    }
    None
}

/// Parses `<N>[.<M>]%` starting at byte 0 of `input`, returning `(rounded_percent, bytes_consumed)`.
fn parse_percent_at_start(input: &str) -> Option<(u8, usize)> {
    let bytes = input.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    let whole_str = &input[..index];
    let mut fraction_digits: Option<&str> = None;
    if bytes.get(index) == Some(&b'.') {
        let fraction_start = index + 1;
        let mut fraction_end = fraction_start;
        while fraction_end < bytes.len() && bytes[fraction_end].is_ascii_digit() {
            fraction_end += 1;
        }
        if fraction_end == fraction_start {
            return None;
        }
        fraction_digits = Some(&input[fraction_start..fraction_end]);
        index = fraction_end;
    }
    if bytes.get(index) != Some(&b'%') {
        return None;
    }
    let rounded = round_percentage(whole_str, fraction_digits)?;
    Some((rounded, index + 1))
}

/// Parses `<N>[.<M>]` immediately preceding `%` at `percent_index`, returning `(percent, number_start)`.
fn parse_percent_before_sign(lower: &str, percent_index: usize) -> Option<(u8, usize)> {
    let bytes = lower.as_bytes();
    let mut cursor = percent_index;
    while cursor > 0 && bytes[cursor - 1].is_ascii_digit() {
        cursor -= 1;
    }
    if cursor == percent_index {
        return None;
    }

    let (whole_start, whole_end, fraction_digits) = if cursor > 0 && bytes[cursor - 1] == b'.' {
        let fraction_start = cursor;
        let mut whole_cursor = cursor - 1;
        while whole_cursor > 0 && bytes[whole_cursor - 1].is_ascii_digit() {
            whole_cursor -= 1;
        }
        if whole_cursor == cursor - 1 {
            return None;
        }
        (
            whole_cursor,
            cursor - 1,
            Some(&lower[fraction_start..percent_index]),
        )
    } else {
        (cursor, percent_index, None)
    };

    if !has_valid_number_left_boundary(bytes, whole_start) {
        return None;
    }
    round_percentage(&lower[whole_start..whole_end], fraction_digits)
        .map(|percent| (percent, whole_start))
}

/// Converts integer and optional fractional digit slices in `0.0..=100.0` to a half-up rounded `u8`.
fn round_percentage(whole_str: &str, fraction_digits: Option<&str>) -> Option<u8> {
    let whole = whole_str.parse::<u8>().ok()?;
    if whole > MAX_PERCENT_VALUE {
        return None;
    }
    let Some(fraction) = fraction_digits else {
        return Some(whole);
    };
    if whole == MAX_PERCENT_VALUE {
        if fraction.bytes().any(|digit| digit != b'0') {
            return None;
        }
        return Some(MAX_PERCENT_VALUE);
    }
    let round_up = fraction
        .as_bytes()
        .first()
        .is_some_and(|&digit| digit >= ROUND_HALF_UP_DIGIT);
    let rounded = if round_up {
        whole.checked_add(1)?
    } else {
        whole
    };
    (rounded <= MAX_PERCENT_VALUE).then_some(rounded)
}

/// Parses an unsigned `u16` at byte 0 of `input`, ensuring it is not part of a decimal, percent, or word token.
fn parse_u16_at_start(input: &str) -> Option<u16> {
    let bytes = input.as_bytes();
    let mut end = 0usize;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    if let Some(&next) = bytes.get(end)
        && (next.is_ascii_alphanumeric() || matches!(next, b'_' | b'.' | b'%'))
    {
        return None;
    }
    input[..end].parse::<u16>().ok()
}

/// Extracts the leading ASCII alphanumeric/underscore word and remaining slice from `input`.
fn take_ascii_word(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut end = 0usize;
    while end < bytes.len() && is_word_byte(bytes[end]) {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    Some((&input[..end], &input[end..]))
}

/// Returns the first ASCII alphanumeric/underscore word at the start of `input`, if any.
fn next_ascii_word(input: &str) -> Option<&str> {
    take_ascii_word(input).map(|(word, _)| word)
}

/// Returns `true` when `keyword` appears in `haystack` bounded on the left (and on the right unless hyphen-terminated).
fn contains_word(haystack: &str, keyword: &str) -> bool {
    if keyword.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = haystack[search_from..].find(keyword) {
        let start = search_from + offset;
        let end = start + keyword.len();
        search_from = end;
        if !has_left_word_boundary(bytes, start) {
            continue;
        }
        if keyword.ends_with('-') || has_right_word_boundary(bytes, end) {
            return true;
        }
    }
    false
}

/// Advances past ASCII spaces and horizontal tabs starting at `index`.
fn skip_ascii_spaces(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    index
}

/// Returns `true` if `index` is at start of slice or preceded by a non-word byte.
fn has_left_word_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || !is_word_byte(bytes[index - 1])
}

/// Returns `true` if `index` is at end of slice or followed by a non-word byte.
fn has_right_word_boundary(bytes: &[u8], index: usize) -> bool {
    index >= bytes.len() || !is_word_byte(bytes[index])
}

/// Returns `true` when a number starting at `index` is not attached to a sign, decimal, comma-grouped number, path, or identifier.
fn has_valid_number_left_boundary(bytes: &[u8], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let prev = bytes[index - 1];
    !is_word_byte(prev) && !matches!(prev, b'-' | b'+' | b'.' | b'/' | b',')
}

/// Returns `true` for ASCII alphanumeric and underscore word bytes.
const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}
