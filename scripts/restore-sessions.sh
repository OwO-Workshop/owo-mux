#!/usr/bin/env bash
# restore-sessions.sh: agent- and human-friendly session snapshot + idempotent restore CLI.
set -euo pipefail

if ! command -v python3 >/dev/null 2>&1; then
    printf '{"code":"missing_dependency","error":"python3 is required"}\n' >&2
    exit 1
fi

exec python3 -I - "$@" <<'PY'
from __future__ import annotations

import datetime
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
from typing import Any

SCHEMA_VERSION = 1
EXIT_USAGE = 2
EXIT_CTL_UNSUPPORTED = 3
DEFAULT_LOCAL_HOST = os.environ.get("CODE_BUDDY_LOCAL_HOST", "mbp")
DEFAULT_SHARED_TMUX_HOST = os.environ.get("CODE_BUDDY_SHARED_TMUX_HOST", "mini")
DEFAULT_LOCAL_TMUX_SOCKET = os.environ.get("CODE_BUDDY_LOCAL_TMUX_SOCKET", "code-buddy-local")
DEFAULT_LOCAL_TMUX_SESSION = os.environ.get("CODE_BUDDY_LOCAL_TMUX_SESSION", "code-buddy-local")
DEFAULT_SHARED_TMUX_SOCKET = os.environ.get("CODE_BUDDY_TMUX_SOCKET", "")
DEFAULT_SHARED_TMUX_SESSION = os.environ.get("CODE_BUDDY_TMUX_SESSION", "code-buddy")
APP_SUPPORT_DIR = pathlib.Path.home() / "Library" / "Application Support" / "code-buddy"
DEFAULT_SESSIONS_FILE = os.environ.get(
    "CODE_BUDDY_SESSIONS_FILE",
    str(APP_SUPPORT_DIR / "sessions.json"),
)
DEFAULT_SNAPSHOT_FILE = os.environ.get(
    "CODE_BUDDY_SNAPSHOT_FILE",
    str(APP_SUPPORT_DIR / "last-update-sessions.json"),
)
TMUX_PANE_FORMAT = "#{pane_id}\t#{window_name}\t#{pane_current_path}\t#{pane_current_command}"


def emit_error(code: str, message: str, exit_code: int = 1) -> int:
    payload = {"code": code, "error": message}
    print(json.dumps(payload), file=sys.stderr)
    return exit_code


def print_usage() -> None:
    print(
        """Usage:
  restore-sessions.sh snapshot [--out <path>] [--sessions-file <path>] [--code-buddy <bin>] [--socket <path>] [--tmux <bin>] [--local-host <id>]
  restore-sessions.sh restore [--from <path>] [--code-buddy <bin>] [--socket <path>] [--dry-run]""",
        file=sys.stderr,
    )


def normalize_cwd(raw: Any) -> str | None:
    if not isinstance(raw, str):
        return None
    stripped = raw.strip()
    if not stripped:
        return None
    if stripped != "/":
        stripped = stripped.rstrip("/")
    return stripped or "/"


def clean_str(raw: Any) -> str | None:
    if raw is None:
        return None
    if isinstance(raw, (int, float)) and not isinstance(raw, bool):
        return str(raw)
    if isinstance(raw, str):
        stripped = raw.strip()
        return stripped if stripped else None
    return None


