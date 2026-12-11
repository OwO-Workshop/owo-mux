use std::collections::HashSet;
use std::ops::Range;

use crate::domain::{HostId, SessionId, SessionStatus, TicketId};
use crate::input::KeyModifiers;
use crate::owo_ui::OwOUiSurface;
use crate::session_history::{
    SessionHistoryEntry, UnattachedPaneItem, format_history_entry_subtitle,
    format_relative_closed_age, format_unattached_pane_subtitle, history_entry_keywords,
};
use crate::simd;
use crate::terminal::TerminalSnapshot;
use crate::theme::ThemePreset;

/// Base `default_priority` offset placing unattached live `tmux` panes after already-open Sessions in `Cmd+K` (10,000 leaves room for any realistic live session count) (`PROG-051`).
const UNATTACHED_PANE_PRIORITY_OFFSET: u32 = 10_000;
/// Base `default_priority` offset placing closed Session history items after live panes under `@ Sessions` (20,000 separates live panes from history cleanly) (`PROG-051`).
const REOPEN_HISTORY_PRIORITY_OFFSET: u32 = 20_000;
/// Base `default_priority` offset placing live Session terminal text snapshots after History on score ties (`PROG-051`).
const TERMINAL_TEXT_PRIORITY_OFFSET: u32 = 30_000;
/// Ranking penalty subtracted from `PaletteCategory::History` matches in `Cmd+K` (`PROG-051`).
const HISTORY_CATEGORY_SCORE_PENALTY: i64 = TITLE_MATCH_BONUS;
/// Mild ranking penalty subtracted from `PaletteCategory::TerminalText` matches (`PROG-051`).
const TERMINAL_TEXT_CATEGORY_SCORE_PENALTY: i64 = TITLE_MATCH_BONUS / 2;

/// Maximum deduplicated recent terminal lines indexed per open Session when opening `Cmd+K` (`PROG-051`).
pub const MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION: usize = 100;
/// Global cap on `PaletteCategory::TerminalText` items across all open Sessions so `Cmd+K` opens in `< 5 ms` (`PROG-051`).
pub const MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS: usize = 1_000;
/// Maximum Unicode scalar count kept per indexed terminal line snippet (`140` fits wide errors/paths without bloating DP alignment) (`PROG-051`).
pub const MAX_TERMINAL_SNAPSHOT_LINE_CHARS: usize = 140;
/// Minimum non-whitespace character count required for a terminal line to be indexed (`3` filters out single prompt glyphs and tiny fragments) (`PROG-051`).
const MIN_TERMINAL_SNAPSHOT_LINE_CHARS: usize = 3;

/// Default maximum number of ranked results shown in the Command Palette list (`PROG-051`).
pub const DEFAULT_MAX_PALETTE_RESULTS: usize = 50;
/// Maximum number of Unicode scalar values accepted in the Command Palette query input.
pub const MAX_PALETTE_QUERY_CHARS: usize = 256;
/// Maximum token length scored with the full dynamic-programming alignment matrix before falling back to greedy subsequence matching.
const MAX_SCORED_TOKEN_CHARS: usize = 64;
/// Maximum candidate length scored with the full dynamic-programming alignment matrix before falling back to greedy subsequence matching.
const MAX_SCORED_CANDIDATE_CHARS: usize = 512;
/// Sentinel score representing an unreachable `i32` dynamic-programming state without risking signed overflow.
const NEG_INF_DP_SCORE: i32 = i32::MIN / 4;
/// Reachability threshold separating valid `i32` DP scores from `NEG_INF_DP_SCORE`.
const NEG_INF_DP_THRESHOLD: i32 = NEG_INF_DP_SCORE / 2;

/// Base reward granted for each matched query character (`i32` DP scale).
const SCORE_CHAR_MATCH_DP: i32 = 16;
/// Bonus awarded when a query character immediately follows the previous matched character (`i32` DP scale).
const SCORE_CONSECUTIVE_BONUS_DP: i32 = 32;
/// Bonus awarded when a match begins at index 0 or immediately after a word separator (`i32` DP scale).
const SCORE_WORD_BOUNDARY_BONUS_DP: i32 = 28;
/// Bonus awarded when a match begins immediately after a path separator (`i32` DP scale).
const SCORE_PATH_SEPARATOR_BONUS_DP: i32 = 32;
/// Bonus awarded when a match hits a camelCase transition (`i32` DP scale).
const SCORE_CAMEL_CASE_BONUS_DP: i32 = 20;
/// Bonus awarded for matching the first character of a file path's basename (`i32` DP scale).
const SCORE_BASENAME_START_BONUS_DP: i32 = 36;
/// Bonus awarded for each subsequent character matched inside a file path's basename (`i32` DP scale).
const SCORE_BASENAME_CHAR_BONUS_DP: i32 = 12;
/// Penalty applied when starting a non-consecutive gap between two matched characters (`i32` DP scale).
const PENALTY_GAP_START_DP: i32 = 8;
/// Per-character extension penalty for longer unmatched gaps between matched characters (`i32` DP scale).
const PENALTY_GAP_EXTENSION_DP: i32 = 1;
/// Per-character leading offset penalty before the first matched character (`i32` DP scale).
const PENALTY_LEADING_CHAR_DP: i32 = 1;
/// Upper bound on the leading-offset penalty so deep matches remain comparable to shorter ones (`i32` DP scale).
const MAX_LEADING_PENALTY_DP: i32 = 18;

/// Bonus awarded when a token matches a contiguous prefix of the candidate or its filename basename.
const SCORE_EXACT_PREFIX_BONUS: i64 = 48;
/// Bonus awarded when a token equals the entire candidate or its entire filename basename.
const SCORE_EXACT_MATCH_BONUS: i64 = 96;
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

/// Pre-lowercased query token carrying both Unicode scalars and an optional ASCII byte fast path.
pub(crate) struct QueryToken {
    /// Lowercased Unicode scalar values aligned 1:1 with the input token.
    chars: Vec<char>,
    /// Lowercased ASCII bytes when every scalar in the token is ASCII (`< 0x80`).
    ascii_lower: Option<Vec<u8>>,
    /// `true` when an ASCII token contains `'i'` or `'k'` (the only ASCII letters reachable via non-ASCII `char::to_lowercase()`: `U+0130` and `U+212A`).
    has_unicode_ascii_fold_target: bool,
}

