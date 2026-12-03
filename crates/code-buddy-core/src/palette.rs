use std::ops::Range;

use crate::domain::{HostId, SessionId, SessionStatus, TicketId};
use crate::input::KeyModifiers;
use crate::session_history::{
    SessionHistoryEntry, UnattachedPaneItem, format_history_entry_subtitle,
    format_relative_closed_age, format_unattached_pane_subtitle, history_entry_keywords,
};
use crate::theme::ThemePreset;

/// Base `default_priority` offset placing unattached live `tmux` panes after already-open Sessions in `Cmd+K` (10,000 leaves room for any realistic live session count) (`PROG-051`).
const UNATTACHED_PANE_PRIORITY_OFFSET: u32 = 10_000;
/// Base `default_priority` offset placing closed Session history items after live panes under `@ Sessions` (20,000 separates live panes from history cleanly) (`PROG-051`).
const REOPEN_HISTORY_PRIORITY_OFFSET: u32 = 20_000;
/// Ranking penalty subtracted from `PaletteCategory::History` matches in `Cmd+K` (equals `TITLE_MATCH_BONUS` so generic tokens like `"open"` keep Actions/Sessions/Files above `"Reopen: "` history rows) (`PROG-051`).
const HISTORY_CATEGORY_SCORE_PENALTY: i64 = TITLE_MATCH_BONUS;

/// Default maximum number of ranked results shown in the Command Palette list (`PROG-051`).
pub const DEFAULT_MAX_PALETTE_RESULTS: usize = 50;
/// Maximum number of Unicode scalar values accepted in the Command Palette query input.
pub const MAX_PALETTE_QUERY_CHARS: usize = 256;
/// Maximum token length scored with the full dynamic-programming alignment matrix before falling back to greedy subsequence matching.
const MAX_SCORED_TOKEN_CHARS: usize = 64;
/// Maximum candidate length scored with the full dynamic-programming alignment matrix before falling back to greedy subsequence matching.
const MAX_SCORED_CANDIDATE_CHARS: usize = 512;
/// Sentinel score representing an unreachable dynamic-programming state without risking signed overflow.
const NEG_INF_SCORE: i64 = i64::MIN / 4;

/// Base reward granted for each matched query character.
const SCORE_CHAR_MATCH: i64 = 16;
/// Bonus awarded when a query character immediately follows the previous matched character.
const SCORE_CONSECUTIVE_BONUS: i64 = 32;
/// Bonus awarded when a match begins at index 0 or immediately after a word separator (`_`, `-`, `.`, `:`, whitespace).
const SCORE_WORD_BOUNDARY_BONUS: i64 = 28;
/// Bonus awarded when a match begins immediately after a path separator (`/` or `\`).
const SCORE_PATH_SEPARATOR_BONUS: i64 = 32;
/// Bonus awarded when a match hits a camelCase transition (`aB`).
const SCORE_CAMEL_CASE_BONUS: i64 = 20;
/// Bonus awarded when a token matches a contiguous prefix of the candidate or its filename basename.
const SCORE_EXACT_PREFIX_BONUS: i64 = 48;
/// Bonus awarded when a token equals the entire candidate or its entire filename basename.
const SCORE_EXACT_MATCH_BONUS: i64 = 96;
/// Bonus awarded for matching the first character of a file path's basename after the final `/`.
const SCORE_BASENAME_START_BONUS: i64 = 36;
/// Bonus awarded for each subsequent character matched inside a file path's basename.
const SCORE_BASENAME_CHAR_BONUS: i64 = 12;
/// Penalty applied when starting a non-consecutive gap between two matched characters.
const PENALTY_GAP_START: i64 = 8;
/// Per-character extension penalty for longer unmatched gaps between matched characters.
const PENALTY_GAP_EXTENSION: i64 = 1;
/// Per-character leading offset penalty before the first matched character (capped by `MAX_LEADING_PENALTY`).
const PENALTY_LEADING_CHAR: i64 = 1;
/// Upper bound on the leading-offset penalty so deep matches remain comparable to shorter ones.
const MAX_LEADING_PENALTY: i64 = 18;
/// Tie-breaking divisor translating candidate length into a mild preference for shorter labels.
const PENALTY_CANDIDATE_LENGTH_DIVISOR: i64 = 4;
/// Upper bound on the candidate-length tie-breaker so long labels never turn valid matches negative.
const MAX_CANDIDATE_LENGTH_PENALTY: i64 = 12;
/// Minimum positive score floor for any successful token match so secondary-field division never inverts ordering.
const MIN_POSITIVE_TOKEN_SCORE: i64 = 1;
/// Extra ranking weight applied when a query token matches the primary title rather than subtitle or keywords.
const TITLE_MATCH_BONUS: i64 = 32;
/// Divisor reducing score weight for tokens that only match an item's subtitle.
const SUBTITLE_MATCH_DIVISOR: i64 = 2;
/// Divisor reducing score weight for tokens that only match hidden search keywords.
const KEYWORD_MATCH_DIVISOR: i64 = 3;

/// Result of a successful fuzzy match containing its ranking score and sorted matched character indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher scores rank earlier in the Command Palette result list.
    pub score: i64,
    /// Strictly ascending Unicode scalar (`char`) indices in the candidate string for highlight rendering.
    pub matched_indices: Vec<usize>,
}

