//! Copy as Markdown (#375): turns agent output rendered in the terminal back into markdown, either from the
//! Claude Code transcript that holds the source or by converting the rendered text itself.

use crate::json::{JsonValue, parse_json};

/// Vertical box-drawing characters that separate rendered table cells.
const TABLE_VERTICALS: [char; 3] = ['│', '┃', '║'];
/// Glyph bullets agent TUIs render in place of `-` / `*`.
const GLYPH_BULLETS: [char; 5] = ['•', '◦', '▪', '‣', '∙'];
/// Leading marker Claude Code draws on the first line of each assistant message.
const MESSAGE_MARKER: char = '⏺';
/// Words a lone line may hold and still read as a title.
const MAX_TITLE_WORDS: usize = 8;
/// Words matched at each end of a selection when locating it in a transcript message.
const ANCHOR_TOKENS: usize = 4;
/// Fewest words a selection needs before a transcript match means anything; shorter ones get the converter.
const MIN_SELECTION_TOKENS: usize = ANCHOR_TOKENS;

/// One converted chunk of a rendered selection.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    /// Lines kept as written (prose, lists, existing fences).
    Text(Vec<String>),
    /// Lines that get wrapped in a fence.
    Code(Vec<String>),
    /// A finished GFM table or heading line.
    Markdown(String),
}

/// Converts terminal-rendered agent output to markdown: box tables become GFM tables (wrapped cells joined),
/// glyph bullets become `-`, indented or code-looking blocks get fenced, a lone title line becomes `##`, and the
/// Claude message marker, shared gutter and trailing padding go.
pub fn render_to_markdown(rendered: &str) -> String {
    render_blocks(rendered).0
}

/// Returns `true` when converting `rendered` finds markdown structure (a table, list, code block or heading).
pub fn has_markdown_structure(rendered: &str) -> bool {
    render_blocks(rendered).1
}

/// Markdown for a rendered terminal `selection`: its source blocks from `claude_transcript` (a bound Claude Code
/// pane's JSONL) when they are found there, otherwise the converted render.
pub fn selection_to_markdown(selection: &str, claude_transcript: Option<&str>) -> String {
    claude_transcript
        .and_then(|jsonl| claude_transcript_markdown_for_selection(jsonl, selection))
        .unwrap_or_else(|| render_to_markdown(selection))
}

/// Finds the source markdown for a rendered `selection` in a Claude Code transcript (`jsonl`), newest message
/// first. Returns every markdown block (table, list, fence, paragraph) from the one holding the selection's first
/// words through the one holding its last, so a partial selection copies whole blocks.
pub fn claude_transcript_markdown_for_selection(jsonl: &str, selection: &str) -> Option<String> {
    let wanted = tokens(&render_to_markdown(selection));
    if wanted.len() < MIN_SELECTION_TOKENS {
        return None;
    }
    let anchor = wanted.len().min(ANCHOR_TOKENS);
    let (head, tail) = (&wanted[..anchor], &wanted[wanted.len() - anchor..]);
    assistant_texts(jsonl).iter().rev().find_map(|text| {
        let blocks = markdown_block_ranges(text);
        let stream: Vec<(String, usize)> = blocks
            .iter()
            .enumerate()
            .flat_map(|(idx, range)| {
                text[range.clone()]
                    .lines()
                    .filter(|line| !is_fence(line))
                    .flat_map(tokens)
                    .map(move |token| (token, idx))
                    .collect::<Vec<_>>()
            })
            .collect();
        let words: Vec<&str> = stream.iter().map(|(token, _)| token.as_str()).collect();
        let start = find_run(&words, head, 0)?;
        // Prefer the tail run where the selection would end, so an earlier repeat of its last words is skipped.
        let end = find_run(&words, tail, start + wanted.len() - anchor)
            .or_else(|| find_run(&words, tail, start))?
            + anchor
            - 1;
        let (first, last) = (&blocks[stream[start].1], &blocks[stream[end].1]);
        Some(text[first.start..last.end].to_string())
    })
}

/// Index of the first run of `needle` in `haystack` at or after `from`.
fn find_run(haystack: &[&str], needle: &[String], from: usize) -> Option<usize> {
    (from..=haystack.len().checked_sub(needle.len())?)
        .find(|&at| haystack[at..at + needle.len()].iter().eq(needle.iter()))
}

