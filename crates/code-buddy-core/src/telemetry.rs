use crate::domain::SessionTelemetry;

/// Number of bottom visible terminal rows scanned for Layer 2 footer telemetry.
pub const FOOTER_TELEMETRY_TAIL_ROWS: usize = 8;
/// Minimum interval in milliseconds between throttled Layer 2 footer telemetry scans.
pub const TELEMETRY_POLL_INTERVAL_MS: u64 = 500;

/// Upper inclusive percentage bound for valid context window usage readings.
const MAX_PERCENT_VALUE: u8 = 100;
/// Maximum byte span allowed between `context left` and `: <N>%` on the same footer row.
const MAX_CONTEXT_LEFT_BRIDGE_BYTES: usize = 48;
/// Rounded half-up threshold digit (`>= '5'` rounds the integer percentage up by one).
const ROUND_HALF_UP_DIGIT: u8 = b'5';

/// Subagent qualifier words accepted immediately before `agent` / `agents` on TUI footers.
const SUBAGENT_QUALIFIERS: &[&str] = &["local", "task", "background", "running", "active"];

/// Case-insensitive keywords identifying an AI agent statusline row for bare `<N>% used` / `<N>% left`.
const STATUSLINE_KEYWORDS: &[&str] = &[
    "ctx",
    "context",
    "claude",
    "codex",
    "agy",
    "opus",
    "sonnet",
    "haiku",
    "gpt-",
    "gemini",
    "tokens",
    "auto-compact",
    "subagent",
    "shortcuts",
];

/// Parses live context % and active subagent count from the bottom visible terminal rows.
///
/// Scans bottom-up so the lowest (most recent) matching footer row wins independently for
/// `context_used_percent` and `active_subagents`, supporting multi-row TUI footers while
/// ignoring stale scrollback lines above the active footer.
pub fn parse_footer_telemetry(lines: &[String]) -> SessionTelemetry {
    let mut telemetry = SessionTelemetry::default();

    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if telemetry.context_used_percent.is_none() {
            telemetry.context_used_percent = parse_context_used_percent_line(&lower);
        }
        if telemetry.active_subagents.is_none() {
            telemetry.active_subagents = parse_active_subagents_line(&lower);
        }
        if telemetry.context_used_percent.is_some() && telemetry.active_subagents.is_some() {
            break;
        }
    }

    telemetry
}

/// Extracts context window usage percentage (`0..=100`) from a lowercased terminal footer line.
fn parse_context_used_percent_line(lower: &str) -> Option<u8> {
    if let Some(pct) = parse_ctx_prefix_percent(lower) {
        return Some(pct);
    }
    if let Some(pct) = parse_context_left_colon_percent(lower) {
        return Some(pct);
    }
    if let Some(pct) = parse_context_colon_percent(lower) {
        return Some(pct);
    }
    if let Some(pct) = parse_percent_with_context_suffix(lower) {
        return Some(pct);
    }
    if is_statusline_row(lower) {
        return parse_statusline_bare_percent(lower);
    }
    None
}

/// Matches `ctx <N>%`, `ctx: <N>%`, and decimal `ctx <N.M>%` (rounded half-up).
fn parse_ctx_prefix_percent(lower: &str) -> Option<u8> {
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = lower[search_from..].find("ctx") {
        let start = search_from + offset;
        let after_keyword = start + "ctx".len();
        search_from = after_keyword;

        if !has_left_word_boundary(bytes, start) {
            continue;
        }
        let Some(&next_byte) = bytes.get(after_keyword) else {
            continue;
        };
        if next_byte != b':' && !next_byte.is_ascii_whitespace() {
            continue;
        }

        let rest = lower[after_keyword..]
            .trim_start_matches(|ch: char| ch == ':' || ch.is_ascii_whitespace());
        if let Some((pct, _consumed)) = parse_percent_at_start(rest) {
            return Some(pct);
        }
    }
    None
}