impl QueryToken {
    /// Builds a `QueryToken` from one whitespace-delimited query term.
    fn from_str(token: &str) -> Self {
        let chars: Vec<char> = token.chars().map(fold_char_lower).collect();
        let ascii_lower = if chars.iter().all(char::is_ascii) {
            Some(chars.iter().map(|&ch| ch as u8).collect::<Vec<u8>>())
        } else {
            None
        };
        let has_unicode_ascii_fold_target = ascii_lower
            .as_deref()
            .is_some_and(|bytes| bytes.iter().any(|&b| b == b'i' || b == b'k'));
        Self {
            chars,
            ascii_lower,
            has_unicode_ascii_fold_target,
        }
    }
}

/// Searchable field matched by a query token during multi-token pre-filtering.
#[derive(Clone, Copy)]
enum MatchedField {
    /// Primary display title.
    Title,
    /// Secondary subtitle line.
    Subtitle,
    /// Hidden search keywords.
    Keywords,
}

/// Reusable scratch buffers hoisted across candidates in `rank_palette_items` to avoid per-candidate `Vec` allocations.
#[derive(Default)]
struct FuzzyScratch {
    /// Reused lowercased ASCII bytes for the ASCII candidate fast path.
    cand_lower_bytes: Vec<u8>,
    /// Reused original Unicode scalars for non-ASCII candidates.
    cand_chars: Vec<char>,
    /// Reused lowercased Unicode scalars aligned 1:1 with `cand_chars`.
    cand_lower_chars: Vec<char>,
    /// Per-position structural bonuses (`i32`) for the current candidate.
    bonuses: Vec<i32>,
    /// Previous DP row best match scores per candidate column.
    prev_match_score: Vec<i32>,
    /// Current DP row best match scores per candidate column.
    curr_match_score: Vec<i32>,
    /// Previous DP row best open-gap scores per candidate column.
    prev_open_gap_score: Vec<i32>,
    /// Current DP row best open-gap scores per candidate column.
    curr_open_gap_score: Vec<i32>,
    /// Previous DP row column index where each best open gap originated.
    prev_open_gap_pos: Vec<u16>,
    /// Current DP row column index where each best open gap originated.
    curr_open_gap_pos: Vec<u16>,
    /// Flattened `token_len * candidate_len` backtrack table storing prior matched column indices.
    prev_match: Vec<u16>,
    /// Reusable buffer storing winning field assignments for multi-token queries.
    matched_fields: Vec<MatchedField>,
    /// Reusable buffer storing one token's backtracked character indices.
    token_indices: Vec<usize>,
    /// Reusable buffer accumulating matched character indices inside `item.title`.
    title_indices: Vec<usize>,
    /// Reusable buffer accumulating matched character indices inside `item.subtitle`.
    subtitle_indices: Vec<usize>,
}

impl FuzzyScratch {
    /// Ensures rolling 2-row DP slices and `prev_match` cover `(token_len, candidate_len)` without reallocating once warm.
    fn ensure_dp_capacity(&mut self, token_len: usize, candidate_len: usize) {
        if self.prev_match_score.len() < candidate_len {
            self.prev_match_score
                .resize(candidate_len, NEG_INF_DP_SCORE);
        }
        if self.curr_match_score.len() < candidate_len {
            self.curr_match_score
                .resize(candidate_len, NEG_INF_DP_SCORE);
        }
        if self.prev_open_gap_score.len() < candidate_len {
            self.prev_open_gap_score
                .resize(candidate_len, NEG_INF_DP_SCORE);
        }
        if self.curr_open_gap_score.len() < candidate_len {
            self.curr_open_gap_score
                .resize(candidate_len, NEG_INF_DP_SCORE);
        }
        if self.prev_open_gap_pos.len() < candidate_len {
            self.prev_open_gap_pos.resize(candidate_len, 0);
        }
        if self.curr_open_gap_pos.len() < candidate_len {
            self.curr_open_gap_pos.resize(candidate_len, 0);
        }
        let total_cells = token_len.saturating_mul(candidate_len);
        if self.prev_match.len() < total_cells {
            self.prev_match.resize(total_cells, 0);
        }
    }
}

/// Maps a single Unicode scalar to its primary lowercase character so candidate char-index alignment stays 1:1.
#[inline]
fn fold_char_lower(ch: char) -> char {
    if ch.is_ascii() {
        ch.to_ascii_lowercase()
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    }
}

/// Returns the starting character index of the filename basename after the last path separator, or `0` when none exists.
fn basename_start_char_index(chars: &[char]) -> usize {
    chars
        .iter()
        .rposition(|&ch| ch == '/' || ch == '\\')
        .map_or(0, |sep| sep.saturating_add(1))
}

/// Returns the starting byte/char index of the filename basename for an ASCII path, or `0` when none exists.
#[inline]
fn basename_start_ascii_index(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|&byte| byte == b'/' || byte == b'\\')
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

/// NEON-accelerated subsequence pre-filter using ASCII byte scanning when sound, with exact Unicode fallback.
#[inline]
fn is_subsequence_token(token: &QueryToken, text: &str) -> bool {
    if let Some(needle_ascii) = token.ascii_lower.as_deref() {
        if simd::is_ascii_subsequence_ci(needle_ascii, text.as_bytes()) {
            return true;
        }
        if !token.has_unicode_ascii_fold_target || text.is_ascii() {
            return false;
        }
    }
    is_subsequence_of_str(&token.chars, text)
}

/// Computes the per-position structural bonus for matching `cand_chars[j]`.
fn position_bonus(cand_chars: &[char], j: usize, basename_start: usize) -> i32 {
    let mut bonus = SCORE_CHAR_MATCH_DP;
    if j == 0 {
        bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS_DP);
    } else if let (Some(&prev), Some(&curr)) = (cand_chars.get(j - 1), cand_chars.get(j)) {
        if prev == '/' || prev == '\\' {
            bonus = bonus.saturating_add(SCORE_PATH_SEPARATOR_BONUS_DP);
        } else if matches!(prev, '_' | '-' | '.' | ':' | ' ' | '\t') {
            bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS_DP);
        } else if prev.is_lowercase() && curr.is_uppercase() {
            bonus = bonus.saturating_add(SCORE_CAMEL_CASE_BONUS_DP);
        }
    }

    if basename_start > 0 {
        if j == basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_START_BONUS_DP);
        } else if j > basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_CHAR_BONUS_DP);
        }
    }
    bonus
}