/// Maps a single Unicode scalar to its primary lowercase character so candidate char-index alignment stays 1:1.
fn fold_char_lower(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

/// Returns the starting character index of the filename basename after the last path separator, or `0` when none exists.
fn basename_start_char_index(chars: &[char]) -> usize {
    chars
        .iter()
        .rposition(|&ch| ch == '/' || ch == '\\')
        .map_or(0, |sep| sep.saturating_add(1))
}

/// Zero-allocation fast-path check returning `true` when `token_lower` is an ordered case-insensitive subsequence of `text`.
fn is_subsequence_of_str(token_lower: &[char], text: &str) -> bool {
    let mut token_iter = token_lower.iter().copied();
    let Some(mut expected) = token_iter.next() else {
        return true;
    };
    for ch in text.chars() {
        if fold_char_lower(ch) == expected {
            let Some(next) = token_iter.next() else {
                return true;
            };
            expected = next;
        }
    }
    false
}

/// Returns `true` when `token_lower` is an ordered subsequence of `cand_lower`.
fn is_subsequence(token_lower: &[char], cand_lower: &[char]) -> bool {
    let mut token_iter = token_lower.iter().copied();
    let Some(mut expected) = token_iter.next() else {
        return true;
    };
    for &ch in cand_lower {
        if ch == expected {
            let Some(next) = token_iter.next() else {
                return true;
            };
            expected = next;
        }
    }
    false
}

/// Computes the per-position structural bonus for matching `cand_chars[j]`.
fn position_bonus(cand_chars: &[char], j: usize, basename_start: usize) -> i64 {
    let mut bonus = SCORE_CHAR_MATCH;
    if j == 0 {
        bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS);
    } else if let (Some(&prev), Some(&curr)) = (cand_chars.get(j - 1), cand_chars.get(j)) {
        if prev == '/' || prev == '\\' {
            bonus = bonus.saturating_add(SCORE_PATH_SEPARATOR_BONUS);
        } else if matches!(prev, '_' | '-' | '.' | ':' | ' ' | '\t') {
            bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS);
        } else if prev.is_lowercase() && curr.is_uppercase() {
            bonus = bonus.saturating_add(SCORE_CAMEL_CASE_BONUS);
        }
    }

    if basename_start > 0 {
        if j == basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_START_BONUS);
        } else if j > basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_CHAR_BONUS);
        }
    }
    bonus
}

/// Applies contiguous exact-prefix, exact-match, and capped length adjustments to a completed token alignment.
fn finalize_token_score(
    raw_score: i64,
    matched_indices: &[usize],
    token_len: usize,
    candidate_len: usize,
    basename_start: usize,
) -> i64 {
    let mut final_score = raw_score;
    let is_contiguous = matched_indices
        .windows(2)
        .all(|pair| pair[1] == pair[0].saturating_add(1));
    let first_idx = matched_indices.first().copied();
    if is_contiguous {
        if first_idx == Some(0) {
            final_score = final_score.saturating_add(SCORE_EXACT_PREFIX_BONUS);
            if token_len == candidate_len {
                final_score = final_score.saturating_add(SCORE_EXACT_MATCH_BONUS);
            }
        } else if basename_start > 0 && first_idx == Some(basename_start) {
            final_score = final_score.saturating_add(SCORE_EXACT_PREFIX_BONUS);
            if token_len == candidate_len.saturating_sub(basename_start) {
                final_score = final_score.saturating_add(SCORE_EXACT_MATCH_BONUS);
            }
        }
    }

    let length_penalty = ((candidate_len as i64) / PENALTY_CANDIDATE_LENGTH_DIVISOR)
        .min(MAX_CANDIDATE_LENGTH_PENALTY);
    final_score
        .saturating_sub(length_penalty)
        .max(MIN_POSITIVE_TOKEN_SCORE)
}

/// Scores a single lowercase token against a candidate using greedy subsequence fallback for oversized inputs.
fn fuzzy_match_greedy_fallback(
    token_lower: &[char],
    cand_chars: &[char],
    cand_lower: &[char],
    basename_start: usize,
) -> Option<(i64, Vec<usize>)> {
    let mut indices = Vec::with_capacity(token_lower.len());
    let mut score: i64 = 0;
    let mut prev_pos: Option<usize> = None;
    let mut search_from = 0usize;

    for &needle in token_lower {
        let found_rel = cand_lower
            .get(search_from..)?
            .iter()
            .position(|&c| c == needle)?;
        let pos = search_from.saturating_add(found_rel);
        score = score.saturating_add(position_bonus(cand_chars, pos, basename_start));
        if let Some(prev) = prev_pos {
            if pos == prev.saturating_add(1) {
                score = score.saturating_add(SCORE_CONSECUTIVE_BONUS);
            } else {
                let gap = pos.saturating_sub(prev).saturating_sub(1) as i64;
                let penalty = PENALTY_GAP_START
                    .saturating_add(gap.saturating_sub(1).saturating_mul(PENALTY_GAP_EXTENSION));
                score = score.saturating_sub(penalty);
            }
        } else {
            let relative_lead = if basename_start > 0 && pos >= basename_start {
                pos.saturating_sub(basename_start)
            } else {
                pos
            };
            let lead_penalty = (relative_lead as i64)
                .saturating_mul(PENALTY_LEADING_CHAR)
                .min(MAX_LEADING_PENALTY);
            score = score.saturating_sub(lead_penalty);
        }
        indices.push(pos);
        prev_pos = Some(pos);
        search_from = pos.saturating_add(1);
    }

    let final_score = finalize_token_score(
        score,
        &indices,
        token_lower.len(),
        cand_lower.len(),
        basename_start,
    );
    Some((final_score, indices))
}