/// Matches `context left.*: <N>%` (such as `Context left until auto-compact: 18%`) and converts to `100 - N`.
fn parse_context_left_colon_percent(lower: &str) -> Option<u8> {
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = lower[search_from..].find("context") {
        let start = search_from + offset;
        let after_context = start + "context".len();
        search_from = after_context;

        if !has_left_word_boundary(bytes, start) {
            continue;
        }
        let after_ws = skip_ascii_spaces(bytes, after_context);
        if after_ws == after_context || !lower[after_ws..].starts_with("left") {
            continue;
        }
        let after_left = after_ws + "left".len();
        if !has_right_word_boundary(bytes, after_left) {
            continue;
        }

        let bridge_end = clamp_char_boundary(lower, after_left + MAX_CONTEXT_LEFT_BRIDGE_BYTES);
        let bridge = &lower[after_left..bridge_end];
        if let Some(colon_offset) = bridge.find(':') {
            let after_colon = lower[after_left + colon_offset + 1..].trim_start();
            if let Some((left_pct, _consumed)) = parse_percent_at_start(after_colon) {
                return Some(MAX_PERCENT_VALUE.saturating_sub(left_pct));
            }
        }
    }
    None
}

/// Matches `context: <N>%` (inverting to `100 - N` when followed immediately by `left`).
fn parse_context_colon_percent(lower: &str) -> Option<u8> {
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = lower[search_from..].find("context") {
        let start = search_from + offset;
        let after_context = start + "context".len();
        search_from = after_context;

        if !has_left_word_boundary(bytes, start) {
            continue;
        }
        let after_ws = skip_ascii_spaces(bytes, after_context);
        if bytes.get(after_ws) != Some(&b':') {
            continue;
        }
        let after_colon = lower[after_ws + 1..].trim_start();
        if let Some((pct, consumed)) = parse_percent_at_start(after_colon) {
            let trailing = after_colon[consumed..].trim_start();
            if next_ascii_word(trailing) == Some("left") {
                return Some(MAX_PERCENT_VALUE.saturating_sub(pct));
            }
            return Some(pct);
        }
    }
    None
}

/// Matches `<N>% context used` and `<N>% context left` (`100 - N`).
fn parse_percent_with_context_suffix(lower: &str) -> Option<u8> {
    for (pct_index, _) in lower.match_indices('%') {
        let Some(pct) = parse_percent_before_sign(lower, pct_index) else {
            continue;
        };
        let after_pct = lower[pct_index + 1..].trim_start();
        let Some((first_word, rest)) = take_ascii_word(after_pct) else {
            continue;
        };
        if first_word != "context" {
            continue;
        }
        let Some((second_word, _)) = take_ascii_word(rest.trim_start()) else {
            continue;
        };
        match second_word {
            "used" => return Some(pct),
            "left" => return Some(MAX_PERCENT_VALUE.saturating_sub(pct)),
            _ => {}
        }
    }
    None
}

/// Matches bare `<N>% used` and `<N>% left` (`100 - N`) on verified statusline rows.
fn parse_statusline_bare_percent(lower: &str) -> Option<u8> {
    for (pct_index, _) in lower.match_indices('%') {
        let Some(pct) = parse_percent_before_sign(lower, pct_index) else {
            continue;
        };
        let after_pct = lower[pct_index + 1..].trim_start();
        match next_ascii_word(after_pct) {
            Some("used") => return Some(pct),
            Some("left") => return Some(MAX_PERCENT_VALUE.saturating_sub(pct)),
            _ => {}
        }
    }
    None
}

/// Returns `true` when `lower` carries TUI statusline separators or known agent statusline keywords.
fn is_statusline_row(lower: &str) -> bool {
    if lower.contains('│')
        || lower.contains('•')
        || lower.contains('·')
        || lower.contains(" | ")
        || lower.contains('─')
        || lower.contains('╰')
        || lower.contains('╭')
    {
        return true;
    }
    STATUSLINE_KEYWORDS
        .iter()
        .any(|keyword| contains_word(lower, keyword))
}

