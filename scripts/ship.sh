#!/usr/bin/env bash
# ship.sh: build code-buddy in release mode on mini, publish play-kit/code-buddy + play-kit/VERSION,
# and atomically update ~/.cargo/bin/code-buddy. Nothing is pushed to mbp; mbp pulls via update-mbp.sh.
set -euo pipefail

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--no-build]

Options:
  --no-build   Skip \`cargo build --release --bin code-buddy\` and publish the existing binary
  -h, --help   Print this help message
USAGE
}

NO_BUILD=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-build)
            NO_BUILD=1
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
REPO_ROOT="${CODE_BUDDY_REPO_ROOT:-$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)}"
PLAY_KIT_DIR="${CODE_BUDDY_PLAY_KIT_DIR:-${REPO_ROOT}/play-kit}"
INSTALL_BIN="${CODE_BUDDY_INSTALL_BIN:-${HOME}/.cargo/bin/code-buddy}"

if [[ -d "${INSTALL_BIN}" ]]; then
    echo "error: install target is a directory: ${INSTALL_BIN}" >&2
    exit 1
fi

# Portable Apple Silicon baseline (M1-M4): unlocks LSE atomics, crc32, dotprod, and FP16
# without emitting M4-only ARMv9.2/SME instructions (`-C target-cpu=native` would SIGILL on mbp).
export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}"

XCRUN_BIN="${CODE_BUDDY_XCRUN_BIN:-xcrun}"
PRECOMPILED_SHADERS_MODE="${CODE_BUDDY_PRECOMPILED_SHADERS:-auto}"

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
                echo "error: CODE_BUDDY_PRECOMPILED_SHADERS=1 requested, but Xcode Metal Toolchain is unavailable; run: xcodebuild -downloadComponent MetalToolchain" >&2
                exit 1
            fi
        fi
        ;;
    0)
        USE_PRECOMPILED_SHADERS=0
        ;;
    *)
        echo "error: invalid CODE_BUDDY_PRECOMPILED_SHADERS=${PRECOMPILED_SHADERS_MODE} (expected auto, 1, or 0)" >&2
        exit 2
        ;;
esac

# macOS launchd always pre-sets TMPDIR to internal SSD (/var/folders/...), so force Tabletop unless explicitly overridden.
if [[ -n "${CODE_BUDDY_TMPDIR:-}" ]]; then
    export TMPDIR="${CODE_BUDDY_TMPDIR}"
elif [[ -d "/Volumes/Tabletop" ]]; then
    export TMPDIR="/Volumes/Tabletop/.tmp"
else
    echo "error: /Volumes/Tabletop is not mounted and CODE_BUDDY_TMPDIR is unset; refusing to spill build temp files onto internal disk" >&2
    exit 1
fi

resolve_cargo_bin() {
    if [[ -n "${CODE_BUDDY_CARGO_BIN:-}" ]]; then
        printf '%s' "${CODE_BUDDY_CARGO_BIN}"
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
if [[ "${NO_BUILD}" -eq 0 || -z "${CODE_BUDDY_BIN:-}" ]]; then
    CARGO_BIN="$(resolve_cargo_bin)"
fi

if [[ "${NO_BUILD}" -eq 1 && -n "${CODE_BUDDY_BIN:-}" ]]; then
    if [[ ! -f "${CODE_BUDDY_BIN}" || ! -x "${CODE_BUDDY_BIN}" ]]; then
        echo "error: built code-buddy binary not found or not executable: ${CODE_BUDDY_BIN}" >&2
        exit 1
    fi
fi

mkdir -p "${TMPDIR}"

if [[ "${NO_BUILD}" -eq 0 ]]; then
    build_args=(build --release)
    if [[ "${USE_PRECOMPILED_SHADERS}" -eq 1 ]]; then
        build_args+=(-p code-buddy-app --no-default-features)
    fi
    build_args+=(--bin code-buddy)
    (cd "${REPO_ROOT}" && "${CARGO_BIN}" "${build_args[@]}")
fi

if [[ -n "${CODE_BUDDY_BIN:-}" ]]; then
    SRC_BIN="${CODE_BUDDY_BIN}"
else
    target_dir="$(
        cd "${REPO_ROOT}" && "${CARGO_BIN}" metadata --no-deps --format-version 1 \
            | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
    )"
    if [[ -z "${target_dir}" ]]; then
        echo "error: cargo metadata returned empty target_directory" >&2
        exit 1
    fi
    SRC_BIN="${target_dir}/release/code-buddy"
fi

if [[ ! -f "${SRC_BIN}" || ! -x "${SRC_BIN}" ]]; then
    echo "error: built code-buddy binary not found or not executable: ${SRC_BIN}" >&2
    exit 1
fi

version_tmp="$(mktemp "${TMPDIR}/code-buddy-version.XXXXXX")"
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
rsync -aL --ignore-times "${SRC_BIN}" "${PLAY_KIT_DIR}/code-buddy"
rsync -a --ignore-times "${version_tmp}" "${PLAY_KIT_DIR}/VERSION"
rsync -aL --ignore-times "${SRC_BIN}" "${INSTALL_BIN}"

printf 'published %s (%s) to %s and %s; on mbp run ./scripts/update-mbp.sh\n' \
    "${git_short_sha}" "${built_at}" "${PLAY_KIT_DIR}" "${INSTALL_BIN}"