/// Scores one pre-lowercased query token against a candidate via exact affine-gap dynamic programming.
fn fuzzy_match_lower_token(
    token_lower: &[char],
    cand_chars: &[char],
    cand_lower: &[char],
    basename_start: usize,
) -> Option<(i64, Vec<usize>)> {
    if token_lower.is_empty() {
        return Some((0, Vec::new()));
    }
    let token_len = token_lower.len();
    let candidate_len = cand_lower.len();
    if token_len > candidate_len || !is_subsequence(token_lower, cand_lower) {
        return None;
    }

    if token_len > MAX_SCORED_TOKEN_CHARS || candidate_len > MAX_SCORED_CANDIDATE_CHARS {
        return fuzzy_match_greedy_fallback(token_lower, cand_chars, cand_lower, basename_start);
    }

    let bonuses: Vec<i64> = (0..candidate_len)
        .map(|j| position_bonus(cand_chars, j, basename_start))
        .collect();

    let total_cells = token_len.saturating_mul(candidate_len);
    let mut match_score = vec![NEG_INF_SCORE; total_cells];
    let mut open_gap_score = vec![NEG_INF_SCORE; total_cells];
    let mut open_gap_pos = vec![0usize; total_cells];
    let mut prev_match = vec![0usize; total_cells];

    let first_needle = token_lower[0];
    for j in 0..candidate_len {
        if cand_lower[j] == first_needle {
            let relative_lead = if basename_start > 0 && j >= basename_start {
                j.saturating_sub(basename_start)
            } else {
                j
            };
            let lead_penalty = (relative_lead as i64)
                .saturating_mul(PENALTY_LEADING_CHAR)
                .min(MAX_LEADING_PENALTY);
            match_score[j] = bonuses[j].saturating_sub(lead_penalty);
        }

        if j > 0 {
            let mut gap_best = NEG_INF_SCORE;
            let mut gap_best_pos = 0usize;
            if open_gap_score[j - 1] > NEG_INF_SCORE / 2 {
                gap_best = open_gap_score[j - 1].saturating_sub(PENALTY_GAP_EXTENSION);
                gap_best_pos = open_gap_pos[j - 1];
            }
            if match_score[j - 1] > NEG_INF_SCORE / 2 {
                let start_gap = match_score[j - 1].saturating_sub(PENALTY_GAP_START);
                if start_gap >= gap_best {
                    gap_best = start_gap;
                    gap_best_pos = j - 1;
                }
            }
            open_gap_score[j] = gap_best;
            open_gap_pos[j] = gap_best_pos;
        }
    }

    for (i, &needle) in token_lower.iter().enumerate().skip(1) {
        let row_offset = i.saturating_mul(candidate_len);
        let prev_row_offset = (i - 1).saturating_mul(candidate_len);

        for j in i..candidate_len {
            let idx = row_offset.saturating_add(j);

            if cand_lower[j] == needle {
                let mut chosen_score = NEG_INF_SCORE;
                let mut chosen_prev = 0usize;

                let consec_prev = match_score[prev_row_offset.saturating_add(j - 1)];
                if consec_prev > NEG_INF_SCORE / 2 {
                    chosen_score = consec_prev
                        .saturating_add(bonuses[j])
                        .saturating_add(SCORE_CONSECUTIVE_BONUS);
                    chosen_prev = j - 1;
                }

                let gap_prev = open_gap_score[prev_row_offset.saturating_add(j - 1)];
                if gap_prev > NEG_INF_SCORE / 2 {
                    let gap_candidate = gap_prev.saturating_add(bonuses[j]);
                    if gap_candidate > chosen_score {
                        chosen_score = gap_candidate;
                        chosen_prev = open_gap_pos[prev_row_offset.saturating_add(j - 1)];
                    }
                }

                if chosen_score > NEG_INF_SCORE / 2 {
                    match_score[idx] = chosen_score;
                    prev_match[idx] = chosen_prev;
                }
            }

            if j > i {
                let mut gap_best = NEG_INF_SCORE;
                let mut gap_best_pos = 0usize;
                if open_gap_score[idx - 1] > NEG_INF_SCORE / 2 {
                    gap_best = open_gap_score[idx - 1].saturating_sub(PENALTY_GAP_EXTENSION);
                    gap_best_pos = open_gap_pos[idx - 1];
                }
                if match_score[idx - 1] > NEG_INF_SCORE / 2 {
                    let start_gap = match_score[idx - 1].saturating_sub(PENALTY_GAP_START);
                    if start_gap >= gap_best {
                        gap_best = start_gap;
                        gap_best_pos = j - 1;
                    }
                }
                open_gap_score[idx] = gap_best;
                open_gap_pos[idx] = gap_best_pos;
            }
        }
    }

    let last_row = (token_len - 1).saturating_mul(candidate_len);
    let mut best_end_score = NEG_INF_SCORE;
    let mut best_end_pos = 0usize;
    for j in (token_len - 1)..candidate_len {
        let cell_score = match_score[last_row.saturating_add(j)];
        if cell_score > best_end_score {
            best_end_score = cell_score;
            best_end_pos = j;
        }
    }
    if best_end_score <= NEG_INF_SCORE / 2 {
        return None;
    }

    let mut matched_indices = Vec::with_capacity(token_len);
    let mut cursor = best_end_pos;
    for i in (0..token_len).rev() {
        matched_indices.push(cursor);
        if i > 0 {
            cursor = prev_match[i.saturating_mul(candidate_len).saturating_add(cursor)];
        }
    }
    matched_indices.reverse();

    let final_score = finalize_token_score(
        best_end_score,
        &matched_indices,
        token_len,
        candidate_len,
        basename_start,
    );
    Some((final_score, matched_indices))
}

/// Case-insensitive multi-token subsequence fuzzy matcher returning `(score, matched_indices)`.
///
/// Splits `query` on whitespace; every token must match `candidate`. Rewards consecutive runs,
/// word/path/camelCase boundaries, exact prefixes, and file path basename hits.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let tokens: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|token| token.chars().map(fold_char_lower).collect())
        .collect();
    if tokens.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            matched_indices: Vec::new(),
        });
    }
    if candidate.is_empty()
        || !tokens
            .iter()
            .all(|token| is_subsequence_of_str(token, candidate))
    {
        return None;
    }

    let cand_chars: Vec<char> = candidate.chars().collect();
    let cand_lower: Vec<char> = cand_chars.iter().copied().map(fold_char_lower).collect();
    let basename_start = basename_start_char_index(&cand_chars);

    let mut total_score: i64 = 0;
    let mut merged_indices: Vec<usize> = Vec::new();
    for token in &tokens {
        let (token_score, indices) =
            fuzzy_match_lower_token(token, &cand_chars, &cand_lower, basename_start)?;
        total_score = total_score.saturating_add(token_score);
        merged_indices.extend(indices);
    }

    merged_indices.sort_unstable();
    merged_indices.dedup();
    Some(FuzzyMatch {
        score: total_score,
        matched_indices: merged_indices,
    })
}

