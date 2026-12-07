#!/usr/bin/env bash
# restore-sessions.sh: agent- and human-friendly session snapshot + idempotent restore CLI.
set -euo pipefail

if ! command -v python3 >/dev/null 2>&1; then
    printf '{"code":"missing_dependency","error":"python3 is required"}\n' >&2
    exit 1
fi

exec python3 -I - "$@" <<'PY'
from __future__ import annotations

import argparse
import collections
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
FALLBACK_LOCAL_HOST_ID = "local"
FALLBACK_LOCAL_TMUX_SOCKET = "owo-mux-local"
FALLBACK_LOCAL_TMUX_SESSION = "owo-mux-local"
ENV_LOCAL_HOST = os.environ.get("OWO_MUX_LOCAL_HOST", "").strip()
ENV_LOCAL_TMUX_SOCKET = os.environ.get("OWO_MUX_LOCAL_TMUX_SOCKET", "").strip()
ENV_LOCAL_TMUX_SESSION = os.environ.get("OWO_MUX_LOCAL_TMUX_SESSION", "").strip()
APP_SUPPORT_DIR = pathlib.Path.home() / "Library" / "Application Support" / "owo" / "mux"
LEGACY_APP_SUPPORT_DIR = pathlib.Path.home() / "Library" / "Application Support" / "owo-mux"
DEFAULT_SESSIONS_FILE = os.environ.get(
    "OWO_MUX_SESSIONS_FILE",
    str(APP_SUPPORT_DIR / "sessions.json"),
)
DEFAULT_SNAPSHOT_FILE = os.environ.get(
    "OWO_MUX_SNAPSHOT_FILE",
    str(APP_SUPPORT_DIR / "last-update-sessions.json"),
)
TMUX_PANE_FORMAT = "#{pane_id}\t#{window_name}\t#{pane_current_path}\t#{pane_current_command}\t#{pane_dead}"
OWO_MUX_FALLBACKS = (
    str(pathlib.Path.home() / ".local" / "bin" / "owo-mux"),
    str(pathlib.Path.home() / ".cargo" / "bin" / "owo-mux"),
)
TMUX_FALLBACKS = ("/opt/homebrew/bin/tmux", "/usr/local/bin/tmux")


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> Any:
        print(json.dumps({"code": "invalid_arguments", "error": message}), file=sys.stderr)
        raise SystemExit(EXIT_USAGE)


def emit_error(code: str, message: str, exit_code: int = 1) -> int:
    print(json.dumps({"code": code, "error": message}), file=sys.stderr)
    return exit_code


def first_present(mapping: dict[str, Any], *keys: str) -> Any:
    for key in keys:
        val = mapping.get(key)
        if val is not None:
            return val
    return None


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
    if raw is None or isinstance(raw, bool):
        return None
    if isinstance(raw, (int, float)):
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
    return {
        "session_id": clean_str(first_present(raw, "session_id", "id")),
        "host_id": clean_str(first_present(raw, "host_id", "host")),
        "title": clean_str(first_present(raw, "title", "window_name")),
        "working_directory": normalize_cwd(first_present(raw, "working_directory", "cwd")),
        "tmux_pane_id": clean_str(first_present(raw, "tmux_pane_id", "pane_id")),
        "pane_current_command": clean_str(first_present(raw, "pane_current_command", "command")),
        "source": source,
    }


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
    owo_mux_bin: str | None,
    socket_path: str | None,
) -> tuple[list[dict[str, Any]] | None, str | None, bool]:
    """Returns (sessions, warning_or_error, ctl_unsupported)."""
    if not owo_mux_bin:
        return None, "owo-mux binary not found; skipped ctl sessions list", False
    cmd = [owo_mux_bin, "ctl", "sessions", "list"]
    if socket_path:
        cmd.extend(["--socket", socket_path])
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.SubprocessError) as err:
        return None, f"failed to run `owo-mux ctl sessions list`: {err}", False

    if proc.returncode == 0:
        try:
            payload = json.loads(proc.stdout)
            items = extract_session_list(payload, "ctl sessions list")
        except (json.JSONDecodeError, ValueError) as err:
            return None, f"invalid JSON from `owo-mux ctl sessions list`: {err}", False
        return [normalize_session_record(item, "ctl") for item in items], None, False

    stderr = (proc.stderr or proc.stdout).strip()
    lower = stderr.lower()
    unsupported = (
        ("unknown argument" in lower or "unknown subcommand" in lower or "unrecognized" in lower)
        and "ctl" in lower
    )
    if unsupported:
        return None, f"owo-mux ctl unsupported ({stderr})", True
    return None, f"owo-mux ctl sessions list exited {proc.returncode}: {stderr}", False


