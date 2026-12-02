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
  startup   Launch release binary with isolated HOME & socket on Tabletop, measure ms until \`code-buddy health\` reports ok, then quit cleanly
  idle      Sample CPU%, per-second idle wakeups/sec (delta IDLEW), power score, and RSS for a live Code Buddy PID via \`top -l\`
  flood     Sample CPU%, per-second idle wakeups/sec, and power score during a 10-session flood workload
  guide     Print repeatable commands for visible/occluded idle wakeups, startup latency, and 10-session flood energy capture
USAGE
}

require_value() {
    local flag="$1"
    local remaining="$2"
    if [[ "${remaining}" -lt 2 ]]; then
        echo "error: ${flag} requires a value" >&2
        exit 2
    fi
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

resolve_tmp_base() {
    if [[ -n "${CODE_BUDDY_TMPDIR:-}" ]]; then
        printf '%s' "${CODE_BUDDY_TMPDIR}"
    elif [[ -d "/Volumes/Tabletop" ]]; then
        printf '%s' "/Volumes/Tabletop/.tmp"
    else
        echo "error: /Volumes/Tabletop is not mounted and CODE_BUDDY_TMPDIR is unset; refusing to write temp files to internal disk" >&2
        exit 1
    fi
}

sample_top_metrics() {
    local pid="$1"
    local samples="$2"
    local label="$3"
    local top_bin="${CODE_BUDDY_TOP_BIN:-top}"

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
    if ! command -v "${top_bin}" >/dev/null 2>&1; then
        echo "error: macOS top binary not found: ${top_bin}" >&2
        exit 1
    fi

    # Capture samples+1 snapshots at 1s intervals; top -l (without -d) prints cumulative lifetime IDLEW
    # while keeping live RSS in MEM, so we compute per-second IDLEW deltas between adjacent samples.
    local total_loops=$((samples + 1))
    local parser_py
    parser_py='
import json
import re
import statistics
import sys

pid = sys.argv[1]
label = sys.argv[2]

def parse_scaled_count(token: str) -> int:
    cleaned = token.rstrip("+-")
    mult = 1
    if cleaned.endswith(("K", "k")):
        mult = 1_000
        cleaned = cleaned[:-1]
    elif cleaned.endswith(("M", "m")):
        mult = 1_000_000
        cleaned = cleaned[:-1]
    return int(round(float(cleaned) * mult))

row_re = re.compile(
    rf"^\s*{re.escape(pid)}[+*-]?\s+([0-9.]+)\s+([0-9.]+[KkMm]?[+-]?)\s+([0-9.]+)\s+(\S+)"
)
parsed = []
for line in sys.stdin:
    match = row_re.match(line)
    if match:
        parsed.append({
            "cpu_pct": float(match.group(1)),
            "idlew_cum": parse_scaled_count(match.group(2)),
            "power_score": float(match.group(3)),
            "mem": match.group(4),
        })

if len(parsed) < 2:
    print(json.dumps({"error": "insufficient_samples_captured", "pid": int(pid), "captured": len(parsed)}), file=sys.stderr)
    sys.exit(1)

deltas = []
for prev, curr in zip(parsed, parsed[1:]):
    deltas.append({
        "cpu_pct": curr["cpu_pct"],
        "idle_wakeups_per_sec": max(0, curr["idlew_cum"] - prev["idlew_cum"]),
        "power_score": curr["power_score"],
        "mem": curr["mem"],
    })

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
'
    "${top_bin}" -l "${total_loops}" -s 1 -pid "${pid}" -stats pid,cpu,idlew,power,mem \
        | python3 -I -c "${parser_py}" "${pid}" "${label}"
}

run_startup() {
    local bin_path
    bin_path="$(resolve_default_bin)"
    local timeout_secs=15

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bin)
                require_value "$1" "$#"
                bin_path="$2"
                shift 2
                ;;
            --timeout-secs)
                require_value "$1" "$#"
                timeout_secs="$2"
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

    local tmp_base
    tmp_base="$(resolve_tmp_base)"
    mkdir -p "${tmp_base}"

    python3 -I - "${bin_path}" "${timeout_secs}" "${tmp_base}" <<'PY'
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time

bin_path = sys.argv[1]
timeout_secs = int(sys.argv[2])
tmp_base = sys.argv[3]

def handle_signal(signum, _frame):
    raise SystemExit(128 + signum)

signal.signal(signal.SIGINT, handle_signal)
signal.signal(signal.SIGTERM, handle_signal)

run_dir = tempfile.mkdtemp(prefix="cb-startup.", dir=tmp_base)
isolated_home = os.path.join(run_dir, "home")
isolated_config = os.path.join(run_dir, "config")
os.makedirs(isolated_home, exist_ok=True)
os.makedirs(isolated_config, exist_ok=True)
sock_path = os.path.join(run_dir, "control.sock")
log_path = os.path.join(run_dir, "app.log")

env = os.environ.copy()
env["HOME"] = isolated_home
env["XDG_CONFIG_HOME"] = isolated_config
env["TMPDIR"] = tmp_base

proc = None
try:
    with open(log_path, "wb") as log_file:
        start_ns = time.monotonic_ns()
        proc = subprocess.Popen(
            [bin_path, "--socket", sock_path],
            stdout=log_file,
            stderr=subprocess.STDOUT,
            env=env,
        )

    deadline_ns = start_ns + timeout_secs * 1_000_000_000
    ready_ns = None
    while True:
        probe = subprocess.run(
            [bin_path, "health", "--socket", sock_path],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
            check=False,
        )
        if probe.returncode == 0:
            ready_ns = time.monotonic_ns()
            break
        if proc.poll() is not None:
            sys.stderr.write(f"error: code-buddy exited before health became ready (code={proc.returncode})\n")
            if os.path.isfile(log_path):
                with open(log_path, "r", encoding="utf-8", errors="replace") as fh:
                    sys.stderr.write(fh.read())
            raise SystemExit(1)
        if time.monotonic_ns() >= deadline_ns:
            sys.stderr.write(f"error: timed out after {timeout_secs}s waiting for code-buddy health on {sock_path}\n")
            raise SystemExit(1)
        time.sleep(0.01)

    elapsed_ms = round((ready_ns - start_ns) / 1_000_000, 2)
    print(json.dumps({
        "mode": "startup",
        "binary": bin_path,
        "startup_to_health_ok_ms": elapsed_ms,
    }))
finally:
    if proc is not None and proc.poll() is None:
        subprocess.run(
            [bin_path, "ctl", "--socket", sock_path, "quit"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
            check=False,
            timeout=5,
        )
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=2)
    shutil.rmtree(run_dir, ignore_errors=True)
PY
}

run_guide() {
    local bin_path
    bin_path="$(resolve_default_bin)"
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bin)
                require_value "$1" "$#"
                bin_path="$2"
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

1. Startup-to-first-frame / UI-heartbeat readiness (isolated HOME, requires desktop GUI session):
   ./scripts/bench-runtime-macos.sh startup --bin "${bin_path}"

2. Idle wakeups/sec — Visible window (10s unprivileged top delta sample):
   PID=\$(pgrep -nx code-buddy)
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
    idle|flood)
        PID=""
        LABEL="visible"
        SAMPLES=10
        while [[ $# -gt 0 ]]; do
            case "$1" in
                --pid)
                    require_value "$1" "$#"
                    PID="$2"
                    shift 2
                    ;;
                --label)
                    if [[ "${SUBCOMMAND}" != "idle" ]]; then
                        echo "error: --label is only valid for idle" >&2
                        exit 2
                    fi
                    require_value "$1" "$#"
                    LABEL="$2"
                    shift 2
                    ;;
                --samples)
                    require_value "$1" "$#"
                    SAMPLES="$2"
                    shift 2
                    ;;
                *)
                    echo "error: unknown ${SUBCOMMAND} option: $1" >&2
                    exit 2
                    ;;
            esac
        done
        if [[ -z "${PID}" ]]; then
            echo "error: ${SUBCOMMAND} requires --pid <pid>" >&2
            exit 2
        fi
        if [[ "${SUBCOMMAND}" == "idle" ]]; then
            case "${LABEL}" in
                visible|occluded)
                    ;;
                *)
                    echo "error: --label must be visible or occluded, got: ${LABEL}" >&2
                    exit 2
                    ;;
            esac
            sample_top_metrics "${PID}" "${SAMPLES}" "idle-${LABEL}"
        else
            sample_top_metrics "${PID}" "${SAMPLES}" "flood-10-sessions"
        fi
        ;;
    guide)
        run_guide "$@"
        ;;
esac