/// Converts character indices from `FuzzyMatch` into coalesced UTF-8 byte ranges for styled text rendering.
///
/// Safely ignores out-of-bounds indices and coalesces adjacent matched characters into minimal spans.
pub fn char_indices_to_byte_ranges(text: &str, char_indices: &[usize]) -> Vec<Range<usize>> {
    if text.is_empty() || char_indices.is_empty() {
        return Vec::new();
    }

    let mut sorted = char_indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();

    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut target_iter = sorted.into_iter().peekable();
    for (char_idx, (byte_start, ch)) in text.char_indices().enumerate() {
        while let Some(&target) = target_iter.peek() {
            if target < char_idx {
                let _ = target_iter.next();
            } else {
                break;
            }
        }
        if target_iter.peek() == Some(&char_idx) {
            let _ = target_iter.next();
            let byte_end = byte_start.saturating_add(ch.len_utf8());
            if let Some(last) = ranges.last_mut()
                && last.end == byte_start
            {
                last.end = byte_end;
            } else {
                ranges.push(byte_start..byte_end);
            }
        }
    }
    ranges
}

/// Top-level category of a Command Palette search result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteCategory {
    /// An open local or remote terminal Session.
    Session,
    /// A recently closed Session persisted in `session-history.json`.
    History,
    /// A file inside the active Session's local or remote workspace.
    File,
    /// An open GitHub Issue synced into the Tickets Panel.
    Ticket,
    /// An active Artifact, registered WASM Panel, or Artifact loader action.
    Artifact,
    /// A built-in cockpit Quick Action (layout, theme, Keep Alive, refresh, attention).
    Action,
}

impl PaletteCategory {
    /// Short display badge shown beside each Command Palette row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::History => "History",
            Self::File => "File",
            Self::Ticket => "Ticket",
            Self::Artifact => "Artifact",
            Self::Action => "Action",
        }
    }

    /// Ordering key used when displaying default items for an empty query.
    const fn empty_query_rank(self) -> u8 {
        match self {
            Self::Session => 0,
            Self::Action => 1,
            Self::Artifact => 2,
            Self::Ticket => 3,
            Self::File => 4,
            Self::History => 5,
        }
    }
}

/// Optional category filter parsed from a leading prefix character (`>`, `#`, `@`, `/`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PalettePrefixFilter {
    /// Search across every category (empty query shows open Sessions + top Quick Actions).
    #[default]
    All,
    /// `>` — restrict results to Quick Actions (Commands).
    Commands,
    /// `#` — restrict results to synced Tickets.
    Tickets,
    /// `@` — restrict results to open Sessions, unattached live panes, and closed Session history.
    Sessions,
    /// `/` — restrict results to active workspace Files.
    Files,
}

impl PalettePrefixFilter {
    /// Returns `true` when `category` is included by this filter.
    pub const fn matches_category(self, category: PaletteCategory) -> bool {
        match self {
            Self::All => true,
            Self::Commands => matches!(category, PaletteCategory::Action),
            Self::Tickets => matches!(category, PaletteCategory::Ticket),
            Self::Sessions => matches!(
                category,
                PaletteCategory::Session | PaletteCategory::History
            ),
            Self::Files => matches!(category, PaletteCategory::File),
        }
    }

    /// Human-readable active filter pill label, or `None` when searching all categories.
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Commands => Some("> Commands"),
            Self::Tickets => Some("# Tickets"),
            Self::Sessions => Some("@ Sessions"),
            Self::Files => Some("/ Files"),
        }
    }
}

/// Parsed prefix filter and trimmed fuzzy query terms extracted from raw palette input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedPaletteQuery<'a> {
    /// Category filter inferred from the leading prefix glyph, if any.
    pub filter: PalettePrefixFilter,
    /// Trimmed search terms with any leading prefix glyph stripped.
    pub terms: &'a str,
}

/// Parses optional prefix filters (`>` Commands, `#` Tickets, `@` Sessions, `/` Files) from `raw`.
pub fn parse_palette_query(raw: &str) -> ParsedPaletteQuery<'_> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return ParsedPaletteQuery {
            filter: PalettePrefixFilter::All,
            terms: "",
        };
    };

    let filter = match first {
        '>' => PalettePrefixFilter::Commands,
        '#' => PalettePrefixFilter::Tickets,
        '@' => PalettePrefixFilter::Sessions,
        '/' => PalettePrefixFilter::Files,
        _ => {
            return ParsedPaletteQuery {
                filter: PalettePrefixFilter::All,
                terms: trimmed,
            };
        }
    };

    ParsedPaletteQuery {
        filter,
        terms: chars.as_str().trim(),
    }
}

/// Built-in cockpit Quick Actions exposed inside the Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteActionKind {
    /// Spawns a new local terminal Session (`Cmd+N`).
    NewSession,
    /// Opens the searchable Session Tracker & History modal (`Cmd+S`).
    OpenSessionTracker,
    /// Switches the Left Sessions Sidebar between Expanded and Condensed (`Cmd+\`).
    ToggleSidebar,
    /// Toggles the collapsible right drawer (`Cmd+B`).
    ToggleRightDrawer,
    /// Toggles the Tickets tab inside the right drawer (`Cmd+Shift+T`).
    ToggleTicketsPanel,
    /// Opens the 4-column Tickets Kanban board pop-up modal (`Cmd+Shift+K`).
    OpenTicketsKanban,
    /// Toggles the Artifacts tab inside the right drawer (`Cmd+Shift+A`).
    ToggleArtifactsPanel,
    /// Toggles inline animated Buddy sprites in the Left Sidebar.
    ToggleBuddies,
    /// Toggles the optional top-middle Rust -> WASM ambient sliver (`Cmd+Shift+V`).
    ToggleAmbientSliver,
    /// Cycles to the next ambient sliver preset.
    NextAmbientPreset,
    /// Applies one of the built-in `ThemePreset` palettes.
    SetTheme(ThemePreset),
    /// Triggers a full refresh (Tickets, tmux metadata, and active terminal hard redraw) (`Cmd+R`).
    RefreshTickets,
    /// Increases terminal font size by one step (`Cmd+` / `Cmd=`).
    ZoomInTerminal,
    /// Decreases terminal font size by one step (`Cmd-`).
    ZoomOutTerminal,
    /// Resets terminal font size to the default `13 px` (`Cmd+0`).
    ResetTerminalZoom,
    /// Jumps focus to the next Session with unread `NeedsAttention` status.
    JumpNextAttention,
    /// Restores default Panel visibility and right-drawer widths (`Cmd+Shift+0`).
    ResetLayout,
}

