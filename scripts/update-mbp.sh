#!/usr/bin/env bash
# update-mbp.sh: pull-only updater for MacBook Pro (Countertop).
# Snapshots live sessions, pulls play-kit/ from mini via rsync, atomically updates PATH links,
# cleanly restarts Code Buddy, waits for health, and restores any un-reattached sessions.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--restore] [--no-restart] [--source <rsync-src>] [--dest <dir>] [--socket <path>]

Options:
  --restore          Explicitly run restore-sessions.sh restore after relaunch
  --no-restart       Pull and update binary links without quitting or relaunching Code Buddy
  --source <src>     Override rsync source (default: mini:/Volumes/Tabletop/Office/code-buddy/play-kit/)
  --dest <dir>       Override Countertop destination (default: ~/Documents/Countertop/code-buddy)
  --socket <path>    Override Code Buddy Unix control socket path
  -h, --help         Print this help message
USAGE
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RESTORE_SCRIPT="${SCRIPT_DIR}/restore-sessions.sh"
PULL_SOURCE="${CODE_BUDDY_PULL_SOURCE:-mini:/Volumes/Tabletop/Office/code-buddy/play-kit/}"
DEST_DIR="${CODE_BUDDY_DEST_DIR:-${HOME}/Documents/Countertop/code-buddy}"
LOCAL_BIN="${CODE_BUDDY_LOCAL_BIN:-${HOME}/.local/bin/code-buddy}"
CARGO_BIN_LINK="${CODE_BUDDY_CARGO_BIN_LINK:-${HOME}/.cargo/bin/code-buddy}"
APP_SUPPORT_DIR="${HOME}/Library/Application Support/code-buddy"
SNAPSHOT_FILE="${CODE_BUDDY_SNAPSHOT_FILE:-${APP_SUPPORT_DIR}/last-update-sessions.json}"
LAUNCH_LOG="${CODE_BUDDY_LAUNCH_LOG:-${HOME}/Library/Logs/code-buddy-update.log}"
SOCKET_PATH="${CODE_BUDDY_SOCKET:-}"
RSYNC_BIN="${CODE_BUDDY_RSYNC_BIN:-rsync}"
PGREP_BIN="${CODE_BUDDY_PGREP_BIN:-pgrep}"
OSASCRIPT_BIN="${CODE_BUDDY_OSASCRIPT_BIN:-osascript}"
QUIT_TIMEOUT_SECS="${CODE_BUDDY_QUIT_TIMEOUT_SECS:-10}"
HEALTH_TIMEOUT_SECS="${CODE_BUDDY_HEALTH_TIMEOUT_SECS:-15}"
FORCE_RESTORE=0
NO_RESTART=0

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

if [[ ! -x "${RESTORE_SCRIPT}" ]]; then
    echo "error: restore script not found or not executable: ${RESTORE_SCRIPT}" >&2
    exit 1
fi
if ! command -v "${RSYNC_BIN}" >/dev/null 2>&1; then
    echo "error: rsync not found: ${RSYNC_BIN}" >&2
    exit 1
fi
if [[ -z "${PULL_SOURCE}" || -z "${DEST_DIR}" ]]; then
    echo "error: pull source and destination must be non-empty" >&2
    exit 1
fi

socket_args=()
if [[ -n "${SOCKET_PATH}" ]]; then
    socket_args=(--socket "${SOCKET_PATH}")
fi

atomic_symlink() {
    local target="$1"
    local link_path="$2"
    if [[ -d "${link_path}" && ! -L "${link_path}" ]]; then
        echo "error: refusing to overwrite directory with symlink: ${link_path}" >&2
        return 1
    fi
    local parent
    parent="$(dirname "${link_path}")"
    mkdir -p "${parent}"
    local tmp_link="${parent}/.code-buddy-link.$$.$RANDOM"
    ln -s "${target}" "${tmp_link}"
    mv -f "${tmp_link}" "${link_path}"
}

running_pids() {
    "${PGREP_BIN}" -x code-buddy 2>/dev/null || true
}

is_app_running() {
    local bin="$1"
    if [[ -x "${bin}" ]]; then
        if "${bin}" health ${socket_args[@]+"${socket_args[@]}"} >/dev/null 2>&1; then
            return 0
        fi
    fi
    [[ -n "$(running_pids)" ]]
}

pre_bin=""
if [[ -x "${DEST_DIR}/code-buddy" ]]; then
    pre_bin="${DEST_DIR}/code-buddy"
elif [[ -x "${LOCAL_BIN}" ]]; then
    pre_bin="${LOCAL_BIN}"
elif command -v code-buddy >/dev/null 2>&1; then
    pre_bin="$(command -v code-buddy)"
fi

snapshot_args=(snapshot --out "${SNAPSHOT_FILE}")
if [[ -n "${pre_bin}" ]]; then
    snapshot_args+=(--code-buddy "${pre_bin}")
fi
if [[ -n "${SOCKET_PATH}" ]]; then
    snapshot_args+=(--socket "${SOCKET_PATH}")
fi

