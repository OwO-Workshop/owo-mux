#!/usr/bin/env python3
"""ADR-0006 override governance ratchet linter for OwO Mux.

Enforces the four structural ceilings pinned in `scripts/override-ceiling.json`:
1. Objective-C runtime swizzle call sites and file allowlist.
2. `unsafe` occurrences in `ghostty_backend.rs`.
3. `cockpit_shell.rs` (or `cockpit_shell/mod.rs`) total and production LOC.
4. AppKit / Metal hook file allowlist across `crates/`.

Strips Rust comments, string literals, and char literals before scanning so
doc comments and error strings never false-positive.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys

SWIZZLE_CALL_RE = re.compile(
    r"(?<![A-Za-z0-9_])"
    r"(?:method_setImplementation|method_exchangeImplementations|class_replaceMethod|class_addMethod)"
    r"\s*\("
)
SWIZZLE_DECL_RE = re.compile(
    r"\bfn\s+(?:method_setImplementation|method_exchangeImplementations|class_replaceMethod|class_addMethod)\s*\("
)
UNSAFE_KW_RE = re.compile(r"\bunsafe\b")
APPKIT_METAL_HOOK_RE = re.compile(
    r"\b(?:RawWindowHandle::AppKit|NSWindow|NSView|CAMetalLayer|"
    r"MTLDevice|MTLCommandBuffer|MTLBlitCommandEncoder|objc_msgSend|NSCursor)\b"
)
CFG_TEST_RE = re.compile(r"^#\[cfg\(test\)\]$")
ATTR_RE = re.compile(r"^#\[.*\]$")
MOD_TESTS_RE = re.compile(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+tests\s*\{")


def is_ident_char(ch: str) -> bool:
    """Returns True for ASCII/Unicode identifier characters or underscore."""
    return ch.isalnum() or ch == "_"


def strip_rust_comments_and_strings(source: str) -> str:
    """Replaces Rust comments, string literals, and char literals with spaces while preserving line numbers."""
    n = len(source)
    i = 0
    out: list[str] = []

    if source.startswith("#!") and not source.startswith("#!["):
        newline = source.find("\n")
        if newline == -1:
            return ""
        out.append(" " * newline)
        out.append("\n")
        i = newline + 1

    while i < n:
        ch = source[i]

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
                    out.append(" ")
                    while i < n:
                        if source.startswith(end_seq, i):
                            i += len(end_seq)
                            break
                        if source[i] == "\n":
                            out.append("\n")
                        i += 1
                    continue

        # Byte or C string literals: b"...", c"...".
        if (
            ch in ("b", "c")
            and i + 1 < n
            and source[i + 1] == '"'
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            i += 2
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Normal string literals: "...".
        if ch == '"':
            i += 1
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Char and byte-char literals ('x', '\n', '"', b'x') vs lifetimes ('a).
        if ch == "'" or (
            ch == "b"
            and i + 1 < n
            and source[i + 1] == "'"
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            quote_idx = i + 1 if ch == "b" else i
            if quote_idx + 2 < n and source[quote_idx + 1] == "\\":
                k = quote_idx + 3
                while k < n and source[k] not in ("'", "\n"):
                    k += 1
                if k < n and source[k] == "'":
                    out.append(" ")
                    i = k + 1
                    continue
            elif (
                quote_idx + 2 < n
                and source[quote_idx + 2] == "'"
                and source[quote_idx + 1] != "\n"
            ):
                out.append(" ")
                i = quote_idx + 3
                continue
            out.append(ch)
            i += 1
            continue

        # Line comments: //, ///, //!, ////.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Nested block comments: /* ... */, /** ... */, /*! ... */.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            out.append(" ")
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def find_swizzle_calls(stripped: str) -> list[tuple[int, str]]:
    """Returns `(line_number, matched_text)` for ObjC runtime swizzle call sites."""
    matches: list[tuple[int, str]] = []
    for line_no, line in enumerate(stripped.splitlines(), start=1):
        decl_spans = [m.span() for m in SWIZZLE_DECL_RE.finditer(line)]
        for match in SWIZZLE_CALL_RE.finditer(line):
            pos = match.start()
            if any(start <= pos < end for start, end in decl_spans):
                continue
            matches.append((line_no, match.group(0).rstrip("(").strip()))
    return matches


def count_unsafe_keywords(stripped: str) -> list[int]:
    """Returns 1-based line numbers of `unsafe` tokens in stripped Rust source."""
    lines: list[int] = []
    for line_no, line in enumerate(stripped.splitlines(), start=1):
        for _ in UNSAFE_KW_RE.finditer(line):
            lines.append(line_no)
    return lines


def find_appkit_metal_hooks(stripped: str) -> list[tuple[int, str]]:
    """Returns `(line_number, symbol)` for AppKit / Metal hook symbols in stripped Rust source."""
    hits: list[tuple[int, str]] = []
    for line_no, line in enumerate(stripped.splitlines(), start=1):
        for match in APPKIT_METAL_HOOK_RE.finditer(line):
            hits.append((line_no, match.group(0)))
    return hits


def measure_cockpit_shell_loc(source: str, stripped: str) -> tuple[int, int]:
    """Returns `(total_loc, prod_loc)` where `prod_loc` excludes a trailing `#[cfg(test)] mod tests`."""
    total_loc = len(source.splitlines())
    stripped_lines = stripped.splitlines()
    for idx, raw_line in enumerate(stripped_lines):
        if CFG_TEST_RE.match(raw_line.strip()):
            look = idx + 1
            while look < len(stripped_lines):
                candidate = stripped_lines[look].strip()
                if not candidate or ATTR_RE.match(candidate):
                    look += 1
                    continue
                if MOD_TESTS_RE.match(candidate):
                    return total_loc, idx
                break
    return total_loc, total_loc


def validate_string_list(config: dict, key: str, config_path: pathlib.Path) -> list[str] | None:
    """Validates that `config[key]` is a list of non-empty strings."""
    value = config.get(key)
    if not isinstance(value, list) or not all(isinstance(item, str) and item for item in value):
        print(
            f"error: invalid `{key}` in {config_path} (expected list of non-empty strings)",
            file=sys.stderr,
        )
        return None
    return value


def validate_non_neg_int(config: dict, key: str, config_path: pathlib.Path) -> int | None:
    """Validates that `config[key]` is a non-negative integer (excluding bool)."""
    value = config.get(key)
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        print(
            f"error: invalid `{key}` in {config_path} (expected non-negative int)",
            file=sys.stderr,
        )
        return None
    return value


def parse_args(argv: list[str]) -> argparse.Namespace:
    """Parses CLI flags for `--repo-root` and `--config`."""
    default_root = pathlib.Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="ADR-0006 override governance ratchet gate.")
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=default_root,
        help="Repository root containing `crates/` and `scripts/`.",
    )
    parser.add_argument(
        "--config",
        type=pathlib.Path,
        default=None,
        help="Path to override-ceiling.json (defaults to <repo-root>/scripts/override-ceiling.json).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    """Runs all four ADR-0006 override governance ratchet checks."""
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo_root = args.repo_root.resolve()
    config_path = (
        args.config.resolve()
        if args.config is not None
        else (repo_root / "scripts" / "override-ceiling.json")
    )

    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        print(f"error: failed to read {config_path}: {err}", file=sys.stderr)
        return 2

    if not isinstance(config, dict):
        print(f"error: {config_path} must contain a JSON object", file=sys.stderr)
        return 2

    max_swizzles = validate_non_neg_int(config, "max_objc_swizzle_calls", config_path)
    swizzle_allowlist = validate_string_list(config, "objc_swizzle_allowlist", config_path)
    max_ghostty_unsafe = validate_non_neg_int(config, "max_ghostty_backend_unsafe", config_path)
    cockpit_paths = validate_string_list(config, "cockpit_shell_paths", config_path)
    max_cockpit_total = validate_non_neg_int(config, "max_cockpit_shell_total_loc", config_path)
    max_cockpit_prod = validate_non_neg_int(config, "max_cockpit_shell_prod_loc", config_path)
    appkit_allowlist = validate_string_list(config, "appkit_metal_hook_allowlist", config_path)
    ghostty_path_str = config.get(
        "ghostty_backend_path", "crates/owo-mux-app/src/ghostty_backend.rs"
    )
    if not isinstance(ghostty_path_str, str) or not ghostty_path_str:
        print(f"error: invalid `ghostty_backend_path` in {config_path}", file=sys.stderr)
        return 2

    if (
        max_swizzles is None
        or swizzle_allowlist is None
        or max_ghostty_unsafe is None
        or cockpit_paths is None
        or max_cockpit_total is None
        or max_cockpit_prod is None
        or appkit_allowlist is None
    ):
        return 2

    crates_dir = repo_root / "crates"
    if not crates_dir.is_dir():
        print(f"error: crates directory missing: {crates_dir}", file=sys.stderr)
        return 2

    ghostty_full = repo_root / ghostty_path_str
    if not ghostty_full.is_file():
        print(f"error: ghostty_backend file missing: {ghostty_path_str}", file=sys.stderr)
        return 2

    existing_cockpit = [rel for rel in cockpit_paths if (repo_root / rel).is_file()]
    if len(existing_cockpit) != 1:
        print(
            f"error: expected exactly 1 existing cockpit_shell path from {cockpit_paths}, "
            f"found {existing_cockpit}",
            file=sys.stderr,
        )
        return 2
    cockpit_rel = existing_cockpit[0]

    rust_files = sorted(crates_dir.rglob("*.rs"))
    swizzle_allow_set = set(swizzle_allowlist)
    appkit_allow_set = set(appkit_allowlist)

    swizzle_by_file: dict[str, list[tuple[int, str]]] = {}
    appkit_by_file: dict[str, list[tuple[int, str]]] = {}
    ghostty_unsafe_lines: list[int] = []
    cockpit_total_loc = 0
    cockpit_prod_loc = 0

    for full_path in rust_files:
        rel_path = full_path.relative_to(repo_root).as_posix()
        try:
            source = full_path.read_text(encoding="utf-8")
        except OSError as err:
            print(f"error: failed to read {rel_path}: {err}", file=sys.stderr)
            return 2
        stripped = strip_rust_comments_and_strings(source)

        swizzles = find_swizzle_calls(stripped)
        if swizzles:
            swizzle_by_file[rel_path] = swizzles

        hooks = find_appkit_metal_hooks(stripped)
        if hooks:
            appkit_by_file[rel_path] = hooks

        if rel_path == ghostty_path_str:
            ghostty_unsafe_lines = count_unsafe_keywords(stripped)

        if rel_path == cockpit_rel:
            cockpit_total_loc, cockpit_prod_loc = measure_cockpit_shell_loc(source, stripped)

    errors: list[str] = []
    hints: list[str] = []

    # 1. ObjC swizzle calls & allowlist.
    total_swizzles = sum(len(hits) for hits in swizzle_by_file.values())
    for rel_path, hits in sorted(swizzle_by_file.items()):
        if rel_path not in swizzle_allow_set:
            for line_no, symbol in hits:
                errors.append(
                    f"objc-swizzle allowlist breach: {rel_path}:{line_no} calls `{symbol}` "
                    f"(not in objc_swizzle_allowlist)"
                )
    if total_swizzles > max_swizzles:
        errors.append(
            f"objc-swizzle ceiling breach: {total_swizzles} call(s) exceed max_objc_swizzle_calls ({max_swizzles})"
        )
        for rel_path, hits in sorted(swizzle_by_file.items()):
            for line_no, symbol in hits:
                errors.append(f"  {rel_path}:{line_no}: {symbol}")
    elif total_swizzles < max_swizzles:
        hints.append(
            f"ratchet-down hint: lower max_objc_swizzle_calls from {max_swizzles} to {total_swizzles}"
        )
    for rel_path in swizzle_allowlist:
        if rel_path not in swizzle_by_file:
            hints.append(
                f"ratchet-down hint: remove `{rel_path}` from objc_swizzle_allowlist (0 swizzle calls)"
            )

    # 2. ghostty_backend.rs unsafe count.
    ghostty_unsafe_count = len(ghostty_unsafe_lines)
    if ghostty_unsafe_count > max_ghostty_unsafe:
        lines_str = ", ".join(f"L{ln}" for ln in ghostty_unsafe_lines)
        errors.append(
            f"ghostty-unsafe ceiling breach: {ghostty_path_str} has {ghostty_unsafe_count} `unsafe` "
            f"token(s) ({lines_str}), exceeding max_ghostty_backend_unsafe ({max_ghostty_unsafe})"
        )
    elif ghostty_unsafe_count < max_ghostty_unsafe:
        hints.append(
            f"ratchet-down hint: lower max_ghostty_backend_unsafe from {max_ghostty_unsafe} to {ghostty_unsafe_count}"
        )

    # 3. cockpit_shell total & prod LOC.
    if cockpit_total_loc > max_cockpit_total:
        errors.append(
            f"cockpit-shell total LOC breach: {cockpit_rel} has {cockpit_total_loc} lines, "
            f"exceeding max_cockpit_shell_total_loc ({max_cockpit_total})"
        )
    elif cockpit_total_loc < max_cockpit_total:
        hints.append(
            f"ratchet-down hint: lower max_cockpit_shell_total_loc from {max_cockpit_total} to {cockpit_total_loc}"
        )

    if cockpit_prod_loc > max_cockpit_prod:
        errors.append(
            f"cockpit-shell prod LOC breach: {cockpit_rel} has {cockpit_prod_loc} prod lines, "
            f"exceeding max_cockpit_shell_prod_loc ({max_cockpit_prod})"
        )
    elif cockpit_prod_loc < max_cockpit_prod:
        hints.append(
            f"ratchet-down hint: lower max_cockpit_shell_prod_loc from {max_cockpit_prod} to {cockpit_prod_loc}"
        )

    # 4. AppKit / Metal hook allowlist.
    for rel_path, hits in sorted(appkit_by_file.items()):
        if rel_path not in appkit_allow_set:
            unique_syms = ", ".join(sorted({sym for _, sym in hits}))
            first_line = hits[0][0]
            errors.append(
                f"appkit-metal allowlist breach: {rel_path}:{first_line} uses [{unique_syms}] "
                f"(not in appkit_metal_hook_allowlist)"
            )
    for rel_path in appkit_allowlist:
        if rel_path not in appkit_by_file:
            hints.append(
                f"ratchet-down hint: remove `{rel_path}` from appkit_metal_hook_allowlist (0 hooks)"
            )

    if errors:
        print("override-ratchet failed (ADR-0006):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"override-ratchet ok: swizzles={total_swizzles}/{max_swizzles}, "
        f"ghostty_unsafe={ghostty_unsafe_count}/{max_ghostty_unsafe}, "
        f"cockpit_shell={cockpit_total_loc}/{max_cockpit_total} total "
        f"({cockpit_prod_loc}/{max_cockpit_prod} prod) [{cockpit_rel}], "
        f"appkit_metal_files={len(appkit_by_file)}/{len(appkit_allowlist)} allowlisted "
        f"(scanned {len(rust_files)} .rs files)"
    )
    for hint in hints:
        print(f"  {hint}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