/// Artifact and WASM Panel actions surfaced in the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteArtifactAction {
    /// Focuses the Artifacts drawer tab showing the currently active Artifact.
    FocusActive,
    /// Opens a registered custom Rust -> WASM Panel by id.
    OpenRegisteredWasm {
        /// Stable panel identifier registered via MCP `register_wasm_panel`.
        panel_id: String,
    },
    /// Opens the built-in sample Rust -> WASM visualization Artifact.
    OpenSampleWasm,
    /// Opens the built-in sample HTML Artifact.
    OpenSampleHtml,
    /// Opens macOS's native file/folder picker to load an Artifact.
    OpenFilePicker,
    /// Resolves and opens an Artifact URL or path from the clipboard.
    OpenClipboard,
    /// Reloads the currently active Artifact `WKWebView`.
    ReloadActive,
    /// Closes and tears down the currently active Artifact `WKWebView`.
    CloseActive,
}

/// Payload identifying what executing a selected `PaletteItem` should perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteItemKind {
    /// Focuses an existing local or remote Session.
    Session {
        /// Live Session identifier to focus.
        session_id: SessionId,
        /// Current live status rendered as a colored status dot on the row.
        status: SessionStatus,
        /// Whether this Session is currently active in the center Terminal.
        is_active: bool,
    },
    /// Attaches a live unattached `tmux` pane without spawning a duplicate Session.
    AttachUnattachedPane(UnattachedPaneItem),
    /// Reopens a recently closed Session from `session-history.json` (or re-attaches if its `tmux` pane is live).
    ReopenSession(SessionHistoryEntry),
    /// Interacts with an indexed file inside the active Session's workspace.
    File {
        /// Host owning the workspace containing this file.
        host_id: HostId,
        /// Absolute root directory of the indexed workspace on `host_id`.
        root_dir: String,
        /// Workspace-relative POSIX path pasted into the PTY on `Enter`.
        relative_path: String,
        /// `true` when the workspace lives on a remote SSH Host.
        is_remote: bool,
    },
    /// Focuses a Ticket's linked Session or opens its Enter-to-go Dispatch launcher.
    Ticket {
        /// Canonical Ticket identifier (`owner/repo#number`).
        ticket_id: TicketId,
        /// Live Session currently linked to this Ticket, if any.
        linked_session_id: Option<SessionId>,
    },
    /// Opens, focuses, reloads, or closes an Artifact or registered WASM Panel.
    Artifact(PaletteArtifactAction),
    /// Executes a built-in cockpit Quick Action.
    Action(PaletteActionKind),
}

/// Single searchable candidate item projected into the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    /// Stable deduplication identifier for this candidate.
    pub id: String,
    /// Category badge and prefix-filter group.
    pub category: PaletteCategory,
    /// Primary display label matched at highest weight and highlighted on match.
    pub title: String,
    /// Secondary context line matched at medium weight and highlighted on match.
    pub subtitle: String,
    /// Additional space-separated search keywords matched at lower weight.
    pub keywords: String,
    /// Optional compact keyboard shortcut glyph hint rendered on the trailing edge.
    pub shortcut: Option<&'static str>,
    /// Lower numbers sort earlier for empty queries and exact score ties.
    pub default_priority: u32,
    /// Action payload executed when this item is selected.
    pub kind: PaletteItemKind,
}

/// Builds a `Cmd+K` Command Palette item for attaching a live unattached `tmux` pane (`RULE-027`).
pub fn build_attach_pane_palette_item(index: usize, pane: &UnattachedPaneItem) -> PaletteItem {
    let subtitle = format_unattached_pane_subtitle(pane);
    let mut keywords = format!(
        "attach live tmux pane {} {} {}",
        pane.host_id, pane.tmux_pane_id, pane.tmux_window_id
    );
    if let Some(cmd) = pane.current_command.as_deref() {
        keywords.push(' ');
        keywords.push_str(cmd);
    }
    PaletteItem {
        id: format!("attach-pane:{}:{}", pane.host_id, pane.tmux_pane_id),
        category: PaletteCategory::Session,
        title: format!("Attach: {}", pane.title),
        subtitle,
        keywords,
        shortcut: None,
        default_priority: UNATTACHED_PANE_PRIORITY_OFFSET
            .saturating_add(u32::try_from(index).unwrap_or(u32::MAX)),
        kind: PaletteItemKind::AttachUnattachedPane(pane.clone()),
    }
}

/// Builds a `Cmd+K` Command Palette item for reopening a closed Session from `session-history.json` (`RULE-027`).
pub fn build_reopen_session_palette_item(
    index: usize,
    entry: &SessionHistoryEntry,
    now_ms: u64,
) -> PaletteItem {
    let age = format_relative_closed_age(entry.closed_at_ms, now_ms);
    let base_sub = format_history_entry_subtitle(entry);
    let subtitle = format!("{base_sub} · {age}");
    let keywords = format!(
        "reopen history closed session {}",
        history_entry_keywords(entry)
    );
    PaletteItem {
        id: format!(
            "reopen-history:{index}:{}:{}",
            entry.host_id, entry.closed_at_ms
        ),
        category: PaletteCategory::History,
        title: format!("Reopen: {}", entry.title),
        subtitle,
        keywords,
        shortcut: None,
        default_priority: REOPEN_HISTORY_PRIORITY_OFFSET
            .saturating_add(u32::try_from(index).unwrap_or(u32::MAX)),
        kind: PaletteItemKind::ReopenSession(entry.clone()),
    }
}