snapshot_json="$("${RESTORE_SCRIPT}" "${snapshot_args[@]}")"
snapshot_count="$(
    python3 -I -c 'import json, sys; print(len(json.load(sys.stdin).get("sessions", [])))' <<<"${snapshot_json}"
)"
echo "Snapshotted ${snapshot_count} session(s) to ${SNAPSHOT_FILE}"

mkdir -p "${DEST_DIR}"
"${RSYNC_BIN}" -a --ignore-times "${PULL_SOURCE%/}/" "${DEST_DIR}/"

NEW_BIN="${DEST_DIR}/code-buddy"
if [[ ! -f "${NEW_BIN}" || ! -x "${NEW_BIN}" ]]; then
    echo "error: pulled binary not found or not executable: ${NEW_BIN}" >&2
    exit 1
fi

atomic_symlink "${NEW_BIN}" "${LOCAL_BIN}"
if [[ -e "${CARGO_BIN_LINK}" || -L "${CARGO_BIN_LINK}" ]]; then
    atomic_symlink "${NEW_BIN}" "${CARGO_BIN_LINK}"
fi

version_note="unknown"
if [[ -f "${DEST_DIR}/VERSION" ]]; then
    version_note="$(tr '\n' ' ' < "${DEST_DIR}/VERSION" | sed 's/[[:space:]]*$//')"
fi
echo "Updated ${NEW_BIN} (${version_note})"

if [[ "${NO_RESTART}" -eq 1 ]]; then
    echo "Skipping restart (--no-restart)."
    exit 0
fi

if is_app_running "${NEW_BIN}"; then
    echo "Stopping running Code Buddy cleanly..."
    if ! "${NEW_BIN}" ctl quit ${socket_args[@]+"${socket_args[@]}"} >/dev/null 2>&1; then
        if command -v "${OSASCRIPT_BIN}" >/dev/null 2>&1; then
            "${OSASCRIPT_BIN}" -e 'tell application "code-buddy" to quit' >/dev/null 2>&1 || true
        fi
        pids="$(running_pids)"
        if [[ -n "${pids}" ]]; then
            # Graceful SIGTERM lets on_app_quit flush sessions.json and detach tmux clients.
            # shellcheck disable=SC2086
            kill -TERM ${pids} 2>/dev/null || true
        fi
    fi

    deadline=$((SECONDS + QUIT_TIMEOUT_SECS))
    while is_app_running "${NEW_BIN}"; do
        if (( SECONDS >= deadline )); then
            echo "error: Code Buddy did not exit within ${QUIT_TIMEOUT_SECS}s; aborting relaunch" >&2
            exit 1
        fi
        sleep 0.25
    done
fi

mkdir -p "$(dirname "${LAUNCH_LOG}")"
echo "Launching ${NEW_BIN}..."
nohup "${NEW_BIN}" ${socket_args[@]+"${socket_args[@]}"} >> "${LAUNCH_LOG}" 2>&1 </dev/null &

health_deadline=$((SECONDS + HEALTH_TIMEOUT_SECS))
healthy=0
while (( SECONDS <= health_deadline )); do
    if "${NEW_BIN}" health ${socket_args[@]+"${socket_args[@]}"} >/dev/null 2>&1; then
        healthy=1
        break
    fi
    sleep 0.25
done

if [[ "${healthy}" -ne 1 ]]; then
    echo "error: Code Buddy failed health check within ${HEALTH_TIMEOUT_SECS}s (see ${LAUNCH_LOG})" >&2
    exit 1
fi
echo "Code Buddy is healthy."

if (( snapshot_count > 0 )); then
    should_restore="${FORCE_RESTORE}"
    if [[ "${should_restore}" -eq 0 ]]; then
        live_json=""
        if live_json="$("${NEW_BIN}" ctl sessions list ${socket_args[@]+"${socket_args[@]}"} 2>/dev/null)"; then
            live_count="$(
                python3 -I -c 'import json, sys; print(len(json.load(sys.stdin).get("sessions", [])))' <<<"${live_json}" 2>/dev/null || echo 0
            )"
            if (( live_count < snapshot_count )); then
                should_restore=1
            else
                echo "Auto-reattached ${live_count}/${snapshot_count} session(s)."
            fi
        else
            echo "Note: code-buddy ctl sessions list unavailable; saved pre-update snapshot at ${SNAPSHOT_FILE}"
        fi
    fi

    if [[ "${should_restore}" -eq 1 ]]; then
        restore_args=(restore --from "${SNAPSHOT_FILE}" --code-buddy "${NEW_BIN}")
        if [[ -n "${SOCKET_PATH}" ]]; then
            restore_args+=(--socket "${SOCKET_PATH}")
        fi
        restore_status=0
        restore_out="$("${RESTORE_SCRIPT}" "${restore_args[@]}")" || restore_status=$?
        if [[ "${restore_status}" -eq 0 ]]; then
            printf '%s\n' "${restore_out}"
        elif [[ "${restore_status}" -eq 3 && "${FORCE_RESTORE}" -eq 0 ]]; then
            echo "Note: code-buddy ctl unavailable for automatic restore; snapshot preserved at ${SNAPSHOT_FILE}"
        else
            printf '%s\n' "${restore_out}" >&2
            exit "${restore_status}"
        fi
    fi
fi