/// Computes the per-position structural bonus for matching ASCII byte `cand_bytes[j]`.
#[inline]
fn position_bonus_ascii(cand_bytes: &[u8], j: usize, basename_start: usize) -> i32 {
    let mut bonus = SCORE_CHAR_MATCH_DP;
    if j == 0 {
        bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS_DP);
    } else if let (Some(&prev), Some(&curr)) = (cand_bytes.get(j - 1), cand_bytes.get(j)) {
        if prev == b'/' || prev == b'\\' {
            bonus = bonus.saturating_add(SCORE_PATH_SEPARATOR_BONUS_DP);
        } else if matches!(prev, b'_' | b'-' | b'.' | b':' | b' ' | b'\t') {
            bonus = bonus.saturating_add(SCORE_WORD_BOUNDARY_BONUS_DP);
        } else if prev.is_ascii_lowercase() && curr.is_ascii_uppercase() {
            bonus = bonus.saturating_add(SCORE_CAMEL_CASE_BONUS_DP);
        }
    }

    if basename_start > 0 {
        if j == basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_START_BONUS_DP);
        } else if j > basename_start {
            bonus = bonus.saturating_add(SCORE_BASENAME_CHAR_BONUS_DP);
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

/// Scores one oversized token or candidate greedily into `out_indices`, shared by ASCII and Unicode paths (`RULE-027`).
fn greedy_fallback_into<T: Copy + Eq>(
    token_lower: &[T],
    cand_lower: &[T],
    basename_start: usize,
    bonus_at: impl Fn(usize) -> i64,
    out_indices: &mut Vec<usize>,
) -> Option<i64> {
    out_indices.clear();
    let mut score: i64 = 0;
    let mut prev_pos: Option<usize> = None;
    let mut search_from = 0usize;

    for &needle in token_lower {
        let found_rel = cand_lower
            .get(search_from..)?
            .iter()
            .position(|&elem| elem == needle)?;
        let pos = search_from.saturating_add(found_rel);
        score = score.saturating_add(bonus_at(pos));
        if let Some(prev) = prev_pos {
            if pos == prev.saturating_add(1) {
                score = score.saturating_add(i64::from(SCORE_CONSECUTIVE_BONUS_DP));
            } else {
                let gap = pos.saturating_sub(prev).saturating_sub(1) as i64;
                let penalty = i64::from(PENALTY_GAP_START_DP).saturating_add(
                    gap.saturating_sub(1)
                        .saturating_mul(i64::from(PENALTY_GAP_EXTENSION_DP)),
                );
                score = score.saturating_sub(penalty);
            }
        } else {
            let relative_lead = if basename_start > 0 && pos >= basename_start {
                pos.saturating_sub(basename_start)
            } else {
                pos
            };
            let lead_penalty = (relative_lead as i64)
                .saturating_mul(i64::from(PENALTY_LEADING_CHAR_DP))
                .min(i64::from(MAX_LEADING_PENALTY_DP));
            score = score.saturating_sub(lead_penalty);
        }
        out_indices.push(pos);
        prev_pos = Some(pos);
        search_from = pos.saturating_add(1);
    }

    Some(finalize_token_score(
        score,
        out_indices,
        token_lower.len(),
        cand_lower.len(),
        basename_start,
    ))
}

/// Runs exact 2-row `i32` affine-gap DP using pre-populated `scratch.bonuses` and writes backtracked indices into `scratch.token_indices` (`RULE-027`).
fn run_affine_dp_into<T: Copy + Eq>(
    token_lower: &[T],
    cand_lower: &[T],
    basename_start: usize,
    scratch: &mut FuzzyScratch,
) -> Option<i64> {
    let token_len = token_lower.len();
    let candidate_len = cand_lower.len();
    debug_assert!(candidate_len <= usize::from(u16::MAX));
    scratch.ensure_dp_capacity(token_len, candidate_len);

    let bonuses = &scratch.bonuses[..candidate_len];
    let first_needle = token_lower[0];
    for (j, &cand_elem) in cand_lower.iter().enumerate() {
        if cand_elem == first_needle {
            let relative_lead = if basename_start > 0 && j >= basename_start {
                j.saturating_sub(basename_start)
            } else {
                j
            };
            let lead_penalty = (relative_lead as i32)
                .saturating_mul(PENALTY_LEADING_CHAR_DP)
                .min(MAX_LEADING_PENALTY_DP);
            scratch.prev_match_score[j] = bonuses[j].saturating_sub(lead_penalty);
        } else {
            scratch.prev_match_score[j] = NEG_INF_DP_SCORE;
        }

        if token_len > 1 {
            if j == 0 {
                scratch.prev_open_gap_score[0] = NEG_INF_DP_SCORE;
                scratch.prev_open_gap_pos[0] = 0;
            } else {
                let mut gap_best = NEG_INF_DP_SCORE;
                let mut gap_best_pos = 0u16;
                let prev_gap = scratch.prev_open_gap_score[j - 1];
                if prev_gap > NEG_INF_DP_THRESHOLD {
                    gap_best = prev_gap.saturating_sub(PENALTY_GAP_EXTENSION_DP);
                    gap_best_pos = scratch.prev_open_gap_pos[j - 1];
                }
                let prev_match_val = scratch.prev_match_score[j - 1];
                if prev_match_val > NEG_INF_DP_THRESHOLD {
                    let start_gap = prev_match_val.saturating_sub(PENALTY_GAP_START_DP);
                    if start_gap >= gap_best {
                        gap_best = start_gap;
                        gap_best_pos = (j - 1) as u16;
                    }
                }
                scratch.prev_open_gap_score[j] = gap_best;
                scratch.prev_open_gap_pos[j] = gap_best_pos;
            }
        }
    }

    for (i, &needle) in token_lower.iter().enumerate().skip(1) {
        let row_offset = i.saturating_mul(candidate_len);
        scratch.curr_open_gap_score[i] = NEG_INF_DP_SCORE;
        scratch.curr_open_gap_pos[i] = 0;

        for j in i..candidate_len {
            let idx = row_offset.saturating_add(j);
            if cand_lower[j] == needle {
                let mut chosen_score = NEG_INF_DP_SCORE;
                let mut chosen_prev = 0u16;

                let consec_prev = scratch.prev_match_score[j - 1];
                if consec_prev > NEG_INF_DP_THRESHOLD {
                    chosen_score = consec_prev
                        .saturating_add(bonuses[j])
                        .saturating_add(SCORE_CONSECUTIVE_BONUS_DP);
                    chosen_prev = (j - 1) as u16;
                }

                let gap_prev = scratch.prev_open_gap_score[j - 1];
                if gap_prev > NEG_INF_DP_THRESHOLD {
                    let gap_candidate = gap_prev.saturating_add(bonuses[j]);
                    if gap_candidate > chosen_score {
                        chosen_score = gap_candidate;
                        chosen_prev = scratch.prev_open_gap_pos[j - 1];
                    }
                }

                if chosen_score > NEG_INF_DP_THRESHOLD {
                    scratch.curr_match_score[j] = chosen_score;
                    scratch.prev_match[idx] = chosen_prev;
                } else {
                    scratch.curr_match_score[j] = NEG_INF_DP_SCORE;
                }
            } else {
                scratch.curr_match_score[j] = NEG_INF_DP_SCORE;
            }

            if j > i {
                let mut gap_best = NEG_INF_DP_SCORE;
                let mut gap_best_pos = 0u16;
                let left_gap = scratch.curr_open_gap_score[j - 1];
                if left_gap > NEG_INF_DP_THRESHOLD {
                    gap_best = left_gap.saturating_sub(PENALTY_GAP_EXTENSION_DP);
                    gap_best_pos = scratch.curr_open_gap_pos[j - 1];
                }
                let left_match = scratch.curr_match_score[j - 1];
                if left_match > NEG_INF_DP_THRESHOLD {
                    let start_gap = left_match.saturating_sub(PENALTY_GAP_START_DP);
                    if start_gap >= gap_best {
                        gap_best = start_gap;
                        gap_best_pos = (j - 1) as u16;
                    }
                }
                scratch.curr_open_gap_score[j] = gap_best;
                scratch.curr_open_gap_pos[j] = gap_best_pos;
            }
        }

        std::mem::swap(&mut scratch.prev_match_score, &mut scratch.curr_match_score);
        std::mem::swap(
            &mut scratch.prev_open_gap_score,
            &mut scratch.curr_open_gap_score,
        );
        std::mem::swap(
            &mut scratch.prev_open_gap_pos,
            &mut scratch.curr_open_gap_pos,
        );
    }

    let mut best_end_score = NEG_INF_DP_SCORE;
    let mut best_end_pos = 0usize;
    for j in (token_len - 1)..candidate_len {
        let cell_score = scratch.prev_match_score[j];
        if cell_score > best_end_score {
            best_end_score = cell_score;
            best_end_pos = j;
        }
    }
    if best_end_score <= NEG_INF_DP_THRESHOLD {
        return None;
    }

    scratch.token_indices.clear();
    let mut cursor = best_end_pos;
    for i in (0..token_len).rev() {
        scratch.token_indices.push(cursor);
        if i > 0 {
            cursor = usize::from(
                scratch.prev_match[i.saturating_mul(candidate_len).saturating_add(cursor)],
            );
        }
    }
    scratch.token_indices.reverse();

    Some(finalize_token_score(
        i64::from(best_end_score),
        &scratch.token_indices,
        token_len,
        candidate_len,
        basename_start,
    ))
}

/// Scores one pre-lowercased `QueryToken` against `text` using reusable `scratch` buffers (`RULE-027`).
///
/// Assumes `is_subsequence_token(token, text)` already succeeded; populates `scratch.token_indices` on success.
fn score_token_against_text(
    token: &QueryToken,
    text: &str,
    use_basename: bool,
    scratch: &mut FuzzyScratch,
) -> Option<i64> {
    if token.chars.is_empty() {
        scratch.token_indices.clear();
        return Some(0);
    }

    if let Some(needle_ascii) = token.ascii_lower.as_deref()
        && text.is_ascii()
    {
        let cand_bytes = text.as_bytes();
        let token_len = needle_ascii.len();
        let candidate_len = cand_bytes.len();
        if token_len > candidate_len {
            return None;
        }
        let basename_start = if use_basename {
            basename_start_ascii_index(cand_bytes)
        } else {
            0
        };

        scratch.cand_lower_bytes.clear();
        scratch
            .cand_lower_bytes
            .extend(cand_bytes.iter().map(u8::to_ascii_lowercase));

        if token_len > MAX_SCORED_TOKEN_CHARS || candidate_len > MAX_SCORED_CANDIDATE_CHARS {
            let cand_lower_bytes = std::mem::take(&mut scratch.cand_lower_bytes);
            let result = greedy_fallback_into(
                needle_ascii,
                &cand_lower_bytes,
                basename_start,
                |j| i64::from(position_bonus_ascii(cand_bytes, j, basename_start)),
                &mut scratch.token_indices,
            );
            scratch.cand_lower_bytes = cand_lower_bytes;
            return result;
        }

        scratch.bonuses.clear();
        scratch.bonuses.extend(
            (0..candidate_len).map(|j| position_bonus_ascii(cand_bytes, j, basename_start)),
        );
        let cand_lower_bytes = std::mem::take(&mut scratch.cand_lower_bytes);
        let result = run_affine_dp_into(needle_ascii, &cand_lower_bytes, basename_start, scratch);
        scratch.cand_lower_bytes = cand_lower_bytes;
        return result;
    }

    scratch.cand_chars.clear();
    scratch.cand_chars.extend(text.chars());
    let token_len = token.chars.len();
    let candidate_len = scratch.cand_chars.len();
    if token_len > candidate_len {
        return None;
    }
    let basename_start = if use_basename {
        basename_start_char_index(&scratch.cand_chars)
    } else {
        0
    };

    scratch.cand_lower_chars.clear();
    scratch
        .cand_lower_chars
        .extend(scratch.cand_chars.iter().copied().map(fold_char_lower));

    if token_len > MAX_SCORED_TOKEN_CHARS || candidate_len > MAX_SCORED_CANDIDATE_CHARS {
        let cand_chars = std::mem::take(&mut scratch.cand_chars);
        let cand_lower_chars = std::mem::take(&mut scratch.cand_lower_chars);
        let result = greedy_fallback_into(
            &token.chars,
            &cand_lower_chars,
            basename_start,
            |j| i64::from(position_bonus(&cand_chars, j, basename_start)),
            &mut scratch.token_indices,
        );
        scratch.cand_chars = cand_chars;
        scratch.cand_lower_chars = cand_lower_chars;
        return result;
    }

    scratch.bonuses.clear();
    scratch
        .bonuses
        .extend((0..candidate_len).map(|j| position_bonus(&scratch.cand_chars, j, basename_start)));
    let cand_lower_chars = std::mem::take(&mut scratch.cand_lower_chars);
    let result = run_affine_dp_into(&token.chars, &cand_lower_chars, basename_start, scratch);
    scratch.cand_lower_chars = cand_lower_chars;
    result
}

/// Case-insensitive multi-token subsequence fuzzy matcher returning `(score, matched_indices)`.
///
/// Splits `query` on whitespace; every token must match `candidate`. Rewards consecutive runs,
/// word/path/camelCase boundaries, exact prefixes, and file path basename hits.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let tokens = tokenize_query_lower(query);
    if tokens.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            matched_indices: Vec::new(),
        });
    }
    if candidate.is_empty()
        || !tokens
            .iter()
            .all(|token| is_subsequence_token(token, candidate))
    {
        return None;
    }

    let mut scratch = FuzzyScratch::default();
    let mut total_score: i64 = 0;
    let mut merged_indices: Vec<usize> = Vec::new();
    for token in &tokens {
        let token_score = score_token_against_text(token, candidate, true, &mut scratch)?;
        total_score = total_score.saturating_add(token_score);
        merged_indices.extend_from_slice(&scratch.token_indices);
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
    /// A recent visible or scrollback text line captured from an open Session's terminal buffer.
    TerminalText,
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
            Self::TerminalText => "Text",
            Self::File => "File",
            Self::Ticket => "Ticket",
            Self::Artifact => "Artifact",
            Self::Action => "Action",
        }
    }

    /// Strict category priority tier for both empty-query and non-empty Command Palette ranking.
    const fn priority_rank(self) -> u8 {
        match self {
            Self::Action => 0,
            Self::Session => 1,
            Self::Artifact => 2,
            Self::Ticket => 3,
            Self::History => 4,
            Self::TerminalText => 5,
            Self::File => 6,
        }
    }
}