/// Ranked Command Palette candidate paired with its score and character highlight indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedPaletteItem {
    /// Matched candidate item.
    pub item: PaletteItem,
    /// Combined fuzzy score (higher ranks earlier; `0` for unfiltered empty queries).
    pub score: i64,
    /// Sorted Unicode scalar indices matched inside `item.title`.
    pub title_matched_indices: Vec<usize>,
    /// Sorted Unicode scalar indices matched inside `item.subtitle`.
    pub subtitle_matched_indices: Vec<usize>,
}

/// Lazily prepared character vectors for one searchable field so non-matching items allocate nothing.
struct PreparedField {
    /// Original Unicode scalar values preserving case for camelCase boundary checks.
    chars: Vec<char>,
    /// Lowercased Unicode scalar values aligned 1:1 with `chars`.
    lower: Vec<char>,
    /// Starting index of the filename basename after the final path separator.
    basename_start: usize,
}

impl PreparedField {
    /// Builds character vectors for `text` on first use.
    fn from_str(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let lower: Vec<char> = chars.iter().copied().map(fold_char_lower).collect();
        let basename_start = basename_start_char_index(&chars);
        Self {
            chars,
            lower,
            basename_start,
        }
    }
}

/// Lightweight scored reference avoiding `PaletteItem` clones until the top `max_results` winners are selected.
struct ScoredCandidate {
    /// Index into the caller's `items` slice.
    item_index: usize,
    /// Combined multi-token fuzzy score.
    score: i64,
    /// Sorted Unicode scalar indices matched inside `item.title`.
    title_matched_indices: Vec<usize>,
    /// Sorted Unicode scalar indices matched inside `item.subtitle`.
    subtitle_matched_indices: Vec<usize>,
}

/// Splits `query` on whitespace and lowercases each token for shared multi-field fuzzy scoring (`RULE-027`).
pub(crate) fn tokenize_query_lower(query: &str) -> Vec<Vec<char>> {
    query
        .split_whitespace()
        .map(|token| token.chars().map(fold_char_lower).collect())
        .collect()
}

/// Scores pre-lowercased query `tokens` against `(title, subtitle, keywords)`, lazily preparing fields only after zero-alloc subsequence checks succeed (`RULE-027`).
pub(crate) fn score_text_fields(
    tokens: &[Vec<char>],
    title: &str,
    subtitle: &str,
    keywords: &str,
) -> Option<(i64, Vec<usize>, Vec<usize>)> {
    if tokens.is_empty() {
        return Some((0, Vec::new(), Vec::new()));
    }

    let mut title_field: Option<PreparedField> = None;
    let mut subtitle_field: Option<PreparedField> = None;
    let mut keyword_field: Option<PreparedField> = None;

    let mut total_score: i64 = 0;
    let mut title_indices: Vec<usize> = Vec::new();
    let mut subtitle_indices: Vec<usize> = Vec::new();

    for token in tokens {
        if !title.is_empty() && is_subsequence_of_str(token, title) {
            let field = title_field.get_or_insert_with(|| PreparedField::from_str(title));
            if let Some((score, indices)) =
                fuzzy_match_lower_token(token, &field.chars, &field.lower, field.basename_start)
            {
                total_score = total_score
                    .saturating_add(score)
                    .saturating_add(TITLE_MATCH_BONUS);
                title_indices.extend(indices);
                continue;
            }
        }

        if !subtitle.is_empty() && is_subsequence_of_str(token, subtitle) {
            let field = subtitle_field.get_or_insert_with(|| PreparedField::from_str(subtitle));
            if let Some((score, indices)) =
                fuzzy_match_lower_token(token, &field.chars, &field.lower, field.basename_start)
            {
                total_score = total_score
                    .saturating_add((score / SUBTITLE_MATCH_DIVISOR).max(MIN_POSITIVE_TOKEN_SCORE));
                subtitle_indices.extend(indices);
                continue;
            }
        }

        if !keywords.is_empty() && is_subsequence_of_str(token, keywords) {
            let field = keyword_field.get_or_insert_with(|| PreparedField::from_str(keywords));
            if let Some((score, _)) = fuzzy_match_lower_token(token, &field.chars, &field.lower, 0)
            {
                total_score = total_score
                    .saturating_add((score / KEYWORD_MATCH_DIVISOR).max(MIN_POSITIVE_TOKEN_SCORE));
                continue;
            }
        }

        return None;
    }

    title_indices.sort_unstable();
    title_indices.dedup();
    subtitle_indices.sort_unstable();
    subtitle_indices.dedup();

    Some((total_score, title_indices, subtitle_indices))
}

/// Scores a single `PaletteItem` against pre-lowercased query `tokens`, applying a mild penalty to `History` rows so generic prefixes keep live items on top.
fn score_palette_item(
    tokens: &[Vec<char>],
    item: &PaletteItem,
    item_index: usize,
) -> Option<ScoredCandidate> {
    let (mut score, title_matched_indices, subtitle_matched_indices) =
        score_text_fields(tokens, &item.title, &item.subtitle, &item.keywords)?;
    if item.category == PaletteCategory::History {
        score = score
            .saturating_sub(HISTORY_CATEGORY_SCORE_PENALTY)
            .max(MIN_POSITIVE_TOKEN_SCORE);
    }

    Some(ScoredCandidate {
        item_index,
        score,
        title_matched_indices,
        subtitle_matched_indices,
    })
}