def resolve_binary(preferred: str, fallbacks: tuple[str, ...] = ()) -> str | None:
    if "/" in preferred:
        return preferred if os.path.isfile(preferred) and os.access(preferred, os.X_OK) else None
    found = shutil.which(preferred)
    if found:
        return found
    for candidate in fallbacks:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def normalize_session_record(raw: dict[str, Any], source: str) -> dict[str, Any]:
    session_id = clean_str(raw.get("session_id") if "session_id" in raw else raw.get("id"))
    host_id = clean_str(raw.get("host_id") if "host_id" in raw else raw.get("host"))
    title = clean_str(raw.get("title") if "title" in raw else raw.get("window_name"))
    working_directory = normalize_cwd(
        raw.get("working_directory")
        if "working_directory" in raw
        else raw.get("cwd")
    )
    tmux_pane_id = clean_str(
        raw.get("tmux_pane_id")
        if "tmux_pane_id" in raw
        else raw.get("pane_id")
    )
    pane_command = clean_str(
        raw.get("pane_current_command")
        if "pane_current_command" in raw
        else raw.get("command")
    )
    linked_ticket_id = clean_str(raw.get("linked_ticket_id"))
    record: dict[str, Any] = {
        "session_id": session_id,
        "host_id": host_id,
        "title": title,
        "working_directory": working_directory,
        "tmux_pane_id": tmux_pane_id,
        "pane_current_command": pane_command,
        "source": source,
    }
    if linked_ticket_id is not None:
        record["linked_ticket_id"] = linked_ticket_id
    if isinstance(raw.get("active"), bool):
        record["active"] = raw["active"]
    return record


def extract_session_list(payload: Any, origin: str) -> list[dict[str, Any]]:
    if isinstance(payload, list):
        items = payload
    elif isinstance(payload, dict) and isinstance(payload.get("sessions"), list):
        items = payload["sessions"]
    else:
        raise ValueError(f"{origin} must be a JSON array or an object with a `sessions` array")
    result: list[dict[str, Any]] = []
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise ValueError(f"{origin} session entry #{idx} must be a JSON object")
        result.append(item)
    return result


def query_ctl_sessions(
    code_buddy_bin: str | None,
    socket_path: str | None,
) -> tuple[list[dict[str, Any]] | None, str | None, bool]:
    """Returns (sessions, warning_or_error, ctl_unsupported)."""
    if not code_buddy_bin:
        return None, "code-buddy binary not found; skipped ctl sessions list", False
    cmd = [code_buddy_bin, "ctl", "sessions", "list"]
    if socket_path:
        cmd.extend(["--socket", socket_path])
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.SubprocessError) as err:
        return None, f"failed to run `code-buddy ctl sessions list`: {err}", False

    if proc.returncode == 0:
        try:
            payload = json.loads(proc.stdout)
            items = extract_session_list(payload, "ctl sessions list")
        except (json.JSONDecodeError, ValueError) as err:
            return None, f"invalid JSON from `code-buddy ctl sessions list`: {err}", False
        return [normalize_session_record(item, "ctl") for item in items], None, False

    stderr = (proc.stderr or proc.stdout).strip()
    unsupported = proc.returncode == EXIT_USAGE or "unknown argument" in stderr.lower()
    if unsupported:
        return None, f"code-buddy ctl unsupported ({stderr or 'exit 2'})", True
    return None, f"code-buddy ctl sessions list exited {proc.returncode}: {stderr}", False


def query_tmux_panes(
    tmux_bin: str | None,
    socket_name: str,
    session_name: str,
    host_id: str,
    source_tag: str,
) -> tuple[list[dict[str, Any]], str | None]:
    if not tmux_bin:
        return [], None
    cmd = [tmux_bin]
    if socket_name:
        cmd.extend(["-L", socket_name])
    cmd.extend(["list-panes", "-t", session_name, "-F", TMUX_PANE_FORMAT])
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=5, check=False)
    except (OSError, subprocess.SubprocessError) as err:
        return [], f"failed to run tmux ({source_tag}): {err}"

    if proc.returncode != 0:
        err_text = (proc.stderr or "").strip().lower()
        benign_markers = (
            "no server running",
            "can't find session",
            "failed to connect",
            "no current client",
            "error connecting",
        )
        if not err_text or any(marker in err_text for marker in benign_markers):
            return [], None
        return [], f"tmux ({source_tag}) exited {proc.returncode}: {proc.stderr.strip()}"

    panes: list[dict[str, Any]] = []
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        while len(parts) < 4:
            parts.append("")
        pane_id, window_name, pane_path, pane_cmd = parts[:4]
        panes.append(
            normalize_session_record(
                {
                    "host_id": host_id,
                    "title": window_name or f"tmux {pane_id}",
                    "working_directory": pane_path,
                    "tmux_pane_id": pane_id,
                    "pane_current_command": pane_cmd,
                },
                source_tag,
            )
        )
    return panes, None


