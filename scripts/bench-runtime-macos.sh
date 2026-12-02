#!/usr/bin/env bash
# bench-runtime-macos.sh: capture live macOS release idle wakeups/sec (visible & occluded),
# startup-to-first-frame readiness ms, and 10-session flood CPU/energy telemetry for Code Buddy.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 startup [--bin <path>] [--timeout-secs <n>]
  $0 idle --pid <pid> [--label visible|occluded] [--samples <n>]
  $0 flood --pid <pid> [--samples <n>]
  $0 guide [--bin <path>]

Subcommands:
  startup   Launch release binary on an isolated Tabletop socket, measure ms until \`code-buddy health\` reports ok, then quit cleanly
  idle      Sample CPU%, idle wakeups/sec (idlew), power score, and RSS for a live Code Buddy PID via \`top -l\`
  flood     Sample CPU%, idle wakeups/sec, and power score during a 10-session flood workload
  guide     Print repeatable commands for visible/occluded idle wakeups, startup latency, and 10-session flood energy capture
USAGE
}

if [[ $# -eq 0 ]]; then
    usage
    exit 2
fi

SUBCOMMAND="$1"
shift

case "${SUBCOMMAND}" in
    -h|--help)
        usage
        exit 0
        ;;
    startup|idle|flood|guide)
        ;;
    *)
        echo "error: unknown subcommand: ${SUBCOMMAND}" >&2
        usage
        exit 2
        ;;
esac

if ! command -v python3 >/dev/null 2>&1; then
    echo "error: python3 is required" >&2
    exit 1
fi

SCRIPT_PATH="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${BASH_SOURCE[0]}")"
REPO_ROOT="${CODE_BUDDY_REPO_ROOT:-$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)}"

if [[ -n "${CODE_BUDDY_TMPDIR:-}" ]]; then
    TMP_BASE="${CODE_BUDDY_TMPDIR}"
elif [[ -d "/Volumes/Tabletop" ]]; then
    TMP_BASE="/Volumes/Tabletop/.tmp"
else
    echo "error: /Volumes/Tabletop is not mounted and CODE_BUDDY_TMPDIR is unset; refusing to write temp files to internal disk" >&2
    exit 1
fi

resolve_default_bin() {
    if [[ -n "${CODE_BUDDY_BIN:-}" ]]; then
        printf '%s' "${CODE_BUDDY_BIN}"
    elif [[ -x "${REPO_ROOT}/play-kit/code-buddy" ]]; then
        printf '%s' "${REPO_ROOT}/play-kit/code-buddy"
    elif [[ -x "${HOME}/.cargo/bin/code-buddy" ]]; then
        printf '%s' "${HOME}/.cargo/bin/code-buddy"
    else
        printf '%s' "${REPO_ROOT}/target/release/code-buddy"
    fi
}

sample_top_metrics() {
    local pid="$1"
    local samples="$2"
    local label="$3"

    if ! [[ "${pid}" =~ ^[0-9]+$ ]] || [[ "${pid}" -le 0 ]]; then
        echo "error: --pid must be a positive integer, got: ${pid}" >&2
        exit 2
    fi
    if ! [[ "${samples}" =~ ^[0-9]+$ ]] || [[ "${samples}" -lt 2 ]]; then
        echo "error: --samples must be an integer >= 2, got: ${samples}" >&2
        exit 2
    fi
    if ! kill -0 "${pid}" 2>/dev/null; then
        echo "error: process ${pid} is not running" >&2
        exit 1
    fi
    if ! command -v top >/dev/null 2>&1; then
        echo "error: macOS top binary not found" >&2
        exit 1
    fi

    # top -l N emits an initial cumulative sample (index 0) followed by N-1 1-second delta samples.
    local total_loops=$((samples + 1))
    local raw_output
    raw_output="$(top -l "${total_loops}" -s 1 -pid "${pid}" -stats pid,cpu,idlew,power,mem)"

    python3 -I - "${pid}" "${label}" "${raw_output}" <<'PY'
import json
import re
import statistics
import sys

pid = sys.argv[1]
label = sys.argv[2]
raw = sys.argv[3]

row_re = re.compile(rf"^\s*{re.escape(pid)}\s+([0-9.]+)\s+([0-9]+)\+?\s+([0-9.]+)\s+(\S+)")
parsed = []
for line in raw.splitlines():
    match = row_re.match(line)
    if match:
        parsed.append({
            "cpu_pct": float(match.group(1)),
            "idle_wakeups_per_sec": int(match.group(2)),
            "power_score": float(match.group(3)),
            "mem": match.group(4),
        })

# Drop the initial cumulative top sample so all stats reflect 1-second deltas.
deltas = parsed[1:] if len(parsed) > 1 else parsed
if not deltas:
    print(json.dumps({"error": "no_samples_captured", "pid": int(pid)}), file=sys.stderr)
    sys.exit(1)

cpus = [d["cpu_pct"] for d in deltas]
wakeups = [d["idle_wakeups_per_sec"] for d in deltas]
powers = [d["power_score"] for d in deltas]

summary = {
    "mode": label,
    "pid": int(pid),
    "samples": len(deltas),
    "cpu_pct": {
        "median": round(statistics.median(cpus), 2),
        "max": round(max(cpus), 2),
    },
    "idle_wakeups_per_sec": {
        "median": round(statistics.median(wakeups), 1),
        "max": max(wakeups),
    },
    "power_score": {
        "median": round(statistics.median(powers), 2),
        "max": round(max(powers), 2),
    },
    "mem_last": deltas[-1]["mem"],
}
print(json.dumps(summary, indent=2))
PY
}

run_startup() {
    local bin_path
    bin_path="$(resolve_default_bin)"
    local timeout_secs=15

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bin)
                bin_path="${2:-}"
                shift 2
                ;;
            --timeout-secs)
                timeout_secs="${2:-}"
                shift 2
                ;;
            *)
                echo "error: unknown startup option: $1" >&2
                exit 2
                ;;
        esac
    done

    if [[ ! -x "${bin_path}" ]]; then
        echo "error: executable code-buddy binary not found: ${bin_path}" >&2
        exit 1
    fi
    if ! [[ "${timeout_secs}" =~ ^[0-9]+$ ]] || [[ "${timeout_secs}" -le 0 ]]; then
        echo "error: --timeout-secs must be a positive integer, got: ${timeout_secs}" >&2
        exit 2
    fi

    mkdir -p "${TMP_BASE}"
    local run_dir
    run_dir="$(mktemp -d "${TMP_BASE}/cb-startup.XXXXXX")"
    local sock_path="${run_dir}/control.sock"
    local log_path="${run_dir}/app.log"
    local app_pid=""

    cleanup_startup() {
        if [[ -n "${app_pid}" ]] && kill -0 "${app_pid}" 2>/dev/null; then
            "${bin_path}" ctl --socket "${sock_path}" quit >/dev/null 2>&1 || true
            sleep 0.2
            if kill -0 "${app_pid}" 2>/dev/null; then
                kill "${app_pid}" 2>/dev/null || true
            fi
            wait "${app_pid}" 2>/dev/null || true
        fi
        rm -rf "${run_dir}"
    }
    trap cleanup_startup EXIT INT TERM

    local start_ns
    start_ns="$(python3 -I -c 'import time; print(time.monotonic_ns())')"
    "${bin_path}" --socket "${sock_path}" >"${log_path}" 2>&1 &
    app_pid=$!

    local ready_ns=""
    local deadline_ns=$((start_ns + timeout_secs * 1000000000))
    while true; do
        if "${bin_path}" health --socket "${sock_path}" >/dev/null 2>&1; then
            ready_ns="$(python3 -I -c 'import time; print(time.monotonic_ns())')"
            break
        fi
        if ! kill -0 "${app_pid}" 2>/dev/null; then
            echo "error: code-buddy exited before health became ready (log: ${log_path})" >&2
            cat "${log_path}" >&2 || true
            exit 1
        fi
        local now_ns
        now_ns="$(python3 -I -c 'import time; print(time.monotonic_ns())')"
        if [[ "${now_ns}" -ge "${deadline_ns}" ]]; then
            echo "error: timed out after ${timeout_secs}s waiting for code-buddy health on ${sock_path}" >&2
            exit 1
        fi
        sleep 0.01
    done

    local elapsed_ms
    elapsed_ms="$(python3 -I -c 'import sys; print(round((int(sys.argv[2]) - int(sys.argv[1])) / 1_000_000, 2))' "${start_ns}" "${ready_ns}")"
    printf '{"mode":"startup","binary":"%s","startup_to_health_ok_ms":%s}\n' "${bin_path}" "${elapsed_ms}"
}

run_guide() {
    local bin_path
    bin_path="$(resolve_default_bin)"
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bin)
                bin_path="${2:-}"
                shift 2
                ;;
            *)
                echo "error: unknown guide option: $1" >&2
                exit 2
                ;;
        esac
    done

    cat <<GUIDE
Code Buddy — macOS Live Runtime Telemetry Capture Guide
=======================================================

1. Startup-to-first-frame / UI-heartbeat readiness (requires desktop GUI session):
   ./scripts/bench-runtime-macos.sh startup --bin "${bin_path}"

2. Idle wakeups/sec — Visible window (10s unprivileged top delta sample):
   PID=\$(pgrep -nf 'code-buddy$')
   ./scripts/bench-runtime-macos.sh idle --pid "\$PID" --label visible --samples 10

3. Idle wakeups/sec — Occluded / Hidden window (press Cmd+H or switch Spaces, wait 2s, then run):
   ./scripts/bench-runtime-macos.sh idle --pid "\$PID" --label occluded --samples 10

4. 10-session flood CPU & Energy baseline:
   a) Open 10 sessions in Code Buddy (or via \`code-buddy ctl sessions create\`) and run a burst generator in each:
      python3 -c 'import sys,time; line="\\x1b[38;2;120;200;255m[build] compiling crate target/release\\x1b[0m\\n"*64; t=time.monotonic()+15; [sys.stdout.write(line) for _ in iter(lambda: time.monotonic()<t, False)]'
   b) Capture unprivileged CPU/wakeups/power score:
      ./scripts/bench-runtime-macos.sh flood --pid "\$PID" --samples 10
   c) Optional privileged Apple Silicon Energy Impact (requires sudo):
      sudo powermetrics --samplers tasks --show-process-energy -i 1000 -n 10 | grep -E 'Name|code-buddy'
GUIDE
}

case "${SUBCOMMAND}" in
    startup)
        run_startup "$@"
        ;;
    idle)
        PID=""
        LABEL="visible"
        SAMPLES=10
        while [[ $# -gt 0 ]]; do
            case "$1" in
                --pid)
                    PID="${2:-}"
                    shift 2
                    ;;
                --label)
                    LABEL="${2:-}"
                    shift 2
                    ;;
                --samples)
                    SAMPLES="${2:-}"
                    shift 2
                    ;;
                *)
                    echo "error: unknown idle option: $1" >&2
                    exit 2
                    ;;
            esac
        done
        if [[ -z "${PID}" ]]; then
            echo "error: idle requires --pid <pid>" >&2
            exit 2
        fi
        sample_top_metrics "${PID}" "${SAMPLES}" "idle-${LABEL}"
        ;;
    flood)
        PID=""
        SAMPLES=10
        while [[ $# -gt 0 ]]; do
            case "$1" in
                --pid)
                    PID="${2:-}"
                    shift 2
                    ;;
                --samples)
                    SAMPLES="${2:-}"
                    shift 2
                    ;;
                *)
                    echo "error: unknown flood option: $1" >&2
                    exit 2
                    ;;
            esac
        done
        if [[ -z "${PID}" ]]; then
            echo "error: flood requires --pid <pid>" >&2
            exit 2
        fi
        sample_top_metrics "${PID}" "${SAMPLES}" "flood-10-sessions"
        ;;
    guide)
        run_guide "$@"
        ;;
esac