/// Filters, scores, sorts, and caps `items` for `raw_query`.
///
/// With an empty query and no prefix filter, surfaces open Sessions followed by top Quick Actions.
/// With an explicit prefix filter and empty terms (`>`, `#`, `@`, `/`), lists that category in default order.
pub fn rank_palette_items(
    raw_query: &str,
    items: &[PaletteItem],
    max_results: usize,
) -> Vec<RankedPaletteItem> {
    if max_results == 0 {
        return Vec::new();
    }

    let parsed = parse_palette_query(raw_query);
    let tokens = tokenize_query_lower(parsed.terms);

    if tokens.is_empty() {
        let mut default_indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let included = match parsed.filter {
                    PalettePrefixFilter::All => {
                        matches!(
                            item.category,
                            PaletteCategory::Session | PaletteCategory::Action
                        )
                    }
                    other => other.matches_category(item.category),
                };
                included.then_some(idx)
            })
            .collect();

        default_indices.sort_by(|&a_idx, &b_idx| {
            let a = &items[a_idx];
            let b = &items[b_idx];
            a.category
                .empty_query_rank()
                .cmp(&b.category.empty_query_rank())
                .then_with(|| a.default_priority.cmp(&b.default_priority))
                .then_with(|| a.title.cmp(&b.title))
        });
        default_indices.truncate(max_results);
        return default_indices
            .into_iter()
            .map(|idx| RankedPaletteItem {
                item: items[idx].clone(),
                score: 0,
                title_matched_indices: Vec::new(),
                subtitle_matched_indices: Vec::new(),
            })
            .collect();
    }

    let mut scored: Vec<ScoredCandidate> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| parsed.filter.matches_category(item.category))
        .filter_map(|(idx, item)| score_palette_item(&tokens, item, idx))
        .collect();

    scored.sort_by(|a, b| {
        let item_a = &items[a.item_index];
        let item_b = &items[b.item_index];
        b.score
            .cmp(&a.score)
            .then_with(|| item_a.default_priority.cmp(&item_b.default_priority))
            .then_with(|| item_a.title.cmp(&item_b.title))
    });
    scored.truncate(max_results);
    scored
        .into_iter()
        .map(|winner| RankedPaletteItem {
            item: items[winner.item_index].clone(),
            score: winner.score,
            title_matched_indices: winner.title_matched_indices,
            subtitle_matched_indices: winner.subtitle_matched_indices,
        })
        .collect()
}

/// High-level outcome produced by routing one keyboard event through `PaletteInputState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteKeyAction {
    /// Close the active searchable modal (`Esc`, `Cmd+K` for Command Palette, or `Cmd+S` for Session Tracker) and restore terminal focus.
    Dismiss,
    /// Move selection upward (`Up` or `Ctrl+P`).
    SelectPrev,
    /// Move selection downward (`Down` or `Ctrl+N`).
    SelectNext,
    /// Run the selected item's primary action (`Enter`).
    ExecutePrimary,
    /// Run the selected item's secondary action (`Shift+Enter`, e.g., open local file in Artifacts or system `open`).
    ExecuteSecondary,
    /// Copy the selected item's path/text or highlighted query text (`Cmd+C`).
    CopySelected,
    /// Paste clipboard text into the query input (`Cmd+V`).
    PasteClipboard,
    /// Query text changed and results must be re-ranked.
    QueryChanged,
    /// Query highlight state changed (`Cmd+A`) requiring a repaint without re-ranking results.
    SelectionHighlightChanged,
    /// Event was absorbed while the palette is open so zero keystrokes leak to the PTY.
    Consumed,
    /// Plain `Cmd+Q` allowed through so macOS app termination still works.
    PassThroughQuit,
}

/// Pure-Rust query editor and list selection state machine for the Command Palette modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteInputState {
    /// Single-line search query currently typed into the palette input.
    query: String,
    /// Whether the entire query text is selected (`Cmd+A`) so the next edit replaces it.
    selected_all: bool,
    /// Zero-based highlighted row index inside the current ranked result list.
    selected_index: usize,
}

