#!/usr/bin/env bash
# update-from-remote.sh: pull-only updater from a remote build host.
# Snapshots live sessions, pulls play-kit/ from --source via rsync into --dest (without creating $PATH symlinks),
# cleanly restarts OwO Mux, waits for health, and restores any un-reattached sessions.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 --source <rsync-src> [--dest <dir>] [--restore] [--no-restart] [--allow-orchestrate] [--socket <path>]

Options:
  --source <src>        Required rsync source (or set OWO_MUX_PULL_SOURCE), e.g. devbox:~/projects/owo-mux/play-kit/
  --dest <dir>          Install destination (default: ~/.local/share/owo-mux)
  --restore             Fail loudly if session restore cannot run via \`owo-mux ctl\`
  --no-restart          Pull into --dest without quitting or relaunching OwO Mux
  --allow-orchestrate   Relaunch OwO Mux with --allow-orchestrate enabled
  --socket <path>       Override OwO Mux Unix control socket path
  -h, --help            Print this help message
USAGE
}

if ! command -v python3 >/dev/null 2>&1; then
    echo "error: python3 is required" >&2
    exit 1
fi
if ! command -v rsync >/dev/null 2>&1; then
    echo "error: rsync is required" >&2
    exit 1
fi

SCRIPT_PATH="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(dirname "${SCRIPT_PATH}")"
RESTORE_SCRIPT="${SCRIPT_DIR}/restore-sessions.sh"
PULL_SOURCE="${OWO_MUX_PULL_SOURCE:-}"
DEST_DIR="${OWO_MUX_DEST_DIR:-${HOME}/.local/share/owo-mux}"
APP_SUPPORT_DIR="${HOME}/Library/Application Support/owo/mux"
SNAPSHOT_FILE="${OWO_MUX_SNAPSHOT_FILE:-${APP_SUPPORT_DIR}/last-update-sessions.json}"
LAUNCH_LOG="${OWO_MUX_LAUNCH_LOG:-${HOME}/Library/Logs/owo-mux-update.log}"
SOCKET_PATH="${OWO_MUX_SOCKET:-}"
PS_BIN="${OWO_MUX_PS_BIN:-ps}"
QUIT_TIMEOUT_SECS="${OWO_MUX_QUIT_TIMEOUT_SECS:-10}"
HEALTH_TIMEOUT_SECS="${OWO_MUX_HEALTH_TIMEOUT_SECS:-15}"
TMUX_SYNC_TIMEOUT_SECS="${OWO_MUX_TMUX_SYNC_TIMEOUT_SECS:-8}"
FORCE_RESTORE=0
NO_RESTART=0
ALLOW_ORCHESTRATE=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --restore)
            FORCE_RESTORE=1
            shift
            ;;
        --no-restart)
            NO_RESTART=1
            shift
            ;;
        --allow-orchestrate)
            ALLOW_ORCHESTRATE=1
            shift
            ;;
        --source)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: missing value after --source" >&2; exit 2; }
            PULL_SOURCE="$2"
            shift 2
            ;;
        --dest)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: missing value after --dest" >&2; exit 2; }
            DEST_DIR="$2"
            shift 2
            ;;
        --socket)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: missing value after --socket" >&2; exit 2; }
            SOCKET_PATH="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done

# Validate configuration before any side effects (PROG-064, PROG-075).
if [[ ! -f "${RESTORE_SCRIPT}" || ! -x "${RESTORE_SCRIPT}" ]]; then
    echo "error: restore script not found or not executable: ${RESTORE_SCRIPT}" >&2
    exit 1
fi
if ! command -v "${PS_BIN}" >/dev/null 2>&1; then
    echo "error: ps binary not found: ${PS_BIN}" >&2
    exit 1
fi
if [[ -z "${PULL_SOURCE}" ]]; then
    echo "error: --source <rsync-src> (or OWO_MUX_PULL_SOURCE) is required" >&2
    usage
    exit 2
fi
if [[ "${PULL_SOURCE}" == -* ]]; then
    echo "error: invalid --source value (cannot start with '-'): ${PULL_SOURCE}" >&2
    usage
    exit 2
fi
if [[ -z "${DEST_DIR}" ]]; then
    echo "error: destination directory must be non-empty" >&2
    exit 2
fi
if [[ "${DEST_DIR}" == -* ]]; then
    echo "error: invalid --dest value (cannot start with '-'): ${DEST_DIR}" >&2
    usage
    exit 2
fi
if [[ ! "${QUIT_TIMEOUT_SECS}" =~ ^[0-9]+$ || ! "${HEALTH_TIMEOUT_SECS}" =~ ^[0-9]+$ || ! "${TMUX_SYNC_TIMEOUT_SECS}" =~ ^[0-9]+$ ]]; then
    echo "error: timeout settings must be non-negative integers (quit=${QUIT_TIMEOUT_SECS}, health=${HEALTH_TIMEOUT_SECS}, tmux_sync=${TMUX_SYNC_TIMEOUT_SECS})" >&2
    exit 2
fi

socket_args=()
if [[ -n "${SOCKET_PATH}" ]]; then
    socket_args=(--socket "${SOCKET_PATH}")
fi

# Query the local OwO Mux control.sock directly via JSON-RPC 2.0 (One-CLI compatible, no $PATH owo-mux CLI needed).
rpc_control_sock() {
    local method="$1"
    local params_json="${2:-null}"
    python3 -I - "${SOCKET_PATH}" "${method}" "${params_json}" <<'PY'
import json, os, socket, sys

sock_path = sys.argv[1] or os.path.expanduser("~/Library/Application Support/owo/mux/control.sock")
if not os.path.exists(sock_path):
    sys.exit(2)
req = {"jsonrpc": "2.0", "id": 1, "method": sys.argv[2]}
if sys.argv[3] != "null":
    req["params"] = json.loads(sys.argv[3])
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(2.0)
try:
    s.connect(sock_path)
    s.sendall((json.dumps(req) + "\n").encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(65536)
        if not chunk:
            break
        buf += chunk
finally:
    s.close()
if not buf:
    sys.exit(1)
resp = json.loads(buf.splitlines()[0].decode("utf-8"))
if "error" in resp:
    sys.exit(1)
print(json.dumps(resp.get("result", {})))
PY
}

# List only desktop GUI `owo-mux` PIDs, excluding `owo-mux mcp`, `health`, and `ctl` child bridges.
running_gui_pids() {
    local ps_out
    if ! ps_out="$("${PS_BIN}" -eo pid=,args=)"; then
        echo "error: failed to inspect running processes via ${PS_BIN}" >&2
        return 1
    fi
    PS_OUT="${ps_out}" python3 -I - "${SOCKET_PATH}" <<'PY'
import os, shlex, sys

socket_filter = sys.argv[1]
skip_subcommands = {"mcp", "health", "ctl", "-h", "--help"}
my_pid = os.getpid()

for line in os.environ.get("PS_OUT", "").splitlines():
    stripped = line.strip()
    if not stripped:
        continue
    parts = stripped.split(None, 1)
    if len(parts) < 2 or not parts[0].isdigit():
        continue
    pid = int(parts[0])
    if pid == my_pid:
        continue
    try:
        argv = shlex.split(parts[1])
    except ValueError:
        argv = parts[1].split()
    if not argv or os.path.basename(argv[0]) != "owo-mux":
        continue
    args = argv[1:]
    if any(tok in skip_subcommands for tok in args[:1]):
        continue
    if socket_filter and socket_filter not in args and f"--socket={socket_filter}" not in args:
        continue
    print(pid)
PY
}

probe_health_json() {
    local bin="$1"
    local sock_json=""
    if sock_json="$(rpc_control_sock "health" 2>/dev/null)" && [[ -n "${sock_json}" ]]; then
        printf '%s\n' "${sock_json}"
        return 0
    fi
    if [[ -f "${bin}" && -x "${bin}" ]]; then
        "${bin}" health ${socket_args[@]+"${socket_args[@]}"} 2>/dev/null || true
    fi
}

health_field() {
    local json_text="$1"
    local field="$2"
    HEALTH_JSON="${json_text}" python3 -I - "${field}" <<'PY'
import json, os, sys
raw = os.environ.get("HEALTH_JSON", "").strip()
if not raw:
    sys.exit(0)
try:
    data = json.loads(raw)
except json.JSONDecodeError:
    sys.exit(0)
if isinstance(data, dict) and data.get(sys.argv[1]) is not None:
    val = data[sys.argv[1]]
    print("true" if val is True else ("false" if val is False else val))
PY
}

is_app_running() {
    local bin="$1"
    local sock_json=""
    if sock_json="$(rpc_control_sock "health" 2>/dev/null)" && [[ "$(health_field "${sock_json}" status)" == "ok" ]]; then
        return 0
    fi
    if [[ -f "${bin}" && -x "${bin}" ]]; then
        if "${bin}" health ${socket_args[@]+"${socket_args[@]}"} >/dev/null 2>&1; then
            return 0
        fi
    fi
    local pids
    pids="$(running_gui_pids)"
    [[ -n "${pids}" ]]
}

pre_bin=""
if [[ -f "${DEST_DIR}/owo-mux" && -x "${DEST_DIR}/owo-mux" ]]; then
    pre_bin="${DEST_DIR}/owo-mux"
elif [[ -n "${OWO_MUX_BIN:-}" && -f "${OWO_MUX_BIN}" && -x "${OWO_MUX_BIN}" ]]; then
    pre_bin="${OWO_MUX_BIN}"
fi

# Preserve --allow-orchestrate if the currently running GUI instance had it enabled.
pre_health_pid=""
if [[ "${NO_RESTART}" -eq 0 && -n "${pre_bin}" ]]; then
    pre_health_json="$(probe_health_json "${pre_bin}")"
    if [[ "$(health_field "${pre_health_json}" status)" == "ok" ]]; then
        pre_health_pid="$(health_field "${pre_health_json}" pid)"
        if [[ "${ALLOW_ORCHESTRATE}" -eq 0 && "$(health_field "${pre_health_json}" allow_orchestrate)" == "true" ]]; then
            ALLOW_ORCHESTRATE=1
        fi
    fi
fi

# Wait up to TMUX_SYNC_TIMEOUT_SECS for persistent local/remote tmux hosts to finish initial pane adoption.
wait_for_tmux_hosts_synced() {
    local bin="$1"
    local sync_deadline=$((SECONDS + 10#${TMUX_SYNC_TIMEOUT_SECS}))
    while true; do
        local sync_probe
        sync_probe="$(
            python3 -I - "${bin}" ${socket_args[@]+"${socket_args[@]}"} <<'PY'
import json, subprocess, sys

cmd = [sys.argv[1], "ctl", "state", *sys.argv[2:]]
try:
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=5, check=False)
except (OSError, subprocess.SubprocessError):
    print("retry")
    raise SystemExit(0)

if proc.returncode == 0:
    try:
        data = json.loads(proc.stdout.strip())
    except json.JSONDecodeError:
        print("retry")
        raise SystemExit(0)
    if not isinstance(data, dict) or "tmux_hosts_synced" not in data:
        print("unsupported")
    elif data["tmux_hosts_synced"] is True:
        print("synced")
    else:
        print("pending")
    raise SystemExit(0)

err = (proc.stderr or proc.stdout).strip().lower()
if "ctl" in err and ("unknown argument" in err or "unknown subcommand" in err or "unrecognized" in err):
    print("unsupported")
else:
    print("retry")
PY
        )"
        if [[ "${sync_probe}" == "synced" || "${sync_probe}" == "unsupported" ]]; then
            return 0
        fi

        if (( SECONDS >= sync_deadline )); then
            echo "Note: timed out after ${TMUX_SYNC_TIMEOUT_SECS}s waiting for tmux_hosts_synced; proceeding with restore."
            return 0
        fi
        sleep 0.25
    done
}

# Capture session snapshot in memory first; write atomically to SNAPSHOT_FILE once restarting.
snapshot_count=0
snapshot_json=""
if [[ "${NO_RESTART}" -eq 0 ]]; then
    snapshot_args=(snapshot)
    if [[ -n "${pre_bin}" ]]; then
        snapshot_args+=(--owo-mux "${pre_bin}")
    fi
    if [[ -n "${SOCKET_PATH}" ]]; then
        snapshot_args+=(--socket "${SOCKET_PATH}")
    fi
    snapshot_json="$("${RESTORE_SCRIPT}" "${snapshot_args[@]}")"
    snapshot_count="$(
        python3 -I -c 'import json, sys; print(len(json.load(sys.stdin).get("sessions", [])))' <<<"${snapshot_json}"
    )"
fi

mkdir -p "${DEST_DIR}"
ABS_DEST_DIR="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${DEST_DIR}")"
rsync -a --ignore-times -- "${PULL_SOURCE%/}/" "${ABS_DEST_DIR}/"

NEW_BIN="${ABS_DEST_DIR}/owo-mux"
if [[ ! -f "${NEW_BIN}" || ! -x "${NEW_BIN}" ]]; then
    echo "error: pulled binary not found or not executable: ${NEW_BIN}" >&2
    exit 1
fi

version_note="unknown"
if [[ -f "${ABS_DEST_DIR}/VERSION" ]]; then
    version_note="$(tr '\n' ' ' < "${ABS_DEST_DIR}/VERSION" | sed 's/[[:space:]]*$//')"
fi
echo "Updated ${NEW_BIN} (${version_note})"

if [[ "${NO_RESTART}" -eq 1 ]]; then
    echo "Skipping restart (--no-restart)."
    exit 0
fi

# Persist the freshly captured snapshot atomically (including 0-session empty snapshots so old sessions never resurrect).
SNAPSHOT_JSON="${snapshot_json}" python3 -I - "${SNAPSHOT_FILE}" <<'PY'
import os, pathlib, sys, tempfile
target = pathlib.Path(sys.argv[1])
target.parent.mkdir(parents=True, exist_ok=True)
data = os.environ.get("SNAPSHOT_JSON", "")
fd, tmp = tempfile.mkstemp(prefix=".snapshot-", suffix=".tmp", dir=str(target.parent))
try:
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        os.chmod(tmp, 0o600)
        fh.write(data)
        if not data.endswith("\n"):
            fh.write("\n")
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, target)
except Exception:
    try:
        os.unlink(tmp)
    except OSError:
        pass
    raise
PY
echo "Snapshotted ${snapshot_count} session(s) to ${SNAPSHOT_FILE}"

if is_app_running "${NEW_BIN}"; then
    echo "Stopping running OwO Mux cleanly..."
    if ! rpc_control_sock "ctl/call" '{"name":"quit","arguments":{}}' >/dev/null 2>&1 \
        && ! "${NEW_BIN}" ctl quit ${socket_args[@]+"${socket_args[@]}"} >/dev/null 2>&1; then
        target_pids="${pre_health_pid}"
        if [[ -z "${target_pids}" ]]; then
            target_pids="$(running_gui_pids)"
        fi
        if [[ -n "${target_pids}" ]]; then
            # Fallback SIGTERM targets only desktop GUI PIDs (never `owo-mux mcp` bridges).
            # shellcheck disable=SC2086
            kill -TERM ${target_pids} 2>/dev/null || true
        fi
    fi

    deadline=$((SECONDS + 10#${QUIT_TIMEOUT_SECS}))
    while is_app_running "${NEW_BIN}"; do
        if (( SECONDS >= deadline )); then
            echo "error: OwO Mux did not exit within ${QUIT_TIMEOUT_SECS}s; aborting relaunch" >&2
            exit 1
        fi
        sleep 0.25
    done
fi

launch_args=()
if [[ "${ALLOW_ORCHESTRATE}" -eq 1 ]]; then
    launch_args+=(--allow-orchestrate)
fi
if [[ -n "${SOCKET_PATH}" ]]; then
    launch_args+=(--socket "${SOCKET_PATH}")
fi

mkdir -p "$(dirname "${LAUNCH_LOG}")"
echo "Launching ${NEW_BIN}..."
nohup "${NEW_BIN}" ${launch_args[@]+"${launch_args[@]}"} >> "${LAUNCH_LOG}" 2>&1 </dev/null &

health_deadline=$((SECONDS + 10#${HEALTH_TIMEOUT_SECS}))
healthy=0
while (( SECONDS <= health_deadline )); do
    health_json="$(probe_health_json "${NEW_BIN}")"
    if [[ "$(health_field "${health_json}" status)" == "ok" ]]; then
        healthy=1
        break
    fi
    sleep 0.25
done

if [[ "${healthy}" -ne 1 ]]; then
    echo "error: OwO Mux failed health check within ${HEALTH_TIMEOUT_SECS}s (see ${LAUNCH_LOG})" >&2
    exit 1
fi
echo "OwO Mux is healthy."

if (( snapshot_count > 0 )) || [[ "${FORCE_RESTORE}" -eq 1 ]]; then
    wait_for_tmux_hosts_synced "${NEW_BIN}"
    restore_args=(restore --from "${SNAPSHOT_FILE}" --owo-mux "${NEW_BIN}")
    if [[ -n "${SOCKET_PATH}" ]]; then
        restore_args+=(--socket "${SOCKET_PATH}")
    fi
    restore_status=0
    restore_out="$("${RESTORE_SCRIPT}" "${restore_args[@]}" 2>&1)" || restore_status=$?
    if [[ "${restore_status}" -eq 0 ]]; then
        printf '%s\n' "${restore_out}"
    elif [[ "${restore_status}" -eq 3 && "${FORCE_RESTORE}" -eq 0 ]]; then
        echo "Note: owo-mux ctl unavailable for automatic restore; snapshot preserved at ${SNAPSHOT_FILE}"
    else
        [[ -n "${restore_out}" ]] && printf '%s\n' "${restore_out}" >&2
        exit "${restore_status}"
    fi
fi