/// Optional category filter parsed from a leading Omni-Search prefix (`s:`, `t:`, `a:`, `>`, or legacy `@`, `#`, `$`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PalettePrefixFilter {
    /// Search across every non-file category (empty query surfaces Commands -> Sessions -> Artifacts).
    #[default]
    All,
    /// `>` — restrict results to Quick Actions (Commands).
    Commands,
    /// `t:` (or legacy `#`) — restrict results to synced Tickets.
    Tickets,
    /// `s:` (or legacy `@`) — restrict results to open Sessions, unattached live panes, and closed Session history.
    Sessions,
    /// `a:` — restrict results to discovered and active Artifacts / WASM panels.
    Artifacts,
    /// `$` — restrict results to live Session terminal text snapshots.
    TerminalText,
}

impl PalettePrefixFilter {
    /// Returns `true` when `category` is included by this filter (never includes `PaletteCategory::File`).
    pub const fn matches_category(self, category: PaletteCategory) -> bool {
        match self {
            Self::All => !matches!(category, PaletteCategory::File),
            Self::Commands => matches!(category, PaletteCategory::Action),
            Self::Tickets => matches!(category, PaletteCategory::Ticket),
            Self::Sessions => matches!(
                category,
                PaletteCategory::Session | PaletteCategory::History
            ),
            Self::Artifacts => matches!(category, PaletteCategory::Artifact),
            Self::TerminalText => matches!(category, PaletteCategory::TerminalText),
        }
    }