impl PaletteInputState {
    /// Creates an empty Command Palette input state with selection at row `0`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the raw query string currently entered in the palette input.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Returns the parsed prefix filter and trimmed terms for the current query.
    pub fn parsed_query(&self) -> ParsedPaletteQuery<'_> {
        parse_palette_query(&self.query)
    }

    /// Returns `true` when the entire query input is selected (`Cmd+A`).
    pub const fn is_all_selected(&self) -> bool {
        self.selected_all
    }

    /// Returns the currently highlighted result row index.
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Clamps `selected_index` into `0..result_count` after results change.
    pub fn clamp_selection(&mut self, result_count: usize) {
        if result_count == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= result_count {
            self.selected_index = result_count - 1;
        }
    }

    /// Replaces the query with `text` (sanitized and capped) and resets row selection to `0`.
    pub fn set_query(&mut self, text: &str) {
        self.query.clear();
        self.selected_all = false;
        self.push_sanitized(text);
        self.selected_index = 0;
    }

    /// Clears the query text and resets row selection to `0`.
    pub fn clear(&mut self) {
        self.query.clear();
        self.selected_all = false;
        self.selected_index = 0;
    }

    /// Inserts sanitized single-line clipboard text into the query, replacing everything if all-selected.
    pub fn paste(&mut self, text: &str) -> bool {
        let before = self.query.clone();
        let had_select_all = self.selected_all;
        if self.selected_all {
            self.query.clear();
            self.selected_all = false;
        }
        self.push_sanitized(text);
        let changed = self.query != before || had_select_all;
        if changed {
            self.selected_index = 0;
        }
        changed
    }

    /// Moves `selected_index` by `delta` with wrap-around across `result_count` rows.
    pub fn move_selection(&mut self, delta: isize, result_count: usize) {
        if result_count == 0 {
            self.selected_index = 0;
            return;
        }
        let current = self.selected_index.min(result_count - 1);
        if delta < 0 {
            let steps = delta.unsigned_abs() % result_count;
            self.selected_index = (current + result_count - steps) % result_count;
        } else {
            let steps = (delta as usize) % result_count;
            self.selected_index = (current + steps) % result_count;
        }
    }

    /// Routes one keyboard event while the Command Palette is open, guaranteeing zero leakage to the PTY.
    pub fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        modifiers: KeyModifiers,
        result_count: usize,
    ) -> PaletteKeyAction {
        self.handle_key_with_dismiss_key(key, key_char, modifiers, result_count, "k")
    }

    /// Routes one keyboard event for a searchable modal whose toggle chord is `Cmd+<dismiss_cmd_key>`, guaranteeing zero leakage to the PTY (`RULE-027`).
    pub fn handle_key_with_dismiss_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        modifiers: KeyModifiers,
        result_count: usize,
        dismiss_cmd_key: &str,
    ) -> PaletteKeyAction {
        if modifiers.platform {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
                if key.eq_ignore_ascii_case("q") {
                    return PaletteKeyAction::PassThroughQuit;
                }
                if key.eq_ignore_ascii_case(dismiss_cmd_key) {
                    return PaletteKeyAction::Dismiss;
                }
                if key.eq_ignore_ascii_case("c") {
                    return PaletteKeyAction::CopySelected;
                }
                if key.eq_ignore_ascii_case("v") {
                    return PaletteKeyAction::PasteClipboard;
                }
                if key.eq_ignore_ascii_case("a") {
                    let next = !self.query.is_empty();
                    if self.selected_all != next {
                        self.selected_all = next;
                        return PaletteKeyAction::SelectionHighlightChanged;
                    }
                    return PaletteKeyAction::Consumed;
                }
                if key == "backspace" {
                    if !self.query.is_empty() || self.selected_all {
                        self.clear();
                        return PaletteKeyAction::QueryChanged;
                    }
                    return PaletteKeyAction::Consumed;
                }
            }
            return PaletteKeyAction::Consumed;
        }

        if modifiers.control && !modifiers.alt {
            if key.eq_ignore_ascii_case("n") {
                self.move_selection(1, result_count);
                return PaletteKeyAction::SelectNext;
            }
            if key.eq_ignore_ascii_case("p") {
                self.move_selection(-1, result_count);
                return PaletteKeyAction::SelectPrev;
            }
            if key.eq_ignore_ascii_case("u") {
                if !self.query.is_empty() || self.selected_all {
                    self.clear();
                    return PaletteKeyAction::QueryChanged;
                }
                return PaletteKeyAction::Consumed;
            }
            if key.eq_ignore_ascii_case("w") {
                if self.delete_last_word() {
                    return PaletteKeyAction::QueryChanged;
                }
                return PaletteKeyAction::Consumed;
            }
            return PaletteKeyAction::Consumed;
        }

        if modifiers.alt && !modifiers.control && key == "backspace" {
            if self.delete_last_word() {
                return PaletteKeyAction::QueryChanged;
            }
            return PaletteKeyAction::Consumed;
        }

        if !modifiers.control && !modifiers.alt {
            match key {
                "escape" => return PaletteKeyAction::Dismiss,
                "enter" => {
                    self.selected_all = false;
                    return if modifiers.shift {
                        PaletteKeyAction::ExecuteSecondary
                    } else {
                        PaletteKeyAction::ExecutePrimary
                    };
                }
                "up" => {
                    self.move_selection(-1, result_count);
                    return PaletteKeyAction::SelectPrev;
                }
                "down" => {
                    self.move_selection(1, result_count);
                    return PaletteKeyAction::SelectNext;
                }
                "backspace" => {
                    if self.selected_all {
                        self.clear();
                        return PaletteKeyAction::QueryChanged;
                    }
                    if self.query.pop().is_some() {
                        self.selected_index = 0;
                        return PaletteKeyAction::QueryChanged;
                    }
                    return PaletteKeyAction::Consumed;
                }
                "delete" => {
                    if self.selected_all {
                        self.clear();
                        return PaletteKeyAction::QueryChanged;
                    }
                    return PaletteKeyAction::Consumed;
                }
                "space" => {
                    let before = self.query.len();
                    let had_sel = self.selected_all;
                    if self.selected_all {
                        self.query.clear();
                        self.selected_all = false;
                    }
                    self.push_sanitized(" ");
                    if self.query.len() != before || had_sel {
                        self.selected_index = 0;
                        return PaletteKeyAction::QueryChanged;
                    }
                    return PaletteKeyAction::Consumed;
                }
                _ => {}
            }
        }

        if !modifiers.control
            && let Some(ch) = key_char
            && !ch.is_empty()
            && ch.chars().all(|c| !c.is_control())
        {
            let before = self.query.clone();
            let had_sel = self.selected_all;
            if self.selected_all {
                self.query.clear();
                self.selected_all = false;
            }
            self.push_sanitized(ch);
            if self.query != before || had_sel {
                self.selected_index = 0;
                return PaletteKeyAction::QueryChanged;
            }
        }

        PaletteKeyAction::Consumed
    }

    /// Appends non-control characters from `raw` while enforcing `MAX_PALETTE_QUERY_CHARS`.
    fn push_sanitized(&mut self, raw: &str) {
        let current_len = self.query.chars().count();
        let remaining = MAX_PALETTE_QUERY_CHARS.saturating_sub(current_len);
        if remaining == 0 {
            return;
        }
        for ch in raw.chars().filter(|c| !c.is_control()).take(remaining) {
            self.query.push(ch);
        }
    }

    /// Deletes the trailing word or path segment and resets row selection to `0`, returning `true` if modified.
    fn delete_last_word(&mut self) -> bool {
        if self.selected_all {
            self.clear();
            return true;
        }
        if self.query.is_empty() {
            return false;
        }
        let before_len = self.query.len();
        while let Some(ch) = self.query.chars().next_back() {
            if ch.is_whitespace() || ch == '/' {
                self.query.pop();
            } else {
                break;
            }
        }
        while let Some(ch) = self.query.chars().next_back() {
            if ch.is_whitespace() || ch == '/' {
                break;
            }
            self.query.pop();
        }
        if self.query.len() != before_len {
            self.selected_index = 0;
            true
        } else {
            false
        }
    }
}