def merge_sessions(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    merged: list[dict[str, Any]] = []
    by_pane: dict[tuple[str | None, str], int] = {}
    by_tuple: dict[tuple[str | None, str | None, str | None], int] = {}

    for rec in records:
        host_id = rec.get("host_id")
        pane_id = rec.get("tmux_pane_id")
        title = rec.get("title")
        cwd = rec.get("working_directory")

        match_idx: int | None = None
        if pane_id is not None:
            match_idx = by_pane.get((host_id, pane_id))
        if match_idx is None:
            match_idx = by_tuple.get((host_id, title, cwd))

        if match_idx is not None:
            existing = merged[match_idx]
            for field in (
                "session_id",
                "host_id",
                "title",
                "working_directory",
                "tmux_pane_id",
                "pane_current_command",
                "linked_ticket_id",
            ):
                if existing.get(field) is None and rec.get(field) is not None:
                    existing[field] = rec[field]
            if existing.get("tmux_pane_id") is not None:
                by_pane.setdefault((existing.get("host_id"), existing["tmux_pane_id"]), match_idx)
            continue

        idx = len(merged)
        merged.append(rec)
        if pane_id is not None:
            by_pane[(host_id, pane_id)] = idx
        by_tuple[(host_id, title, cwd)] = idx

    return merged


def write_json_atomic(path_str: str, payload: dict[str, Any]) -> None:
    target = pathlib.Path(path_str)
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".snapshot-", suffix=".tmp", dir=str(target.parent))
    try:
        os.chmod(tmp_name, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, indent=2)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_name, target)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def run_snapshot(args: list[str]) -> int:
    out_path: str | None = None
    sessions_file = DEFAULT_SESSIONS_FILE
    code_buddy_arg = os.environ.get("CODE_BUDDY_BIN", "code-buddy")
    socket_path: str | None = os.environ.get("CODE_BUDDY_SOCKET") or None
    tmux_arg = os.environ.get("CODE_BUDDY_TMUX_BIN", "tmux")
    local_host = DEFAULT_LOCAL_HOST

    i = 0
    while i < len(args):
        flag = args[i]
        if flag in ("-h", "--help"):
            print_usage()
            return 0
        if flag in ("--out", "--sessions-file", "--code-buddy", "--socket", "--tmux", "--local-host"):
            if i + 1 >= len(args) or not args[i + 1]:
                return emit_error("missing_value", f"missing value after `{flag}`", EXIT_USAGE)
            val = args[i + 1]
            if flag == "--out":
                out_path = val
            elif flag == "--sessions-file":
                sessions_file = val
            elif flag == "--code-buddy":
                code_buddy_arg = val
            elif flag == "--socket":
                socket_path = val
            elif flag == "--tmux":
                tmux_arg = val
            elif flag == "--local-host":
                local_host = val
            i += 2
            continue
        return emit_error("unknown_argument", f"unknown argument for snapshot: `{flag}`", EXIT_USAGE)

    sources: list[str] = []
    warnings: list[str] = []
    collected: list[dict[str, Any]] = []

    cb_bin = resolve_binary(
        code_buddy_arg,
        (
            str(pathlib.Path.home() / ".local" / "bin" / "code-buddy"),
            str(pathlib.Path.home() / ".cargo" / "bin" / "code-buddy"),
        ),
    )
    ctl_sessions, ctl_warn, _ = query_ctl_sessions(cb_bin, socket_path)
    if ctl_sessions is not None:
        sources.append("ctl")
        collected.extend(ctl_sessions)
    elif ctl_warn:
        warnings.append(ctl_warn)

    sessions_path = pathlib.Path(sessions_file)
    if sessions_path.exists():
        try:
            raw_text = sessions_path.read_text(encoding="utf-8")
            raw_json = json.loads(raw_text)
            file_items = extract_session_list(raw_json, str(sessions_path))
        except (OSError, json.JSONDecodeError, ValueError) as err:
            return emit_error(
                "invalid_sessions_file",
                f"failed to read sessions file `{sessions_path}`: {err}",
                1,
            )
        sources.append("sessions_file")
        collected.extend(normalize_session_record(item, "sessions_file") for item in file_items)

    tmux_bin = resolve_binary(tmux_arg, ("/opt/homebrew/bin/tmux", "/usr/local/bin/tmux"))
    if tmux_bin:
        local_panes, local_warn = query_tmux_panes(
            tmux_bin,
            DEFAULT_LOCAL_TMUX_SOCKET,
            DEFAULT_LOCAL_TMUX_SESSION,
            local_host,
            f"tmux:{DEFAULT_LOCAL_TMUX_SESSION}",
        )
        if local_panes:
            sources.append(f"tmux:{DEFAULT_LOCAL_TMUX_SESSION}")
            collected.extend(local_panes)
        if local_warn:
            warnings.append(local_warn)

        shared_panes, shared_warn = query_tmux_panes(
            tmux_bin,
            DEFAULT_SHARED_TMUX_SOCKET,
            DEFAULT_SHARED_TMUX_SESSION,
            DEFAULT_SHARED_TMUX_HOST,
            f"tmux:{DEFAULT_SHARED_TMUX_SESSION}",
        )
        if shared_panes:
            sources.append(f"tmux:{DEFAULT_SHARED_TMUX_SESSION}")
            collected.extend(shared_panes)
        if shared_warn:
            warnings.append(shared_warn)

    snapshot = {
        "schema_version": SCHEMA_VERSION,
        "captured_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "sources": sources,
        "warnings": warnings,
        "sessions": merge_sessions(collected),
    }

    if out_path is not None:
        try:
            write_json_atomic(out_path, snapshot)
        except OSError as err:
            return emit_error("snapshot_write_failed", f"failed to write snapshot `{out_path}`: {err}", 1)

    print(json.dumps(snapshot, indent=2))
    return 0