    /// Human-readable active filter pill label, or `None` when searching all categories.
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Commands => Some("> Commands"),
            Self::Tickets => Some("t: Tickets"),
            Self::Sessions => Some("s: Sessions"),
            Self::Artifacts => Some("a: Artifacts"),
            Self::TerminalText => Some("$ Text"),
        }
    }
}

/// Parsed prefix filter and trimmed fuzzy query terms extracted from raw palette input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedPaletteQuery<'a> {
    /// Category filter inferred from the leading prefix token, if any.
    pub filter: PalettePrefixFilter,
    /// Trimmed search terms with any leading prefix token stripped.
    pub terms: &'a str,
}

/// Parses optional Omni-Search prefix filters (`s:` Sessions, `t:` Tickets, `a:` Artifacts, `>` Commands,
/// plus legacy `@`, `#`, `$` single-char aliases) from `raw`.
pub fn parse_palette_query(raw: &str) -> ParsedPaletteQuery<'_> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let colon_filter = match bytes[0] {
            b's' | b'S' => Some(PalettePrefixFilter::Sessions),
            b't' | b'T' => Some(PalettePrefixFilter::Tickets),
            b'a' | b'A' => Some(PalettePrefixFilter::Artifacts),
            _ => None,
        };
        if let Some(filter) = colon_filter {
            return ParsedPaletteQuery {
                filter,
                terms: trimmed[2..].trim(),
            };
        }
    }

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
        '$' => PalettePrefixFilter::TerminalText,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteActionKind {
    /// Spawns a new local terminal Session (`Cmd+N`).
    NewSession,
    /// Opens a new Unified Browser session (`about:blank`).
    NewBrowser,
    /// Opens OwO Mux Settings (`Cmd+,`) in the `mux` webview Session.
    OpenSettings,
    /// Opens an allowlisted `owo-ui://<surface>/` product surface inside Center Stage.
    OpenUiSurface(OwOUiSurface),
    /// Launches a named built-in or `owo.toml` `[suites.<slug>]` multi-tool workspace suite.
    LaunchSuite {
        /// Canonical suite slug (`game`, `hardware`, `print`, or user-defined key).
        slug: String,
    },
    /// Opens the searchable Session Tracker & History modal (`Cmd+Shift+S`).
    OpenSessionTracker,
    /// Switches the Left Sessions Sidebar between Expanded and Condensed (`Cmd+\`).
    ToggleSidebar,
    /// Cycles Left Sidebar (`Expanded` / `Condensed`) and Right Drawer (open / collapsed sliver) across all 4 panel states (`Cmd+B`).
    CyclePanelLayout,
    /// Toggles the collapsible right drawer.
    ToggleRightDrawer,
    /// Toggles the Tickets tab inside the right drawer (`Cmd+Shift+T`).
    ToggleTicketsPanel,
    /// Opens the 4-column Tickets Kanban board pop-up modal (`Cmd+M` / `Cmd+Shift+K`).
    OpenTicketsKanban,
    /// Toggles the Artifacts tab inside the right drawer (`Cmd+Shift+A`).
    ToggleArtifactsPanel,
    /// Toggles inline animated Buddy sprites in the Left Sidebar.
    ToggleBuddies,
    /// Toggles the optional top-middle Rust -> WASM ambient sliver (`Cmd+Shift+V`).
    ToggleAmbientSliver,
    /// Opens or focuses the built-in `owo-mux://ambient` configuration WebView Session.
    OpenAmbientPicker,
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
    /// Toggles developer Debug Mode (gating the F3 performance HUD and in-app benchmarks).
    ToggleDebugMode,
    /// Toggles the Minecraft F3-style live performance HUD overlay (requires Debug Mode).
    ToggleDebugHud,
    /// Runs the repeatable in-app performance benchmark suite (requires Debug Mode).
    RunDebugBenchmark,
    /// Toggles non-native borderless full-screen mode on the current Desktop Space (`Cmd+Shift+F`).
    ToggleBorderlessFullScreen,
    /// Launches or focuses a declarative `[mux.apps.<id>]` external desktop application.
    LaunchConfiguredApp {
        /// Validated `[mux.apps.<id>]` table identifier slug.
        app_id: String,
    },
    /// Launches a declarative workspace preset from `~/.config/owo/workspaces/<slug>.toml`.
    LaunchWorkspacePreset {
        /// Validated workspace preset filename slug.
        slug: String,
    },
    /// Snapshots the currently open non-helper/non-webview sessions into `~/.config/owo/workspaces/default.toml`.
    SaveWorkspacePreset,
}