/// Extracts active subagent count (`u16`) from a lowercased terminal footer line.
fn parse_active_subagents_line(lower: &str) -> Option<u16> {
    if let Some(count) = parse_subagent_colon_count(lower) {
        return Some(count);
    }
    if let Some(count) = parse_number_followed_by_agent_phrase(lower) {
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

/// Matches `<N> subagent(s)` and `<N> (local|task|background|running|active )?agent(s)`.
fn parse_number_followed_by_agent_phrase(lower: &str) -> Option<u16> {
    let bytes = lower.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let num_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let num_end = index;

        if !has_valid_number_left_boundary(bytes, num_start) {
            continue;
        }
        let after_ws = skip_ascii_spaces(bytes, num_end);
        if after_ws == num_end {
            continue;
        }
        let Some((first_word, rest)) = take_ascii_word(&lower[after_ws..]) else {
            continue;
        };

        let matched = if matches!(first_word, "subagent" | "subagents" | "agent" | "agents") {
            true
        } else if SUBAGENT_QUALIFIERS.contains(&first_word) {
            let trimmed_rest = rest.trim_start();
            matches!(next_ascii_word(trimmed_rest), Some("agent" | "agents"))
        } else {
            false
        };

        if matched && let Ok(count) = lower[num_start..num_end].parse::<u16>() {
            return Some(count);
        }
    }
    None
}

/// Matches `sub <N>` strictly inside a `│`-delimited statusline segment.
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
            let after_ws = skip_ascii_spaces(bytes, after_sub);
            if after_ws == after_sub {
                continue;
            }
            if let Some(count) = parse_u16_at_start(&trimmed[after_ws..]) {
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
    let mut frac_slice: Option<&str> = None;
    if bytes.get(index) == Some(&b'.') {
        let frac_start = index + 1;
        let mut frac_end = frac_start;
        while frac_end < bytes.len() && bytes[frac_end].is_ascii_digit() {
            frac_end += 1;
        }
        if frac_end == frac_start {
            return None;
        }
        frac_slice = Some(&input[frac_start..frac_end]);
        index = frac_end;
    }
    if bytes.get(index) != Some(&b'%') {
        return None;
    }
    let rounded = round_percentage(whole_str, frac_slice)?;
    Some((rounded, index + 1))
}

/// Parses `<N>[.<M>]` immediately preceding `%` at `pct_index`, validating left token boundaries.
fn parse_percent_before_sign(lower: &str, pct_index: usize) -> Option<u8> {
    let bytes = lower.as_bytes();
    let mut cursor = pct_index;
    while cursor > 0 && bytes[cursor - 1].is_ascii_digit() {
        cursor -= 1;
    }
    if cursor == pct_index {
        return None;
    }

    let (whole_start, whole_end, frac_slice) = if cursor > 0 && bytes[cursor - 1] == b'.' {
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
            Some(&lower[frac_start..pct_index]),
        )
    } else {
        (cursor, pct_index, None)
    };

    if !has_valid_number_left_boundary(bytes, whole_start) {
        return None;
    }
    round_percentage(&lower[whole_start..whole_end], frac_slice)
}

/// Converts integer and optional fractional digit slices in `0.0..=100.0` to a half-up rounded `u8`.
fn round_percentage(whole_str: &str, frac_slice: Option<&str>) -> Option<u8> {
    let whole = whole_str.parse::<u8>().ok()?;
    if whole > MAX_PERCENT_VALUE {
        return None;
    }
    let Some(frac) = frac_slice else {
        return Some(whole);
    };
    if whole == MAX_PERCENT_VALUE {
        if frac.bytes().any(|digit| digit != b'0') {
            return None;
        }
        return Some(MAX_PERCENT_VALUE);
    }
    let round_up = frac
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

/// Extracts the leading ASCII alphabetic/hyphen/underscore word and remaining slice when cleanly delimited.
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

/// Returns the first ASCII word at the start of `input`, if any.
fn next_ascii_word(input: &str) -> Option<&str> {
    take_ascii_word(input).map(|(word, _)| word)
}

/// Returns `true` when `keyword` appears in `haystack` bounded on the left (and on the right unless hyphen-terminated).
fn contains_word(haystack: &str, keyword: &str) -> bool {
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

/// Returns `true` when a number starting at `index` is not attached to a sign, decimal, path, or identifier.
fn has_valid_number_left_boundary(bytes: &[u8], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let prev = bytes[index - 1];
    !is_word_byte(prev) && !matches!(prev, b'-' | b'+' | b'.' | b'/')
}

/// Returns `true` for ASCII alphanumeric and underscore word bytes.
const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Clamps `byte_index` down to a valid UTF-8 character boundary within `text`.
fn clamp_char_boundary(text: &str, byte_index: usize) -> usize {
    let mut idx = byte_index.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
