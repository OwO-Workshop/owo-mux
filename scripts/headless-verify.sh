#!/usr/bin/env bash
# headless-verify.sh: launch an isolated headless owo-mux temp build, drive MCP/control.sock
# flows with in-process Metal screenshot capture, and clean up all temp state on exit.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [options] [--exec -- <cmd...>]

Options:
  --bin <path>         Use an existing owo-mux binary (skips cargo build)
  --no-build           Skip cargo build; resolve existing binary from cargo metadata
  --profile <profile>  Cargo profile to build: debug (default) or release
  --out-dir <dir>      Directory to save captured PNG screenshots and report.json
  --tmp-root <dir>     Base scratch directory (default: OWO_MUX_TMP_ROOT, TMPDIR, or /tmp)
  --timeout <secs>     Health readiness timeout in seconds (default: 30)
  --keep-tmp           Preserve the isolated scratch directory on exit
  --exec -- <cmd...>   Run a custom command against the live headless instance
  -h, --help           Print this help message
USAGE
}

BIN_OVERRIDE="${OWO_MUX_BIN:-}"
NO_BUILD=0
PROFILE="debug"
OUT_DIR=""
TMP_ROOT="${OWO_MUX_TMP_ROOT:-${TMPDIR:-/tmp}}"
HEALTH_TIMEOUT_SECS="${OWO_MUX_HEADLESS_TIMEOUT_SECS:-30}"
KEEP_TMP=0
EXEC_MODE=0
EXEC_CMD=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --bin)
            if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
                echo "error: --bin requires a path" >&2
                exit 2
            fi
            BIN_OVERRIDE="$2"
            NO_BUILD=1
            shift 2
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --profile)
            if [[ $# -lt 2 || ( "$2" != "debug" && "$2" != "release" ) ]]; then
                echo "error: --profile must be debug or release" >&2
                exit 2
            fi
            PROFILE="$2"
            shift 2
            ;;
        --out-dir)
            if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
                echo "error: --out-dir requires a directory path" >&2
                exit 2
            fi
            OUT_DIR="$2"
            shift 2
            ;;
        --tmp-root)
            if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
                echo "error: --tmp-root requires a directory path" >&2
                exit 2
            fi
            TMP_ROOT="$2"
            shift 2
            ;;
        --timeout)
            if [[ $# -lt 2 || ! "$2" =~ ^[0-9]+$ || "$2" -le 0 ]]; then
                echo "error: --timeout requires a positive integer" >&2
                exit 2
            fi
            HEALTH_TIMEOUT_SECS="$2"
            shift 2
            ;;
        --keep-tmp)
            KEEP_TMP=1
            shift
            ;;
        --exec)
            EXEC_MODE=1
            shift
            if [[ $# -gt 0 && "$1" == "--" ]]; then
                shift
            fi
            if [[ $# -eq 0 ]]; then
                echo "error: --exec requires a command" >&2
                exit 2
            fi
            EXEC_CMD=("$@")
            break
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

if ! command -v python3 >/dev/null 2>&1; then
    echo "error: python3 is required" >&2
    exit 1
fi

SCRIPT_PATH="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${BASH_SOURCE[0]}")"
REPO_ROOT="${OWO_MUX_REPO_ROOT:-$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)}"

resolve_cargo_bin() {
    if [[ -n "${OWO_MUX_CARGO_BIN:-}" ]]; then
        printf '%s' "${OWO_MUX_CARGO_BIN}"
        return 0
    fi
    if [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
        printf '%s' "${HOME}/.cargo/bin/cargo"
        return 0
    fi
    if command -v cargo >/dev/null 2>&1; then
        command -v cargo
        return 0
    fi
    echo "error: cargo binary not found in ~/.cargo/bin/cargo or PATH" >&2
    return 1
}

if [[ -n "${BIN_OVERRIDE}" ]]; then
    APP_BIN="${BIN_OVERRIDE}"
else
    CARGO_BIN="$(resolve_cargo_bin)"
    if [[ "${NO_BUILD}" -eq 0 ]]; then
        build_args=(build -p owo-mux-app --bin owo-mux)
        if [[ "${PROFILE}" == "release" ]]; then
            build_args+=(--release)
        fi
        (cd "${REPO_ROOT}" && "${CARGO_BIN}" "${build_args[@]}")
    fi
    target_dir="$(
        cd "${REPO_ROOT}" && "${CARGO_BIN}" metadata --no-deps --format-version 1 \
            | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
    )"
    if [[ -z "${target_dir}" ]]; then
        echo "error: cargo metadata returned empty target_directory" >&2
        exit 1
    fi
    APP_BIN="${target_dir}/${PROFILE}/owo-mux"
fi

if [[ ! -f "${APP_BIN}" || ! -x "${APP_BIN}" ]]; then
    echo "error: owo-mux binary not found or not executable: ${APP_BIN}" >&2
    exit 1
fi

mkdir -p "${TMP_ROOT}"
TMP_ROOT_REAL="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${TMP_ROOT}")"
RUN_DIR="$(mktemp -d "${TMP_ROOT_REAL}/hv.XXXXXX")"
chmod 0700 "${RUN_DIR}"

SOCKET_PATH="${RUN_DIR}/c.sock"
SOCKET_BYTES="$(python3 -I -c 'import sys; print(len(sys.argv[1].encode("utf-8")))' "${SOCKET_PATH}")"
if [[ "${SOCKET_BYTES}" -gt 103 ]]; then
    rm -rf "${RUN_DIR}"
    echo "error: isolated socket path exceeds macOS 103-byte sun_path limit (${SOCKET_BYTES} bytes): ${SOCKET_PATH}; pass a shorter --tmp-root" >&2
    exit 1
fi

ISO_HOME="${RUN_DIR}/h"
ISO_CONFIG_DIR="${ISO_HOME}/.config/owo"
ISO_APP_SUPPORT="${ISO_HOME}/Library/Application Support/owo/mux"
ISO_TMUX_DIR="${RUN_DIR}/t"
APP_LOG="${RUN_DIR}/owo-mux.log"
TMUX_SOCKET="owo-hv-$$-$(date +%s)"
TMUX_SESSION="owo-hv-main"

mkdir -p "${ISO_HOME}" "${ISO_HOME}/.config" "${ISO_CONFIG_DIR}" "${ISO_HOME}/Library" \
    "${ISO_HOME}/Library/Application Support" "${ISO_HOME}/Library/Application Support/owo" \
    "${ISO_APP_SUPPORT}" "${ISO_TMUX_DIR}"
chmod 0700 "${ISO_HOME}" "${ISO_CONFIG_DIR}" "${ISO_HOME}/Library/Application Support/owo" \
    "${ISO_APP_SUPPORT}" "${ISO_TMUX_DIR}"

if [[ -n "${OUT_DIR}" ]]; then
    mkdir -p "${OUT_DIR}"
    SHOT_DIR="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${OUT_DIR}")"
else
    SHOT_DIR="${RUN_DIR}/shots"
    mkdir -p "${SHOT_DIR}"
fi

cat > "${ISO_CONFIG_DIR}/mux.toml" <<TOML
schema_version = 1

[local]
id = "local"
label = "Local"
tmux_socket = "${TMUX_SOCKET}"
tmux_session = "${TMUX_SESSION}"

[mcp]
allow_orchestrate = true
socket_path = "${SOCKET_PATH}"
TOML
chmod 0600 "${ISO_CONFIG_DIR}/mux.toml"

APP_PID=""
TMUX_BIN="${OWO_MUX_TMUX_BIN:-tmux}"

cleanup() {
    local exit_code=$?
    set +e
    if [[ -n "${APP_PID}" ]] && kill -0 "${APP_PID}" 2>/dev/null; then
        if [[ -S "${SOCKET_PATH}" ]]; then
            python3 -I - "${SOCKET_PATH}" <<'PY' >/dev/null 2>&1
import json, socket, sys
sock_path = sys.argv[1]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(2.0)
try:
    s.connect(sock_path)
    req = {"jsonrpc": "2.0", "id": 999, "method": "tools/call", "params": {"name": "quit", "arguments": {}}}
    s.sendall((json.dumps(req) + "\n").encode("utf-8"))
    s.recv(4096)
finally:
    s.close()
PY
        fi
        local waited=0
        while kill -0 "${APP_PID}" 2>/dev/null && [[ "${waited}" -lt 30 ]]; do
            sleep 0.1
            waited=$((waited + 1))
        done
        if kill -0 "${APP_PID}" 2>/dev/null; then
            kill -TERM "${APP_PID}" 2>/dev/null || true
            sleep 0.5
        fi
        if kill -0 "${APP_PID}" 2>/dev/null; then
            kill -KILL "${APP_PID}" 2>/dev/null || true
        fi
        wait "${APP_PID}" 2>/dev/null || true
    fi
    if command -v "${TMUX_BIN}" >/dev/null 2>&1; then
        TMUX_TMPDIR="${ISO_TMUX_DIR}" "${TMUX_BIN}" -L "${TMUX_SOCKET}" kill-server >/dev/null 2>&1 || true
    fi
    if [[ "${KEEP_TMP}" -eq 0 ]]; then
        rm -rf "${RUN_DIR}"
    else
        echo "headless-verify: preserved scratch dir ${RUN_DIR}" >&2
    fi
    exit "${exit_code}"
}
trap cleanup EXIT INT TERM

HOME="${ISO_HOME}" \
TMUX_TMPDIR="${ISO_TMUX_DIR}" \
OWO_MUX_DISABLE_OWOD_CLIENT=1 \
OWO_MUX_SOCKET_PATH="${SOCKET_PATH}" \
OWO_MUX_HEADLESS=1 \
    "${APP_BIN}" --headless --allow-orchestrate --socket "${SOCKET_PATH}" \
    >"${APP_LOG}" 2>&1 &
APP_PID=$!

# Wait for control.sock health to report status == "ok".
if ! python3 -I - "${SOCKET_PATH}" "${APP_PID}" "${HEALTH_TIMEOUT_SECS}" <<'PY'
import json, os, socket, sys, time

sock_path = sys.argv[1]
app_pid = int(sys.argv[2])
timeout_secs = float(sys.argv[3])
deadline = time.monotonic() + timeout_secs
last_err = "socket not created"

while time.monotonic() < deadline:
    try:
        os.kill(app_pid, 0)
    except OSError:
        print(f"error: headless owo-mux (pid {app_pid}) exited before becoming healthy", file=sys.stderr)
        sys.exit(1)
    if os.path.exists(sock_path):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(2.0)
        try:
            s.connect(sock_path)
            req = {"jsonrpc": "2.0", "id": 1, "method": "health", "params": {}}
            s.sendall((json.dumps(req) + "\n").encode("utf-8"))
            buf = b""
            while b"\n" not in buf:
                chunk = s.recv(65536)
                if not chunk:
                    break
                buf += chunk
            if buf:
                resp = json.loads(buf.decode("utf-8").splitlines()[0])
                result = resp.get("result") or {}
                if result.get("status") == "ok":
                    sys.exit(0)
                last_err = f"health status={result.get('status')!r}"
        except Exception as exc:
            last_err = str(exc)
        finally:
            s.close()
    time.sleep(0.1)

print(f"error: timed out after {timeout_secs}s waiting for headless health ({last_err})", file=sys.stderr)
sys.exit(1)
PY
then
    echo "--- headless owo-mux log ---" >&2
    cat "${APP_LOG}" >&2 || true
    exit 1
fi

if [[ "${EXEC_MODE}" -eq 1 ]]; then
    export OWO_MUX_SOCKET_PATH="${SOCKET_PATH}"
    export OWO_MUX_HEADLESS_HOME="${ISO_HOME}"
    export OWO_MUX_HEADLESS_OUT_DIR="${SHOT_DIR}"
    export OWO_MUX_HEADLESS_PID="${APP_PID}"
    export OWO_MUX_HEADLESS_LOG="${APP_LOG}"
    "${EXEC_CMD[@]}"
    exit $?
fi

# Default built-in verification: drive MCP tools/call flows and validate Metal PNG screenshots.
python3 -I - "${SOCKET_PATH}" "${SHOT_DIR}" <<'PY'
import json, os, socket, sys

sock_path = sys.argv[1]
shot_dir = sys.argv[2]
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
req_id = 10

def rpc(method, params):
    global req_id
    req_id += 1
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(20.0)
    try:
        s.connect(sock_path)
        payload = {"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}
        s.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
    finally:
        s.close()
    if not buf:
        raise RuntimeError(f"empty response for {method}")
    resp = json.loads(buf.decode("utf-8").splitlines()[0])
    if "error" in resp and resp["error"] is not None:
        raise RuntimeError(f"{method} returned error: {resp['error']}")
    return resp["result"]

def call_tool(name, arguments=None):
    res = rpc("tools/call", {"name": name, "arguments": arguments or {}})
    if isinstance(res, dict) and res.get("isError"):
        raise RuntimeError(f"tool {name} returned isError: {res}")
    if isinstance(res, dict) and "content" in res:
        for item in res["content"]:
            if isinstance(item, dict) and item.get("type") == "text":
                return json.loads(item["text"])
    return res

def capture_and_verify(filename):
    out_path = os.path.join(shot_dir, filename)
    res = call_tool("capture_screenshot", {"window": "main", "output": out_path})
    if not os.path.isfile(out_path):
        raise RuntimeError(f"screenshot file missing: {out_path}")
    with open(out_path, "rb") as fh:
        header = fh.read(8)
    if header != PNG_MAGIC:
        raise RuntimeError(f"invalid PNG magic in {out_path}: {header!r}")
    size_bytes = os.path.getsize(out_path)
    width = res.get("width", 0)
    height = res.get("height", 0)
    if size_bytes <= 8 or width <= 0 or height <= 0:
        raise RuntimeError(f"invalid screenshot metadata for {out_path}: {res}")
    return {
        "file": filename,
        "path": out_path,
        "bytes": size_bytes,
        "width": width,
        "height": height,
        "backend": res.get("backend", "unknown"),
    }

health = rpc("health", {})
state = call_tool("get_state")
shots = [capture_and_verify("01-initial.png")]

created = call_tool("create_session", {"host_id": "local", "title": "headless-verify"})
created_id = created.get("session_id")
if not isinstance(created_id, int):
    raise RuntimeError(f"create_session did not return integer session_id: {created}")
sessions_res = call_tool("list_sessions")
sessions = sessions_res.get("sessions", sessions_res) if isinstance(sessions_res, dict) else sessions_res
if not any(isinstance(s, dict) and s.get("session_id") == created_id for s in sessions):
    raise RuntimeError(f"created session {created_id} missing from list_sessions: {sessions_res}")
shots.append(capture_and_verify("02-session-created.png"))

call_tool("toggle_panel", {"slot": "artifact"})
shots.append(capture_and_verify("03-panel-toggled.png"))

call_tool("send_toast", {"title": "Headless Verify", "body": "In-process Metal capture gate", "kind": "info"})
shots.append(capture_and_verify("04-toast.png"))
call_tool("dismiss_toasts")

call_tool("close_session", {"session_id": created_id})

report = {
    "status": "ok",
    "health": health,
    "initial_session_count": len(state.get("sessions", [])) if isinstance(state, dict) else 0,
    "created_session_id": created_id,
    "screenshots": shots,
}
report_path = os.path.join(shot_dir, "report.json")
with open(report_path, "w", encoding="utf-8") as fh:
    json.dump(report, fh, indent=2)
    fh.write("\n")

print(json.dumps(report))
PY