def resolve_config_paths() -> tuple[pathlib.Path, pathlib.Path] | None:
    xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
    if xdg:
        base = pathlib.Path(xdg)
    else:
        home = os.environ.get("HOME", "").strip()
        if not home:
            return None
        base = pathlib.Path(home) / ".config"
    return base / "owo" / "mux.toml", base / "code-buddy" / "config.toml"


def read_config_text_with_fallback() -> tuple[pathlib.Path | None, str | None, str | None]:
    """Reads canonical `owo/mux.toml`, falling back to legacy `code-buddy/config.toml` only on FileNotFoundError."""
    paths = resolve_config_paths()
    if paths is None:
        return None, None, None
    primary, legacy = paths
    try:
        return primary, primary.read_text(encoding="utf-8"), None
    except FileNotFoundError:
        pass
    except OSError as err:
        return primary, None, f"failed to read `{primary}` for [local] config: {err}"
    try:
        text = legacy.read_text(encoding="utf-8")
        print(
            "owo-mux: reading legacy ~/.config/code-buddy/config.toml; migrate to ~/.config/owo/mux.toml (removed next release)",
            file=sys.stderr,
        )
        return legacy, text, None
    except FileNotFoundError:
        return None, None, None
    except OSError as err:
        return legacy, None, f"failed to read `{legacy}` for [local] config: {err}"


def parse_local_section_fallback(toml_text: str) -> dict[str, Any]:
    """Minimal stdlib fallback parser for the `[local]` table on Python < 3.11."""
    local: dict[str, Any] = {}
    in_local = False
    for raw_line in toml_text.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("[") and line.endswith("]"):
            in_local = line[1:-1].strip() == "local"
            continue
        if not in_local or "=" not in line:
            continue
        key, val = (part.strip() for part in line.split("=", 1))
        if val in ("true", "false"):
            local[key] = val == "true"
        elif len(val) >= 2 and val[0] == val[-1] and val[0] in ('"', "'"):
            local[key] = val[1:-1]
    return local


def load_local_tmux_config(
    cli_local_host: str | None,
) -> tuple[str, bool, str, str, str | None]:
    """Resolves (local_host_id, persistent_tmux, tmux_socket, tmux_session, warning)."""
    cfg_local: dict[str, Any] = {}
    cfg_path, raw_text, warning = read_config_text_with_fallback()
    if raw_text is not None:
        try:
            try:
                import tomllib  # type: ignore[import-not-found]

                parsed = tomllib.loads(raw_text)
                if isinstance(parsed, dict) and isinstance(parsed.get("local"), dict):
                    cfg_local = parsed["local"]
            except ImportError:
                cfg_local = parse_local_section_fallback(raw_text)
        except ValueError as err:
            warning = f"failed to read `{cfg_path}` for [local] config: {err}"

    cfg_host_id = clean_str(cfg_local.get("id"))
    cfg_socket = clean_str(cfg_local.get("tmux_socket"))
    cfg_session = clean_str(cfg_local.get("tmux_session"))
    persistent_raw = cfg_local.get("persistent_tmux")
    persistent_tmux = persistent_raw if isinstance(persistent_raw, bool) else True

    local_host_id = clean_str(cli_local_host) or ENV_LOCAL_HOST or cfg_host_id or FALLBACK_LOCAL_HOST_ID
    tmux_socket = ENV_LOCAL_TMUX_SOCKET or cfg_socket or FALLBACK_LOCAL_TMUX_SOCKET
    tmux_session = ENV_LOCAL_TMUX_SESSION or cfg_session or FALLBACK_LOCAL_TMUX_SESSION
    return local_host_id, persistent_tmux, tmux_socket, tmux_session, warning


