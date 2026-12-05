#!/usr/bin/env bash
# bench.sh: run the Cargo bench suite and record a per-commit baseline under bench/baselines/<machine-class>/,
# or (--gate) run a quick subset and compare it against the newest baseline for this machine class.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0                    Run every bench and save bench/baselines/<machine-class>/<short-sha>.json
  $0 --gate [--strict]  Run the quick subset; warn when a metric's p50 is >10% worse than the newest baseline

Options:
  --gate       Quick regression check; saves nothing
  --strict     With --gate, exit 1 on a regression or a missing baseline instead of warning
  -h, --help   Print this help message

Refuses to save a baseline from a dirty tree, or when pmset -g therm or ProcessInfo.thermalState
report throttling. A throttled gate run only warns, even with --strict.
OWO_BENCH_CARGO_ARGS adds cargo flags (ship.sh passes its feature flags so the gate reuses its build).
USAGE
}

GATE=0
STRICT=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --gate) GATE=1; shift ;;
        --strict) STRICT=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done
if [[ "${STRICT}" -eq 1 && "${GATE}" -eq 0 ]]; then
    echo "error: --strict only applies with --gate" >&2
    exit 2
fi

# Quick gate subset: deterministic, low-noise cells that finish well under a minute together.
GATE_BENCHES=(vt_pipeline snapshot_bench terminal_canvas_bench palette_bench)
GATE_FILTER="vt_pipeline/ghostty_feed/dense_sgr/64KiB,vt_pipeline/osc_scanner/dense_sgr/64KiB,vt_pipeline/tmux_ingest/tmux_mixed/64KiB,snapshot_bench/120x40/dirty5/,terminal_canvas_bench/dense_ascii_220x65/dirty100,palette_bench/pal"

REPO_ROOT="${OWO_MUX_REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
HELPER="${REPO_ROOT}/scripts/bench_baseline.py"
CARGO_BIN="${OWO_MUX_CARGO_BIN:-cargo}"
PMSET_BIN="${OWO_BENCH_PMSET_BIN:-pmset}"
# Same codegen as ship.sh so baselines and ship-time gate runs compare like for like.
export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}"

if [[ -n "${OWO_BENCH_MACHINE_CLASS:-}" ]]; then
    machine_class="${OWO_BENCH_MACHINE_CLASS}"
else
    machine_class="$(python3 -I "${HELPER}" machine-class "$(sysctl -n machdep.cpu.brand_string)")"
fi
baseline_dir="${OWO_BENCH_BASELINE_ROOT:-${REPO_ROOT}/bench/baselines}/${machine_class}"

thermal() {
    "${PMSET_BIN}" -g therm | python3 -I "${HELPER}" thermal
}

if [[ "${GATE}" -eq 0 ]] && [[ -n "$(git -C "${REPO_ROOT}" status --porcelain --untracked-files=no)" ]]; then
    echo "error: working tree has uncommitted changes; commit first so the baseline matches its commit" >&2
    exit 1
fi

work_dir="$(mktemp -d "${TMPDIR:-/tmp}/owo-bench.XXXXXX")"
trap 'rm -rf "${work_dir}"' EXIT
jsonl="${work_dir}/metrics.jsonl"
result="${work_dir}/result.json"

thermal_before="$(thermal)"
if [[ "${GATE}" -eq 0 && "${thermal_before}" != "nominal" ]]; then
    echo "error: Mac is thermally throttled (pmset -g therm); let it cool before recording a baseline" >&2
    exit 1
fi

bench_args=(bench -p owo-mux-app)
if [[ -n "${OWO_BENCH_CARGO_ARGS:-}" ]]; then
    read -r -a extra_cargo_args <<<"${OWO_BENCH_CARGO_ARGS}"
    bench_args+=("${extra_cargo_args[@]}")
fi
if [[ "${GATE}" -eq 1 ]]; then
    for bench in "${GATE_BENCHES[@]}"; do
        bench_args+=(--bench "${bench}")
    done
    export OWO_BENCH_FILTER="${GATE_FILTER}"
else
    bench_args+=(--benches)
    unset OWO_BENCH_FILTER
fi
(cd "${REPO_ROOT}" && OWO_BENCH_JSON="${jsonl}" "${CARGO_BIN}" "${bench_args[@]}")

thermal_after="$(thermal)"
merge_args=(
    merge --jsonl "${jsonl}" --out "${result}"
    --commit "$(git -C "${REPO_ROOT}" rev-parse HEAD)"
    --recorded-at "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    --machine-class "${machine_class}"
    --thermal-before "${thermal_before}" --thermal-after "${thermal_after}"
)
thermal_overall="$(python3 -I "${HELPER}" "${merge_args[@]}")"

if [[ "${GATE}" -eq 0 ]]; then
    if [[ "${thermal_overall}" != "nominal" ]]; then
        echo "error: Mac throttled during the run (pmset -g therm / ProcessInfo.thermalState); baseline not saved" >&2
        exit 1
    fi
    mkdir -p "${baseline_dir}"
    out="${baseline_dir}/$(git -C "${REPO_ROOT}" rev-parse --short HEAD).json"
    cp "${result}" "${out}"
    echo "saved ${out}"
    exit 0
fi

status=0
python3 -I "${HELPER}" compare --baseline-dir "${baseline_dir}" --current "${result}" || status=$?
case "${status}" in
    0) exit 0 ;;
    1) problem="found regressions" ;;
    3) problem="has no baseline for ${machine_class}" ;;
    *) problem="could not compare (see error above)" ;;
esac
if [[ "${thermal_overall}" != "nominal" ]]; then
    echo "warning: bench gate ${problem}, but the Mac was throttled, so not failing" >&2
    exit 0
fi
if [[ "${STRICT}" -eq 1 ]]; then
    echo "error: bench gate ${problem} (--strict)" >&2
    exit 1
fi
echo "warning: bench gate ${problem} (pass --strict to fail)" >&2
exit 0