/// Artifact and WASM Panel actions surfaced in the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteArtifactAction {
    /// Focuses the Artifacts drawer tab showing the currently active Artifact.
    FocusActive,
    /// Opens a discovered HTML Artifact belonging to a live Session by `(session_id, dedup_key)`.
    OpenDiscovered {
        /// Live Session owning the discovered Artifact.
        session_id: SessionId,
        /// Stable deduplication key matching `DiscoveredArtifact::dedup_key`.
        dedup_key: String,
    },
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
    /// Focuses the live Session whose terminal viewport or recent scrollback matched a text line.
    TerminalText {
        /// Live Session identifier owning the matched terminal text snippet.
        session_id: SessionId,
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

/// Captured recent terminal lines for one open Session ready for Command Palette indexing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTerminalTextSnapshot {
    /// Live Session owning these terminal lines.
    pub session_id: SessionId,
    /// Sidebar display title of the Session.
    pub session_title: String,
    /// Human-readable Host label (for example `"local"` or a remote Host label).
    pub host_label: String,
    /// Raw recent terminal lines ordered oldest-to-newest (scrollback + viewport).
    pub raw_lines: Vec<String>,
}

/// Strips ANSI CSI/OSC/DCS escape sequences and non-whitespace control characters from `raw`.
fn strip_ansi_escape_sequences(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                Some('P' | '_' | '^') => {
                    let _ = chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                Some('(' | ')' | '*' | '+') => {
                    let _ = chars.next();
                    let _ = chars.next();
                }
                Some(_) => {
                    let _ = chars.next();
                }
                None => {}
            }
            continue;
        }
        if ch == '\t' {
            cleaned.push(' ');
        } else if !ch.is_control() {
            cleaned.push(ch);
        }
    }
    cleaned
}

/// Normalizes one raw terminal line into a bounded Command Palette snippet, returning `None` for noise lines.
fn normalize_terminal_snapshot_line(raw: &str) -> Option<String> {
    let stripped_owned;
    let stripped: &str = if raw.bytes().any(|b| b == 0x1B || (b < 0x20 && b != b' ')) {
        stripped_owned = strip_ansi_escape_sequences(raw);
        &stripped_owned
    } else {
        raw
    };

    let mut normalized = String::new();
    let mut total_chars = 0usize;
    let mut non_ws_chars = 0usize;
    let mut has_alnum = false;

    'words: for word in stripped.split_whitespace() {
        if !normalized.is_empty() {
            if total_chars >= MAX_TERMINAL_SNAPSHOT_LINE_CHARS {
                break;
            }
            normalized.push(' ');
            total_chars = total_chars.saturating_add(1);
        }
        for ch in word.chars() {
            if ch.is_control() {
                continue;
            }
            if total_chars >= MAX_TERMINAL_SNAPSHOT_LINE_CHARS {
                break 'words;
            }
            normalized.push(ch);
            total_chars = total_chars.saturating_add(1);
            non_ws_chars = non_ws_chars.saturating_add(1);
            if ch.is_alphanumeric() {
                has_alnum = true;
            }
        }
    }

    while normalized.ends_with(' ') {
        let _ = normalized.pop();
    }

    if non_ws_chars < MIN_TERMINAL_SNAPSHOT_LINE_CHARS || !has_alnum {
        return None;
    }

    Some(normalized)
}

