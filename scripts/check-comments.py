#!/usr/bin/env python3
"""Comment ratchet linter for Rust files covered by cleanup-comments.

Counts non-docstring, non-tool comments across the files listed in
`scripts/comment-ceiling.json` and fails if the total exceeds `ceiling`.
"""

from __future__ import annotations

import json
import pathlib
import sys


TOOL_COMMENT_PREFIXES = (
    "// rustfmt::",
    "// clippy::",
    "// SPDX-",
    "// Copyright",
    "// License",
    "// LICENSE",
)


def is_ident_char(ch: str) -> bool:
    """Returns True for ASCII/Unicode identifier characters or underscore."""
    return ch.isalnum() or ch == "_"


def is_tool_comment(comment: str) -> bool:
    """Returns True for lint/formatter directives, shebangs, and license headers."""
    return comment.startswith("#!") or any(
        comment.startswith(prefix) for prefix in TOOL_COMMENT_PREFIXES
    )


def scan_rust_non_doc_comments(source: str) -> list[tuple[int, str]]:
    """Lexes Rust source and returns `(start_line, text)` for each non-docstring comment.

    Consecutive standalone `//` comment lines at the same indentation are grouped
    as one comment so line-wrapping a single Kept comment does not inflate the count.
    Docstrings (`///`, `//!`, `/** ... */`, `/*! ... */`) and tool-read comments are skipped.
    """
    n = len(source)
    i = 0
    line = 1
    line_start = 0
    raw: list[tuple[int, int, bool, str, str]] = []

    if source.startswith("#!"):
        newline = source.find("\n")
        if newline == -1:
            return []
        i = newline + 1
        line = 2
        line_start = i

    while i < n:
        ch = source[i]
        if ch == "\n":
            line += 1
            i += 1
            line_start = i
            continue

        # Raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if ch in ("r", "b", "c") and (i == 0 or not is_ident_char(source[i - 1])):
            j = i
            if ch in ("b", "c") and j + 1 < n and source[j + 1] == "r":
                j += 1
            if source[j] == "r":
                k = j + 1
                while k < n and source[k] == "#":
                    k += 1
                if k < n and source[k] == '"':
                    end_seq = '"' + "#" * (k - (j + 1))
                    i = k + 1
                    while i < n:
                        if source.startswith(end_seq, i):
                            i += len(end_seq)
                            break
                        if source[i] == "\n":
                            line += 1
                            line_start = i + 1
                        i += 1
                    continue

        # Byte or C string literals: b"...", c"...".
        if ch in ("b", "c") and i + 1 < n and source[i + 1] == '"' and (
            i == 0 or not is_ident_char(source[i - 1])
        ):
            i += 2
            while i < n:
                if source[i] == "\\":
                    i += 2
                    continue
                if source[i] == "\n":
                    line += 1
                    line_start = i + 1
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Normal string literals: "...".
        if ch == '"':
            i += 1
            while i < n:
                if source[i] == "\\":
                    i += 2
                    continue
                if source[i] == "\n":
                    line += 1
                    line_start = i + 1
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Char and byte-char literals ('x', '\n', b'x') vs lifetimes ('a).
        if ch == "'" or (
            ch == "b"
            and i + 1 < n
            and source[i + 1] == "'"
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            quote_idx = i + 1 if ch == "b" else i
            if quote_idx + 2 < n and source[quote_idx + 1] == "\\":
                k = quote_idx + 2
                while k < n and source[k] not in ("'", "\n"):
                    k += 1
                if k < n and source[k] == "'":
                    i = k + 1
                    continue
            elif (
                quote_idx + 2 < n
                and source[quote_idx + 2] == "'"
                and source[quote_idx + 1] != "\n"
            ):
                i = quote_idx + 3
                continue
            i += 1
            continue

        # Line comments: //, ///, //!, ////.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            col = i - line_start
            start = i
            while i < n and source[i] != "\n":
                i += 1
            comment = source[start:i]
            is_doc = (
                comment.startswith("///") and not comment.startswith("////")
            ) or comment.startswith("//!")
            if not is_doc and not is_tool_comment(comment):
                standalone = source[line_start:start].strip() == ""
                raw.append((line, col, standalone, "line", comment))
            continue

        # Nested block comments: /* ... */, /** ... */, /*! ... */.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            start_line = line
            col = i - line_start
            start = i
            depth = 1
            i += 2
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        line += 1
                        line_start = i + 1
                    i += 1
            comment = source[start:i]
            is_doc = (
                comment.startswith("/**")
                and not comment.startswith("/***")
                and comment != "/**/"
            ) or comment.startswith("/*!")
            if not is_doc:
                raw.append((start_line, col, False, "block", comment))
            continue

        i += 1

    grouped: list[tuple[int, int, bool, str, int, str]] = []
    for ln, col, standalone, kind, text in raw:
        if (
            grouped
            and kind == "line"
            and standalone
            and grouped[-1][3] == "line"
            and grouped[-1][2]
            and grouped[-1][1] == col
            and grouped[-1][4] + 1 == ln
        ):
            prev = grouped[-1]
            grouped[-1] = (prev[0], col, standalone, kind, ln, prev[5] + "\n" + text)
        else:
            grouped.append((ln, col, standalone, kind, ln, text))
    return [(entry[0], entry[5]) for entry in grouped]


def main() -> int:
    """Validates non-docstring comment counts against `scripts/comment-ceiling.json`."""
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    config_path = repo_root / "scripts" / "comment-ceiling.json"
    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        print(f"error: failed to read {config_path}: {err}", file=sys.stderr)
        return 2

    ceiling = config.get("ceiling")
    files = config.get("files")
    if not isinstance(ceiling, int) or ceiling < 0 or not isinstance(files, list):
        print(
            f"error: invalid schema in {config_path} (expected non-negative int `ceiling` and list `files`)",
            file=sys.stderr,
        )
        return 2

    total = 0
    breakdown: list[tuple[str, list[tuple[int, str]]]] = []
    for rel_path in files:
        if not isinstance(rel_path, str):
            print(f"error: non-string file entry in {config_path}", file=sys.stderr)
            return 2
        full_path = repo_root / rel_path
        if not full_path.is_file():
            print(f"error: scoped file missing: {rel_path}", file=sys.stderr)
            return 2
        comments = scan_rust_non_doc_comments(full_path.read_text(encoding="utf-8"))
        total += len(comments)
        breakdown.append((rel_path, comments))

    if total > ceiling:
        print(
            f"error: non-docstring comments ({total}) exceed ratchet ceiling ({ceiling})",
            file=sys.stderr,
        )
        for rel_path, comments in breakdown:
            if comments:
                print(f"  {rel_path}: {len(comments)}", file=sys.stderr)
                for ln, text in comments:
                    first_line = text.splitlines()[0]
                    print(f"    L{ln}: {first_line}", file=sys.stderr)
        return 1

    print(
        f"comment-ratchet ok: {total}/{ceiling} non-docstring comments across {len(files)} files"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
