#!/usr/bin/env bash
# ship.sh: build owo-mux in release mode, publish play-kit/owo-mux + play-kit/VERSION,
# and atomically update ~/.cargo/bin/owo-mux. Remote machines can pull via update-from-remote.sh.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--no-build] [--strict]

Options:
  --no-build   Skip \`cargo build --release --bin owo-mux\` and the bench gate, and publish the existing binary
  --strict     Fail (publish nothing) when the bench gate finds a >10% regression instead of warning
  -h, --help   Print this help message
USAGE
}

NO_BUILD=0
STRICT=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --strict)
            STRICT=1
            shift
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

if [[ "${STRICT}" -eq 1 && "${NO_BUILD}" -eq 1 ]]; then
    echo "error: --strict applies to the bench gate, which --no-build skips" >&2
    exit 2
fi

# Preflight all required tools and config before creating directories or compiling (PROG-064, PROG-075).
if ! command -v python3 >/dev/null 2>&1; then
    echo "error: python3 is required" >&2
    exit 1
fi
if ! command -v rsync >/dev/null 2>&1; then
    echo "error: rsync is required" >&2
    exit 1
fi

SCRIPT_PATH="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${BASH_SOURCE[0]}")"
REPO_ROOT="${OWO_MUX_REPO_ROOT:-$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)}"
PLAY_KIT_DIR="${OWO_MUX_PLAY_KIT_DIR:-${REPO_ROOT}/play-kit}"
INSTALL_BIN="${OWO_MUX_INSTALL_BIN:-${HOME}/.cargo/bin/owo-mux}"

if [[ -d "${INSTALL_BIN}" ]]; then
    echo "error: install target is a directory: ${INSTALL_BIN}" >&2
    exit 1
fi

# Portable Apple Silicon baseline (M1-M4): unlocks LSE atomics, crc32, dotprod, and FP16
# without emitting M4-only ARMv9.2/SME instructions (`-C target-cpu=native` would SIGILL on older Apple Silicon Macs).
export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}"

XCRUN_BIN="${OWO_MUX_XCRUN_BIN:-xcrun}"
PRECOMPILED_SHADERS_MODE="${OWO_MUX_PRECOMPILED_SHADERS:-auto}"

has_metal_toolchain() {
    command -v "${XCRUN_BIN}" >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx metal --version >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx -f metallib >/dev/null 2>&1
}

USE_PRECOMPILED_SHADERS=0
case "${PRECOMPILED_SHADERS_MODE}" in
    auto)
        if [[ "${NO_BUILD}" -eq 0 ]]; then
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "warning: Xcode Metal Toolchain unavailable (run 'xcodebuild -downloadComponent MetalToolchain'); building with GPUI runtime-shaders fallback" >&2
            fi
        fi
        ;;
    1)
        if [[ "${NO_BUILD}" -eq 0 ]]; then
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "error: OWO_MUX_PRECOMPILED_SHADERS=1 requested, but Xcode Metal Toolchain is unavailable; run: xcodebuild -downloadComponent MetalToolchain" >&2
                exit 1
            fi
        fi
        ;;
    0)
        USE_PRECOMPILED_SHADERS=0
        ;;
    *)
        echo "error: invalid OWO_MUX_PRECOMPILED_SHADERS=${PRECOMPILED_SHADERS_MODE} (expected auto, 1, or 0)" >&2
        exit 2
        ;;
esac

export TMPDIR="${OWO_MUX_TMPDIR:-${TMPDIR:-/tmp}}"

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

git_sha="$(git -C "${REPO_ROOT}" rev-parse HEAD)"
git_short_sha="$(git -C "${REPO_ROOT}" rev-parse --short HEAD)"
built_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

CARGO_BIN=""
if [[ "${NO_BUILD}" -eq 0 || -z "${OWO_MUX_BIN:-}" ]]; then
    CARGO_BIN="$(resolve_cargo_bin)"
fi

if [[ "${NO_BUILD}" -eq 1 && -n "${OWO_MUX_BIN:-}" ]]; then
    if [[ ! -f "${OWO_MUX_BIN}" || ! -x "${OWO_MUX_BIN}" ]]; then
        echo "error: built owo-mux binary not found or not executable: ${OWO_MUX_BIN}" >&2
        exit 1
    fi
fi

mkdir -p "${TMPDIR}"

if [[ "${NO_BUILD}" -eq 0 ]]; then
    build_args=(build --release)
    if [[ "${USE_PRECOMPILED_SHADERS}" -eq 1 ]]; then
        build_args+=(-p owo-mux-app --no-default-features)
    fi
    build_args+=(--bin owo-mux)
    # Utility QoS and a job cap keep the build behind terminals, tmux and sshd on a shared build box (#408).
    (cd "${REPO_ROOT}" && CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" taskpolicy -c utility "${CARGO_BIN}" "${build_args[@]}")

    gate_args=(--gate)
    if [[ "${STRICT}" -eq 1 ]]; then
        gate_args+=(--strict)
    fi
    gate_cargo_args=""
    if [[ "${USE_PRECOMPILED_SHADERS}" -eq 1 ]]; then
        gate_cargo_args="--no-default-features"
    fi
    if ! OWO_MUX_CARGO_BIN="${CARGO_BIN}" OWO_BENCH_CARGO_ARGS="${gate_cargo_args}" \
        "${REPO_ROOT}/scripts/bench.sh" "${gate_args[@]}"; then
        if [[ "${STRICT}" -eq 1 ]]; then
            echo "error: bench gate failed; nothing published" >&2
            exit 1
        fi
        echo "warning: bench gate did not complete; publishing anyway" >&2
    fi
fi

if [[ -n "${OWO_MUX_BIN:-}" ]]; then
    SRC_BIN="${OWO_MUX_BIN}"
else
    target_dir="$(
        cd "${REPO_ROOT}" && "${CARGO_BIN}" metadata --no-deps --format-version 1 \
            | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
    )"
    if [[ -z "${target_dir}" ]]; then
        echo "error: cargo metadata returned empty target_directory" >&2
        exit 1
    fi
    SRC_BIN="${target_dir}/release/owo-mux"
fi

if [[ ! -f "${SRC_BIN}" || ! -x "${SRC_BIN}" ]]; then
    echo "error: built owo-mux binary not found or not executable: ${SRC_BIN}" >&2
    exit 1
fi

version_tmp="$(mktemp "${TMPDIR}/owo-mux-version.XXXXXX")"
cleanup() {
    rm -f "${version_tmp}"
}
trap cleanup EXIT INT TERM

cat > "${version_tmp}" <<VERSION
sha=${git_sha}
short_sha=${git_short_sha}
built_at=${built_at}
VERSION
chmod 0644 "${version_tmp}"

mkdir -p "${PLAY_KIT_DIR}" "$(dirname "${INSTALL_BIN}")"
# -L dereferences symlinks; --ignore-times forces rsync to stage a temp file and atomically rename(), never mutating a running binary in place.
rsync -aL --ignore-times "${SRC_BIN}" "${PLAY_KIT_DIR}/owo-mux"
rsync -a --ignore-times "${version_tmp}" "${PLAY_KIT_DIR}/VERSION"
rsync -aL --ignore-times "${SRC_BIN}" "${INSTALL_BIN}"

printf 'published %s (%s) to %s and %s\n' \
    "${git_short_sha}" "${built_at}" "${PLAY_KIT_DIR}" "${INSTALL_BIN}"