def session_matches_live(candidate: dict[str, Any], live_sessions: list[dict[str, Any]]) -> dict[str, Any] | None:
    cand_host = candidate.get("host_id")
    cand_pane = candidate.get("tmux_pane_id")
    cand_title = candidate.get("title")
    cand_cwd = candidate.get("working_directory")

    if cand_pane is not None:
        for live in live_sessions:
            if live.get("tmux_pane_id") == cand_pane and (
                cand_host is None or live.get("host_id") is None or live.get("host_id") == cand_host
            ):
                return live

    for live in live_sessions:
        if (
            live.get("host_id") == cand_host
            and live.get("title") == cand_title
            and live.get("working_directory") == cand_cwd
        ):
            return live
    return None


def run_restore(args: list[str]) -> int:
    from_path = DEFAULT_SNAPSHOT_FILE
    code_buddy_arg = os.environ.get("CODE_BUDDY_BIN", "code-buddy")
    socket_path: str | None = os.environ.get("CODE_BUDDY_SOCKET") or None
    dry_run = False

    i = 0
    while i < len(args):
        flag = args[i]
        if flag in ("-h", "--help"):
            print_usage()
            return 0
        if flag == "--dry-run":
            dry_run = True
            i += 1
            continue
        if flag in ("--from", "--code-buddy", "--socket"):
            if i + 1 >= len(args) or not args[i + 1]:
                return emit_error("missing_value", f"missing value after `{flag}`", EXIT_USAGE)
            val = args[i + 1]
            if flag == "--from":
                from_path = val
            elif flag == "--code-buddy":
                code_buddy_arg = val
            elif flag == "--socket":
                socket_path = val
            i += 2
            continue
        return emit_error("unknown_argument", f"unknown argument for restore: `{flag}`", EXIT_USAGE)

    snapshot_path = pathlib.Path(from_path)
    if not snapshot_path.is_file():
        return emit_error("snapshot_not_found", f"snapshot file not found: `{snapshot_path}`", 1)

    try:
        raw_snapshot = json.loads(snapshot_path.read_text(encoding="utf-8"))
        discovered = [
            normalize_session_record(item, "snapshot")
            for item in extract_session_list(raw_snapshot, str(snapshot_path))
        ]
    except (OSError, json.JSONDecodeError, ValueError) as err:
        return emit_error("invalid_snapshot_file", f"failed to parse snapshot `{snapshot_path}`: {err}", 1)

    cb_bin = resolve_binary(
        code_buddy_arg,
        (
            str(pathlib.Path.home() / ".local" / "bin" / "code-buddy"),
            str(pathlib.Path.home() / ".cargo" / "bin" / "code-buddy"),
        ),
    )
    if not cb_bin:
        return emit_error("missing_code_buddy", f"code-buddy binary not found: `{code_buddy_arg}`", 1)

    live_sessions, ctl_err, ctl_unsupported = query_ctl_sessions(cb_bin, socket_path)
    if live_sessions is None:
        if ctl_unsupported:
            return emit_error("ctl_unsupported", ctl_err or "code-buddy ctl is unsupported", EXIT_CTL_UNSUPPORTED)
        return emit_error("ctl_list_failed", ctl_err or "failed to list live sessions", 1)

    already_running: list[dict[str, Any]] = []
    restored: list[dict[str, Any]] = []
    skipped: list[dict[str, Any]] = []
    errors: list[dict[str, Any]] = []

    for item in discovered:
        matched = session_matches_live(item, live_sessions)
        if matched is not None:
            already_running.append(
                {
                    "host_id": item.get("host_id"),
                    "title": item.get("title"),
                    "working_directory": item.get("working_directory"),
                    "tmux_pane_id": item.get("tmux_pane_id"),
                    "live_session_id": matched.get("session_id"),
                }
            )
            continue

        if not any((item.get("host_id"), item.get("title"), item.get("working_directory"))):
            skipped.append({"session": item, "reason": "missing_identity"})
            continue

        if dry_run:
            planned = {
                "host_id": item.get("host_id"),
                "title": item.get("title"),
                "working_directory": item.get("working_directory"),
                "dry_run": True,
            }
            restored.append(planned)
            live_sessions.append(item)
            continue

        cmd = [cb_bin, "ctl", "sessions", "create"]
        if item.get("host_id"):
            cmd.extend(["--host", item["host_id"]])
        if item.get("title"):
            cmd.extend(["--title", item["title"]])
        if item.get("working_directory"):
            cmd.extend(["--cwd", item["working_directory"]])
        if socket_path:
            cmd.extend(["--socket", socket_path])

        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15, check=False)
        except (OSError, subprocess.SubprocessError) as err:
            errors.append({"session": item, "error": str(err)})
            continue

        if proc.returncode != 0:
            errors.append(
                {
                    "session": item,
                    "exit_code": proc.returncode,
                    "error": (proc.stderr or proc.stdout).strip(),
                }
            )
            continue

        created_id: Any = None
        if proc.stdout.strip():
            try:
                created_payload = json.loads(proc.stdout)
                if isinstance(created_payload, dict):
                    created_id = created_payload.get("session_id", created_payload.get("id"))
            except json.JSONDecodeError:
                created_id = None

        restored_entry = {
            "session_id": created_id,
            "host_id": item.get("host_id"),
            "title": item.get("title"),
            "working_directory": item.get("working_directory"),
        }
        restored.append(restored_entry)
        live_sessions.append(
            normalize_session_record(
                {
                    "session_id": created_id,
                    "host_id": item.get("host_id"),
                    "title": item.get("title"),
                    "working_directory": item.get("working_directory"),
                    "tmux_pane_id": item.get("tmux_pane_id"),
                },
                "restored",
            )
        )

    result = {
        "discovered": discovered,
        "already_running": already_running,
        "restored": restored,
        "skipped": skipped,
        "errors": errors,
    }
    print(json.dumps(result, indent=2))
    return 1 if errors else 0


def main(argv: list[str]) -> int:
    if not argv or argv[0] in ("-h", "--help"):
        print_usage()
        return 0
    subcommand, rest = argv[0], argv[1:]
    if subcommand == "snapshot":
        return run_snapshot(rest)
    if subcommand == "restore":
        return run_restore(rest)
    return emit_error("unknown_subcommand", f"unknown subcommand: `{subcommand}`", EXIT_USAGE)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
PY