def query_tmux_panes(
    tmux_bin: str | None,
    socket_name: str,
    session_name: str,
    host_id: str | None,
    source_tag: str,
) -> tuple[list[dict[str, Any]], str | None]:
    if not tmux_bin:
        return [], None
    cmd = [tmux_bin]
    if socket_name:
        cmd.extend(["-L", socket_name])
    # -s lists panes across all windows in the session; `=` disables prefix matching against personal sessions.
    cmd.extend(["list-panes", "-s", "-t", f"={session_name}", "-F", TMUX_PANE_FORMAT])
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
        if err_text and any(marker in err_text for marker in benign_markers):
            return [], None
        return [], f"tmux ({source_tag}) exited {proc.returncode}: {(proc.stderr or '').strip()}"

    panes: list[dict[str, Any]] = []
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        while len(parts) < 5:
            parts.append("")
        pane_id, window_name, pane_path, pane_cmd, pane_dead = parts[:5]
        if pane_dead.strip() == "1":
            continue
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


def records_conflict_on_identity(a: dict[str, Any], b: dict[str, Any]) -> bool:
    if a.get("host_id") and b.get("host_id") and a["host_id"] != b["host_id"]:
        return True
    if a.get("tmux_pane_id") and b.get("tmux_pane_id") and a["tmux_pane_id"] != b["tmux_pane_id"]:
        return True
    return False


def find_merge_target(rec: dict[str, Any], merged: list[dict[str, Any]]) -> int | None:
    host_id = rec.get("host_id")
    pane_id = rec.get("tmux_pane_id")
    session_id = rec.get("session_id")
    title = rec.get("title")
    cwd = rec.get("working_directory")

    if pane_id is not None:
        for idx, existing in enumerate(merged):
            if existing.get("tmux_pane_id") == pane_id and not records_conflict_on_identity(existing, rec):
                return idx

    if session_id is not None:
        for idx, existing in enumerate(merged):
            if existing.get("session_id") == session_id and not records_conflict_on_identity(existing, rec):
                return idx

    for idx, existing in enumerate(merged):
        if records_conflict_on_identity(existing, rec):
            continue
        if existing.get("session_id") and session_id and existing["session_id"] != session_id:
            continue
        # Only fall back to (host, title, cwd) when records don't carry distinct pane/session IDs.
        if (
            existing.get("host_id") == host_id
            and existing.get("title") == title
            and existing.get("working_directory") == cwd
            and (host_id is not None or title is not None or cwd is not None)
        ):
            return idx
    return None