/// Extracts bounded, normalized, deduplicated terminal snippets (most-recent-first) from oldest-to-newest `raw_lines` (`RULE-027`).
pub fn extract_terminal_snapshot_lines_from_raw(
    raw_lines: &[String],
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 || raw_lines.is_empty() {
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(max_lines.min(raw_lines.len()));
    let mut extracted: Vec<String> = Vec::with_capacity(max_lines.min(raw_lines.len()));
    for raw in raw_lines.iter().rev() {
        let Some(normalized) = normalize_terminal_snapshot_line(raw) else {
            continue;
        };
        if seen.insert(normalized.clone()) {
            extracted.push(normalized);
            if extracted.len() >= max_lines {
                break;
            }
        }
    }
    extracted
}

/// Extracts bounded, deduplicated searchable lines (most-recent-first) from a live `TerminalSnapshot`, unwrapping soft-wrapped rows (`RULE-027`).
pub fn extract_terminal_snapshot_palette_lines(
    snapshot: &TerminalSnapshot,
    max_lines_per_session: usize,
) -> Vec<String> {
    if max_lines_per_session == 0 || snapshot.row_count() == 0 {
        return Vec::new();
    }
    let logical_lines = snapshot.logical_lines();
    extract_terminal_snapshot_lines_from_raw(&logical_lines, max_lines_per_session)
}

/// Builds bounded `PaletteCategory::TerminalText` items across all open Sessions with fair round-robin capping (`RULE-027`).
pub fn build_terminal_text_palette_items(
    sessions: &[SessionTerminalTextSnapshot],
    max_lines_per_session: usize,
    max_total_items: usize,
) -> Vec<PaletteItem> {
    if sessions.is_empty() || max_lines_per_session == 0 || max_total_items == 0 {
        return Vec::new();
    }

    let extracted_per_session: Vec<Vec<String>> = sessions
        .iter()
        .map(|session| {
            extract_terminal_snapshot_lines_from_raw(&session.raw_lines, max_lines_per_session)
        })
        .collect();

    let total_available: usize = extracted_per_session.iter().map(Vec::len).sum();
    if total_available == 0 {
        return Vec::new();
    }

    let mut per_session_take: Vec<usize> = if total_available <= max_total_items {
        extracted_per_session.iter().map(Vec::len).collect()
    } else {
        vec![0; sessions.len()]
    };

    if total_available > max_total_items {
        let mut remaining = max_total_items;
        while remaining > 0 {
            let mut progressed = false;
            for (idx, lines) in extracted_per_session.iter().enumerate() {
                if per_session_take[idx] < lines.len() {
                    per_session_take[idx] = per_session_take[idx].saturating_add(1);
                    remaining = remaining.saturating_sub(1);
                    progressed = true;
                    if remaining == 0 {
                        break;
                    }
                }
            }
            if !progressed {
                break;
            }
        }
    }

    let total_items: usize = per_session_take.iter().sum();
    let mut items = Vec::with_capacity(total_items);
    let mut global_priority: u32 = 0;

    for ((session, lines), take_count) in sessions
        .iter()
        .zip(extracted_per_session)
        .zip(per_session_take)
    {
        if take_count == 0 {
            continue;
        }
        let subtitle = format!("{} · {}", session.session_title, session.host_label);
        let keywords = format!(
            "terminal text output {} {}",
            session.session_title, session.host_label
        );
        for (line_idx, line) in lines.into_iter().take(take_count).enumerate() {
            items.push(PaletteItem {
                id: format!("term-text:{}:{line_idx}", session.session_id.raw()),
                category: PaletteCategory::TerminalText,
                title: line,
                subtitle: subtitle.clone(),
                keywords: keywords.clone(),
                shortcut: None,
                default_priority: TERMINAL_TEXT_PRIORITY_OFFSET.saturating_add(global_priority),
                kind: PaletteItemKind::TerminalText {
                    session_id: session.session_id,
                },
            });
            global_priority = global_priority.saturating_add(1);
        }
    }

    items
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

/// Splits `query` on whitespace and lowercases each token for shared multi-field fuzzy scoring (`RULE-027`).
pub(crate) fn tokenize_query_lower(query: &str) -> Vec<QueryToken> {
    query.split_whitespace().map(QueryToken::from_str).collect()
}

/// Picks the highest-priority field (`title`, `subtitle`, then `keywords`) containing `token` as a subsequence.
#[inline]
fn find_matching_field(
    token: &QueryToken,
    title: &str,
    subtitle: &str,
    keywords: &str,
) -> Option<MatchedField> {
    if !title.is_empty() && is_subsequence_token(token, title) {
        return Some(MatchedField::Title);
    }
    if !subtitle.is_empty() && is_subsequence_token(token, subtitle) {
        return Some(MatchedField::Subtitle);
    }
    if !keywords.is_empty() && is_subsequence_token(token, keywords) {
        return Some(MatchedField::Keywords);
    }
    None
}

/// Scores pre-lowercased query `tokens` against `(title, subtitle, keywords)` into reusable `scratch` buffers (`RULE-027`).
///
/// When `collect_indices` is `true`, sorted deduplicated highlight indices are left in
/// `scratch.title_indices` and `scratch.subtitle_indices`; when `false`, no highlight vectors are touched.
fn score_text_fields_with_scratch(
    tokens: &[QueryToken],
    title: &str,
    subtitle: &str,
    keywords: &str,
    scratch: &mut FuzzyScratch,
    collect_indices: bool,
) -> Option<i64> {
    if tokens.is_empty() {
        if collect_indices {
            scratch.title_indices.clear();
            scratch.subtitle_indices.clear();
        }
        return Some(0);
    }

    scratch.matched_fields.clear();
    for token in tokens {
        let field = find_matching_field(token, title, subtitle, keywords)?;
        scratch.matched_fields.push(field);
    }

    if collect_indices {
        scratch.title_indices.clear();
        scratch.subtitle_indices.clear();
    }

    let mut total_score: i64 = 0;

    for (idx, token) in tokens.iter().enumerate() {
        match scratch.matched_fields[idx] {
            MatchedField::Title => {
                let score = score_token_against_text(token, title, true, scratch)?;
                total_score = total_score
                    .saturating_add(score)
                    .saturating_add(TITLE_MATCH_BONUS);
                if collect_indices {
                    scratch
                        .title_indices
                        .extend_from_slice(&scratch.token_indices);
                }
            }
            MatchedField::Subtitle => {
                let score = score_token_against_text(token, subtitle, true, scratch)?;
                total_score = total_score
                    .saturating_add((score / SUBTITLE_MATCH_DIVISOR).max(MIN_POSITIVE_TOKEN_SCORE));
                if collect_indices {
                    scratch
                        .subtitle_indices
                        .extend_from_slice(&scratch.token_indices);
                }
            }
            MatchedField::Keywords => {
                let score = score_token_against_text(token, keywords, false, scratch)?;
                total_score = total_score
                    .saturating_add((score / KEYWORD_MATCH_DIVISOR).max(MIN_POSITIVE_TOKEN_SCORE));
            }
        }
    }

    if collect_indices {
        scratch.title_indices.sort_unstable();
        scratch.title_indices.dedup();
        scratch.subtitle_indices.sort_unstable();
        scratch.subtitle_indices.dedup();
    }

    Some(total_score)
}

/// Scores pre-lowercased query `tokens` against `(title, subtitle, keywords)`, returning score and highlight indices (`RULE-027`).
pub(crate) fn score_text_fields(
    tokens: &[QueryToken],
    title: &str,
    subtitle: &str,
    keywords: &str,
) -> Option<(i64, Vec<usize>, Vec<usize>)> {
    let mut scratch = FuzzyScratch::default();
    let score =
        score_text_fields_with_scratch(tokens, title, subtitle, keywords, &mut scratch, true)?;
    Some((score, scratch.title_indices, scratch.subtitle_indices))
}

/// Scores a single `PaletteItem` using reusable `scratch` buffers without allocating highlight vectors.
fn score_palette_item_score_only(
    tokens: &[QueryToken],
    item: &PaletteItem,
    scratch: &mut FuzzyScratch,
) -> Option<i64> {
    let mut score = score_text_fields_with_scratch(
        tokens,
        &item.title,
        &item.subtitle,
        &item.keywords,
        scratch,
        false,
    )?;
    if item.category == PaletteCategory::History {
        score = score
            .saturating_sub(HISTORY_CATEGORY_SCORE_PENALTY)
            .max(MIN_POSITIVE_TOKEN_SCORE);
    } else if item.category == PaletteCategory::TerminalText {
        score = score
            .saturating_sub(TERMINAL_TEXT_CATEGORY_SCORE_PENALTY)
            .max(MIN_POSITIVE_TOKEN_SCORE);
    }
    Some(score)
}

/// Filters, scores, sorts, and caps `items` for `raw_query`.
///
/// With an empty query and no prefix filter, surfaces Commands (`Action`), then open Sessions, then Artifacts.
/// Non-empty search queries strictly exclude `File` items and rank by category priority tier first
/// (`Action` -> `Session` -> `Artifact` -> `Ticket` -> `History` -> `TerminalText`), then fuzzy score within each tier.
/// With an explicit prefix filter and empty terms (`>`, `@`, `#`, `$`), lists that category in default order.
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
                            PaletteCategory::Action
                                | PaletteCategory::Session
                                | PaletteCategory::Artifact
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
                .priority_rank()
                .cmp(&b.category.priority_rank())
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

    let mut scratch = FuzzyScratch::default();
    let mut scored: Vec<(usize, i64)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if !parsed.filter.matches_category(item.category) {
            continue;
        }
        if let Some(score) = score_palette_item_score_only(&tokens, item, &mut scratch) {
            scored.push((idx, score));
        }
    }

    let cmp_scored = |a: &(usize, i64), b: &(usize, i64)| {
        let item_a = &items[a.0];
        let item_b = &items[b.0];
        item_a
            .category
            .priority_rank()
            .cmp(&item_b.category.priority_rank())
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| item_a.default_priority.cmp(&item_b.default_priority))
            .then_with(|| item_a.title.cmp(&item_b.title))
            .then_with(|| a.0.cmp(&b.0))
    };
    if scored.len() > max_results {
        scored.select_nth_unstable_by(max_results, cmp_scored);
        scored.truncate(max_results);
    }
    scored.sort_unstable_by(cmp_scored);

    let mut results = Vec::with_capacity(scored.len());
    for (item_index, score) in scored {
        let item = &items[item_index];
        let rescored = score_text_fields_with_scratch(
            &tokens,
            &item.title,
            &item.subtitle,
            &item.keywords,
            &mut scratch,
            true,
        );
        debug_assert!(rescored.is_some());
        results.push(RankedPaletteItem {
            item: item.clone(),
            score,
            title_matched_indices: scratch.title_indices.clone(),
            subtitle_matched_indices: scratch.subtitle_indices.clone(),
        });
    }
    results
}