/// Lowercased alphanumeric words of `text`, the shape both rendered and source text share.
fn tokens(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Text of each main-thread assistant transcript line, in file order; lines that fail to parse (a tail read
/// starting mid-line) are skipped.
fn assistant_texts(jsonl: &str) -> Vec<String> {
    jsonl
        .lines()
        .filter_map(|line| parse_json(line.trim()).ok())
        .filter(|root| {
            root.get("type").and_then(JsonValue::as_str) == Some("assistant")
                && root.get("isSidechain").and_then(JsonValue::as_bool) != Some(true)
        })
        .filter_map(|root| {
            let content = root.get("message")?.get("content")?.as_array()?;
            let parts: Vec<&str> = content
                .iter()
                .filter(|part| part.get("type").and_then(JsonValue::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        })
        .collect()
}

/// Byte ranges of the blank-line separated blocks of `markdown`, keeping each fenced code block whole.
fn markdown_block_ranges(markdown: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut current: Option<std::ops::Range<usize>> = None;
    let mut in_fence = false;
    let mut offset = 0;
    for line in markdown.split('\n') {
        let end = offset + line.len();
        if line.trim().is_empty() && !in_fence {
            ranges.extend(current.take());
        } else {
            current = Some(current.map_or(offset..end, |range| range.start..end));
            in_fence ^= is_fence(line);
        }
        offset = end + 1;
    }
    ranges.extend(current);
    ranges
}

/// `true` for a markdown fence line (```` ``` ```` or `~~~`).
fn is_fence(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

/// Converts `rendered` and reports whether any markdown structure turned up.
fn render_blocks(rendered: &str) -> (String, bool) {
    let lines = normalize_lines(rendered);
    let mut blocks: Vec<Block> = Vec::new();
    let mut structured = false;
    let mut idx = 0;
    while idx < lines.len() {
        let line = &lines[idx];
        if line.is_empty() {
            idx += 1;
        } else if is_fence(line) {
            let close = lines[idx + 1..]
                .iter()
                .position(|l| is_fence(l))
                .map_or(lines.len() - 1, |pos| idx + 1 + pos);
            blocks.push(Block::Text(lines[idx..=close].to_vec()));
            structured = true;
            idx = close + 1;
        } else if is_table_line(line) {
            let end = run_end(&lines, idx, is_table_line);
            match table_to_gfm(&lines[idx..end]) {
                Some(table) => {
                    blocks.push(Block::Markdown(table));
                    structured = true;
                }
                None => blocks.push(Block::Text(lines[idx..end].to_vec())),
            }
            idx = end;
        } else {
            let end = run_end(&lines, idx, |l| {
                !l.is_empty() && !is_table_line(l) && !is_fence(l)
            });
            blocks.push(Block::Text(lines[idx..end].to_vec()));
            idx = end;
        }
    }
    let group_count = blocks.len();
    let blocks: Vec<Block> = blocks
        .into_iter()
        .map(|block| match block {
            Block::Text(group) if !group.first().is_some_and(|line| is_fence(line)) => {
                let (converted, found) = classify_group(group, group_count);
                structured |= found;
                converted
            }
            other => other,
        })
        .fold(Vec::new(), |mut acc, block| {
            match (acc.last_mut(), block) {
                (Some(Block::Code(prev)), Block::Code(next)) => {
                    prev.push(String::new());
                    prev.extend(next);
                }
                (_, block) => acc.push(block),
            }
            acc
        });
    let text = blocks
        .into_iter()
        .map(|block| match block {
            Block::Text(lines) => lines.join("\n"),
            Block::Code(lines) => format!("```\n{}\n```", lines.join("\n")),
            Block::Markdown(text) => text,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (text, structured)
}

/// Index just past the run of lines from `start` that satisfy `keep`.
fn run_end(lines: &[String], start: usize, keep: impl Fn(&str) -> bool) -> usize {
    lines[start..]
        .iter()
        .position(|line| !keep(line))
        .map_or(lines.len(), |pos| start + pos)
}

/// Drops the Claude message marker, trailing padding and the indent every line shares.
fn normalize_lines(rendered: &str) -> Vec<String> {
    let lines: Vec<String> = rendered
        .lines()
        .map(|line| {
            let line = line.trim_end();
            match line.strip_prefix(MESSAGE_MARKER) {
                Some(rest) => format!(" {rest}"),
                None => line.to_string(),
            }
        })
        .collect();
    let gutter = lines
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| indent_of(line))
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|line| line.chars().skip(gutter).collect())
        .collect()
}

/// Leading space count of `line`.
fn indent_of(line: &str) -> usize {
    line.chars().take_while(|ch| *ch == ' ').count()
}

/// `true` when `line` is part of a box-drawn table (starts with a box-drawing character).
fn is_table_line(line: &str) -> bool {
    line.trim_start()
        .chars()
        .next()
        .is_some_and(|ch| ('\u{2500}'..='\u{257F}').contains(&ch))
}

/// Turns box-drawn table lines into a GFM table. Rows split at border lines; when only the header has a border
/// under it, every body line is its own row. Returns `None` when no line holds cells (a bare rule).
fn table_to_gfm(lines: &[String]) -> Option<String> {
    let segments: Vec<Vec<Vec<String>>> = lines
        .split(|line| !line.trim_start().starts_with(TABLE_VERTICALS))
        .filter(|segment| !segment.is_empty())
        .map(|segment| segment.iter().map(|line| split_cells(line)).collect())
        .collect();
    let (header, body) = segments.split_first()?;
    // A lone body segment is either one wrapped row (Claude rules every row) or every row under a header-only
    // border: a line whose first cell is empty continues the row above.
    // shortcut: a lone wrapped row whose first cell also wraps still splits into rows; upgrade if that shows up.
    let rows: Vec<Vec<String>> = match body {
        [only] => only
            .iter()
            .fold(Vec::<Vec<Vec<String>>>::new(), |mut rows, line| {
                match rows.last_mut() {
                    Some(row) if line.first().is_none_or(String::is_empty) => {
                        row.push(line.clone())
                    }
                    _ => rows.push(vec![line.clone()]),
                }
                rows
            })
            .iter()
            .map(|row| merge_wrapped(row))
            .collect(),
        _ => body.iter().map(|segment| merge_wrapped(segment)).collect(),
    };
    let header = merge_wrapped(header);
    let columns = rows.iter().map(Vec::len).fold(header.len(), usize::max);
    let format_row = |cells: &[String]| {
        let padded = (0..columns).map(|col| cells.get(col).map_or("", String::as_str));
        format!("| {} |", padded.collect::<Vec<_>>().join(" | "))
    };
    let separator = format!("| {} |", vec!["---"; columns].join(" | "));
    let mut out = vec![format_row(&header), separator];
    out.extend(rows.iter().map(|row| format_row(row)));
    Some(out.join("\n"))
}

/// Trimmed cells of one `│ a │ b │` line, with `|` escaped for GFM.
fn split_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches(TABLE_VERTICALS)
        .split(TABLE_VERTICALS)
        .map(|cell| cell.trim().replace('|', "\\|"))
        .collect()
}

/// Joins the lines of one wrapped row cell by cell.
fn merge_wrapped(lines: &[Vec<String>]) -> Vec<String> {
    let columns = lines.iter().map(Vec::len).max().unwrap_or(0);
    (0..columns)
        .map(|col| {
            lines
                .iter()
                .filter_map(|cells| cells.get(col))
                .filter(|cell| !cell.is_empty())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// Classifies a blank-line separated group of plain lines as list, code, heading or prose, returning the
/// converted block and whether it holds markdown structure.
fn classify_group(group: Vec<String>, group_count: usize) -> (Block, bool) {
    if group.iter().any(|line| is_list_item(line)) {
        return (
            Block::Text(group.iter().map(|l| replace_glyph_bullet(l)).collect()),
            true,
        );
    }
    if group.iter().all(|line| indent_of(line) >= 4) {
        let code = group
            .iter()
            .map(|line| line.chars().skip(4).collect())
            .collect();
        return (Block::Code(code), true);
    }
    if looks_like_code(&group) {
        return (Block::Code(group), true);
    }
    if group_count > 1
        && let [line] = group.as_slice()
        && is_title(line)
    {
        // A guessed heading alone is too weak a signal to offer the menu row for.
        return (Block::Markdown(format!("## {line}")), false);
    }
    let structured = group.iter().any(|line| line.starts_with('#'));
    (Block::Text(group), structured)
}

/// `true` when a list marker (`•`, `-`, `*`, `+`, `1.`) opens `line`.
fn is_list_item(line: &str) -> bool {
    let body = line.trim_start();
    let mut chars = body.chars();
    let bullet = chars
        .next()
        .is_some_and(|first| GLYPH_BULLETS.contains(&first) || matches!(first, '-' | '*' | '+'));
    if bullet && chars.next() == Some(' ') {
        return true;
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && body[digits..].starts_with(". ")
}

/// Rewrites a glyph bullet (`•`, `◦`, …) opening `line` to `-`, keeping its indent.
fn replace_glyph_bullet(line: &str) -> String {
    let indent = indent_of(line);
    let body = &line[indent..];
    match body.chars().next() {
        Some(ch) if GLYPH_BULLETS.contains(&ch) && is_list_item(line) => {
            format!("{}-{}", " ".repeat(indent), &body[ch.len_utf8()..])
        }
        _ => line.to_string(),
    }
}

/// Code rendered at the prose indent (Claude Code drops the fence): no line ends a sentence, and some line ends
/// like code (`{`, `}`, `;`, `)`, `]`, `,`) or assigns (` = `).
// shortcut: plain text loses the syntax colors that mark code, so prose without a final period can read as code;
// upgrade by passing cell colors through the selection when misfires show up.
fn looks_like_code(group: &[String]) -> bool {
    group.iter().all(|line| !line.ends_with(['.', '!', '?']))
        && group
            .iter()
            .any(|line| line.ends_with(['{', '}', ';', ')', ']', ',']) || line.contains(" = "))
}

/// A short line with no closing punctuation, read as a heading Claude rendered without its `#`s.
// shortcut: the heading level is lost in the render, so every recovered heading is `##`; the transcript path keeps
// the real level.
fn is_title(line: &str) -> bool {
    let words = line.split_whitespace().count();
    (1..=MAX_TITLE_WORDS).contains(&words)
        && !line.ends_with(['.', ',', ':', ';', '!', '?'])
        && line.chars().next().is_some_and(char::is_alphanumeric)
}