def merge_sessions(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    merged: list[dict[str, Any]] = []
    for rec in records:
        match_idx = find_merge_target(rec, merged)
        if match_idx is not None:
            existing = merged[match_idx]
            for field in (
                "session_id",
                "host_id",
                "title",
                "working_directory",
                "tmux_pane_id",
                "pane_current_command",
            ):
                if existing.get(field) is None and rec.get(field) is not None:
                    existing[field] = rec[field]
            continue
        merged.append(dict(rec))
    return merged


def ensure_private_parent(parent: pathlib.Path) -> None:
    parts = parent.parts
    owo_idx = None
    for idx in range(len(parts) - 2):
        if parts[idx : idx + 3] == ("Library", "Application Support", "owo"):
            owo_idx = idx
    if owo_idx is not None:
        base = pathlib.Path(*parts[: owo_idx + 2])
        base.mkdir(parents=True, exist_ok=True)
        cursor = base
        for part in parts[owo_idx + 2 :]:
            cursor = cursor / part
            if cursor.is_symlink() or (cursor.exists() and not cursor.is_dir()):
                raise OSError(f"refusing symlink or non-directory private path: {cursor}")
            cursor.mkdir(mode=0o700, exist_ok=True)
            os.chmod(cursor, 0o700)
        return
    if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
        raise OSError(f"refusing symlink or non-directory parent path: {parent}")
    parent.mkdir(parents=True, exist_ok=True)


def resolve_with_legacy_fallback(path: pathlib.Path, explicit: bool) -> pathlib.Path:
    if path.is_symlink():
        raise OSError(f"refusing symlink state file: {path}")
    if path.exists() or explicit:
        return path
    try:
        rel = path.relative_to(APP_SUPPORT_DIR)
    except ValueError:
        return path
    legacy = LEGACY_APP_SUPPORT_DIR / rel
    if legacy.is_symlink():
        raise OSError(f"refusing symlink legacy state file: {legacy}")
    if legacy.is_file():
        return legacy
    return path


def write_json_atomic(path_str: str, payload: dict[str, Any]) -> None:
    target = pathlib.Path(path_str)
    if target.is_symlink():
        raise OSError(f"refusing to overwrite symlink: {target}")
    ensure_private_parent(target.parent)
    fd, tmp_name = tempfile.mkstemp(prefix=".snapshot-", suffix=".tmp", dir=str(target.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            os.chmod(tmp_name, 0o600)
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


def run_snapshot(ns: argparse.Namespace) -> int:
    sources: list[str] = []
    warnings: list[str] = []
    collected: list[dict[str, Any]] = []

    cb_bin = resolve_binary(ns.owo_mux, OWO_MUX_FALLBACKS)
    ctl_sessions, ctl_warn, _ = query_ctl_sessions(cb_bin, ns.socket)
    if ctl_sessions is not None:
        sources.append("ctl")
        collected.extend(ctl_sessions)
    else:
        if ctl_warn:
            warnings.append(ctl_warn)

        sessions_path = resolve_with_legacy_fallback(
            pathlib.Path(ns.sessions_file or DEFAULT_SESSIONS_FILE),
            explicit=ns.sessions_file is not None,
        )
        if sessions_path.exists():
            try:
                raw_json = json.loads(sessions_path.read_text(encoding="utf-8"))
                file_items = extract_session_list(raw_json, str(sessions_path))
            except (OSError, json.JSONDecodeError, ValueError) as err:
                return emit_error(
                    "invalid_sessions_file",
                    f"failed to read sessions file `{sessions_path}`: {err}",
                    1,
                )
            sources.append("sessions_file")
            collected.extend(normalize_session_record(item, "sessions_file") for item in file_items)
        elif ns.sessions_file is not None:
            return emit_error(
                "sessions_file_not_found",
                f"sessions file not found: `{sessions_path}`",
                1,
            )

        local_host_id, persistent_tmux, local_tmux_socket, local_tmux_session, cfg_warn = (
            load_local_tmux_config(ns.local_host)
        )
        if cfg_warn:
            warnings.append(cfg_warn)

        tmux_bin = resolve_binary(ns.tmux, TMUX_FALLBACKS)
        if tmux_bin and persistent_tmux:
            local_panes, local_warn = query_tmux_panes(
                tmux_bin,
                local_tmux_socket,
                local_tmux_session,
                local_host_id,
                f"tmux:{local_tmux_session}",
            )
            if local_panes:
                sources.append(f"tmux:{local_tmux_session}")
                collected.extend(local_panes)
            if local_warn:
                warnings.append(local_warn)

    snapshot = {
        "schema_version": SCHEMA_VERSION,
        "captured_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "sources": sources,
        "warnings": warnings,
        "sessions": merge_sessions(collected),
    }

    if ns.out is not None:
        try:
            write_json_atomic(ns.out, snapshot)
        except OSError as err:
            return emit_error("snapshot_write_failed", f"failed to write snapshot `{ns.out}`: {err}", 1)

    print(json.dumps(snapshot, indent=2))
    return 0


def has_identity(item: dict[str, Any]) -> bool:
    return any((item.get("host_id"), item.get("title"), item.get("working_directory")))


def match_live_sessions(
    discovered: list[dict[str, Any]],
    live_sessions: list[dict[str, Any]],
) -> dict[int, int]:
    """Matches pre-restart snapshot items to post-restart live sessions in priority order:
    1. Canonical persistent tmux identity: `(host_id, tmux_pane_id)` (ignoring ephemeral `session_id`).
    2. Exact `(host_id, title, working_directory)` with non-conflicting durable identity.
    3. Relaxed ephemeral PTY fallback: `(host_id, working_directory)` when live ephemeral count >= snapshot count.
    """
    matched: dict[int, int] = {}
    used_live: set[int] = set()

    # Pass 1: canonical (host_id, tmux_pane_id) match.
    for disc_idx, candidate in enumerate(discovered):
        if not has_identity(candidate):
            continue
        cand_pane = candidate.get("tmux_pane_id")
        if cand_pane is None:
            continue
        for live_idx, live in enumerate(live_sessions):
            if live_idx in used_live:
                continue
            if live.get("tmux_pane_id") == cand_pane and not records_conflict_on_identity(live, candidate):
                matched[disc_idx] = live_idx
                used_live.add(live_idx)
                break

    # Pass 2: exact (host_id, title, working_directory) match.
    for disc_idx, candidate in enumerate(discovered):
        if disc_idx in matched or not has_identity(candidate):
            continue
        cand_host = candidate.get("host_id")
        cand_title = candidate.get("title")
        cand_cwd = candidate.get("working_directory")
        for live_idx, live in enumerate(live_sessions):
            if live_idx in used_live:
                continue
            if records_conflict_on_identity(live, candidate):
                continue
            if (
                live.get("host_id") == cand_host
                and live.get("title") == cand_title
                and live.get("working_directory") == cand_cwd
            ):
                matched[disc_idx] = live_idx
                used_live.add(live_idx)
                break

    # Pass 3: relaxed ephemeral PTY fallback on (host_id, working_directory) when remaining pane counts match.
    def ephemeral_key(record: dict[str, Any]) -> tuple[str, str] | None:
        if record.get("tmux_pane_id") is not None:
            return None
        host = record.get("host_id")
        cwd = record.get("working_directory")
        return (host, cwd) if host is not None and cwd is not None else None

    snap_ephemeral_counts = collections.Counter(
        key
        for disc_idx, candidate in enumerate(discovered)
        if disc_idx not in matched and (key := ephemeral_key(candidate)) is not None
    )
    live_ephemeral_counts = collections.Counter(
        key
        for live_idx, live in enumerate(live_sessions)
        if live_idx not in used_live and (key := ephemeral_key(live)) is not None
    )

    for disc_idx, candidate in enumerate(discovered):
        if disc_idx in matched:
            continue
        key = ephemeral_key(candidate)
        if key is None or live_ephemeral_counts[key] < snap_ephemeral_counts[key]:
            continue
        for live_idx, live in enumerate(live_sessions):
            if live_idx in used_live:
                continue
            if ephemeral_key(live) == key:
                matched[disc_idx] = live_idx
                used_live.add(live_idx)
                break

    return matched


def run_restore(ns: argparse.Namespace) -> int:
    from_path = ns.from_path
    try:
        if from_path == "-":
            raw_text = sys.stdin.read()
            origin = "<stdin>"
        else:
            snapshot_path = resolve_with_legacy_fallback(
                pathlib.Path(from_path),
                explicit=from_path != DEFAULT_SNAPSHOT_FILE,
            )
            if not snapshot_path.is_file():
                return emit_error("snapshot_not_found", f"snapshot file not found: `{snapshot_path}`", 1)
            raw_text = snapshot_path.read_text(encoding="utf-8")
            origin = str(snapshot_path)
        raw_snapshot = json.loads(raw_text)
        discovered = [
            normalize_session_record(item, "snapshot")
            for item in extract_session_list(raw_snapshot, origin)
        ]
    except (OSError, json.JSONDecodeError, ValueError) as err:
        return emit_error("invalid_snapshot_file", f"failed to parse snapshot `{from_path}`: {err}", 1)

    cb_bin = resolve_binary(ns.owo_mux, OWO_MUX_FALLBACKS)
    if not cb_bin:
        return emit_error("missing_owo_mux", f"owo-mux binary not found: `{ns.owo_mux}`", 1)

    live_sessions, ctl_err, ctl_unsupported = query_ctl_sessions(cb_bin, ns.socket)
    if live_sessions is None:
        if ctl_unsupported:
            return emit_error("ctl_unsupported", ctl_err or "owo-mux ctl is unsupported", EXIT_CTL_UNSUPPORTED)
        return emit_error("ctl_list_failed", ctl_err or "failed to list live sessions", 1)

    already_running: list[dict[str, Any]] = []
    restored: list[dict[str, Any]] = []
    skipped: list[dict[str, Any]] = []
    errors: list[dict[str, Any]] = []
    matched_indices = match_live_sessions(discovered, live_sessions)

    for disc_idx, item in enumerate(discovered):
        if not has_identity(item):
            skipped.append({"session": item, "reason": "missing_identity"})
            continue

        match_idx = matched_indices.get(disc_idx)
        if match_idx is not None:
            matched = live_sessions[match_idx]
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

        cmd = [cb_bin, "ctl", "sessions", "create"]
        if item.get("host_id"):
            cmd.extend(["--host", item["host_id"]])
        if item.get("title"):
            cmd.extend(["--title", item["title"]])
        if item.get("working_directory"):
            cmd.extend(["--cwd", item["working_directory"]])
        if ns.socket:
            cmd.extend(["--socket", ns.socket])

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
                if not isinstance(created_payload, dict):
                    raise ValueError("expected JSON object from `ctl sessions create`")
                created_id = first_present(created_payload, "session_id", "id")
            except (json.JSONDecodeError, ValueError) as err:
                errors.append({"session": item, "error": f"invalid JSON from create: {err}"})
                continue

        restored.append(
            {
                "session_id": created_id,
                "host_id": item.get("host_id"),
                "title": item.get("title"),
                "working_directory": item.get("working_directory"),
            }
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


def build_parser() -> JsonArgumentParser:
    parser = JsonArgumentParser(prog="restore-sessions.sh")
    sub = parser.add_subparsers(dest="subcommand")

    snap = sub.add_parser("snapshot", help="Snapshot live OwO Mux sessions to JSON")
    snap.add_argument("--out", default=None)
    snap.add_argument("--sessions-file", default=None)
    snap.add_argument("--owo-mux", default=os.environ.get("OWO_MUX_BIN", "owo-mux"))
    snap.add_argument("--socket", default=os.environ.get("OWO_MUX_SOCKET") or None)
    snap.add_argument("--tmux", default=os.environ.get("OWO_MUX_TMUX_BIN", "tmux"))
    snap.add_argument("--local-host", default=None)

    rest = sub.add_parser("restore", help="Restore missing sessions from a snapshot JSON")
    rest.add_argument("--from", dest="from_path", default=DEFAULT_SNAPSHOT_FILE)
    rest.add_argument("--owo-mux", default=os.environ.get("OWO_MUX_BIN", "owo-mux"))
    rest.add_argument("--socket", default=os.environ.get("OWO_MUX_SOCKET") or None)
    return parser


def main(argv: list[str]) -> int:
    parser = build_parser()
    if not argv:
        parser.print_help(sys.stderr)
        return EXIT_USAGE
    ns = parser.parse_args(argv)
    if ns.subcommand == "snapshot":
        return run_snapshot(ns)
    if ns.subcommand == "restore":
        return run_restore(ns)
    return emit_error("unknown_subcommand", f"unknown subcommand: `{ns.subcommand}`", EXIT_USAGE)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
PY