/// High-level outcome produced by routing one keyboard event through `PaletteInputState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteKeyAction {
    /// Close the active searchable modal (`Esc`, `Cmd+K` for Command Palette, or `Cmd+Shift+S` for Session Tracker) and restore terminal focus.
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
        self.handle_key_with_dismiss_chord(key, key_char, modifiers, result_count, "k", false)
    }

    /// Routes one keyboard event for a searchable modal whose toggle chord is plain `Cmd+<dismiss_cmd_key>`, guaranteeing zero leakage to the PTY (`RULE-027`).
    pub fn handle_key_with_dismiss_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        modifiers: KeyModifiers,
        result_count: usize,
        dismiss_cmd_key: &str,
    ) -> PaletteKeyAction {
        self.handle_key_with_dismiss_chord(
            key,
            key_char,
            modifiers,
            result_count,
            dismiss_cmd_key,
            false,
        )
    }

    /// Routes one keyboard event for a searchable modal whose toggle chord is `Cmd+[Shift+]<dismiss_cmd_key>`, guaranteeing zero leakage to the PTY (`RULE-027`).
    pub fn handle_key_with_dismiss_chord(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        modifiers: KeyModifiers,
        result_count: usize,
        dismiss_cmd_key: &str,
        dismiss_requires_shift: bool,
    ) -> PaletteKeyAction {
        if modifiers.platform {
            if !modifiers.control && !modifiers.alt {
                if !modifiers.shift && key.eq_ignore_ascii_case("q") {
                    return PaletteKeyAction::PassThroughQuit;
                }
                if modifiers.shift == dismiss_requires_shift
                    && key.eq_ignore_ascii_case(dismiss_cmd_key)
                {
                    return PaletteKeyAction::Dismiss;
                }
                if !modifiers.shift {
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
