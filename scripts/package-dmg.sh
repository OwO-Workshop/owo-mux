#!/usr/bin/env bash
# package-dmg.sh: build Code Buddy.app and compressed Apple Silicon CodeBuddy-<ver>-arm64.dmg + SHA256SUMS.txt.
# Supports Developer ID signing + notarytool + stapler (when CODE_BUDDY_SIGN_IDENTITY is set) and ad-hoc local dev fallback.
set -euo pipefail

APP_NAME="Code Buddy"
DMG_PREFIX="CodeBuddy"
EXECUTABLE_NAME="code-buddy"
FINDER_CUSTOM_ICON_HEX="0000000000000000040000000000000000000000000000000000000000000000"

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--version <ver>] [--out-dir <dir>] [--bin <path>] [--no-build] [--require-signing]

Options:
  --version <ver>    Release version string (default: workspace.package.version from Cargo.toml)
  --out-dir <dir>    Output directory for .app, .dmg, and SHA256SUMS.txt (default: <repo>/dist)
  --bin <path>       Use an already-built code-buddy binary (implies skipping cargo build)
  --no-build         Skip cargo build and package an existing binary (--bin, CODE_BUDDY_BIN, or release target)
  --require-signing  Fail closed unless Developer ID identity and notarization credentials are configured
  -h, --help         Print this help message
USAGE
}

resolve_realpath() {
    local target="$1"
    local dir base
    while [[ -L "${target}" ]]; do
        dir="$(cd -P "$(dirname "${target}")" && pwd)"
        target="$(readlink "${target}")"
        [[ "${target}" != /* ]] && target="${dir}/${target}"
    done
    dir="$(cd -P "$(dirname "${target}")" && pwd)"
    base="$(basename "${target}")"
    printf '%s/%s' "${dir}" "${base}"
}

read_workspace_version() {
    local cargo_toml="$1"
    awk '
        /^\[workspace\.package\]/ { in_section = 1; next }
        /^\[/ { in_section = 0 }
        in_section && /^version[[:space:]]*=/ {
            gsub(/.*=[[:space:]]*"/, "")
            gsub(/".*/, "")
            print
            exit
        }
    ' "${cargo_toml}"
}

VERSION=""
OUT_DIR=""
BIN_PATH=""
NO_BUILD=0
REQUIRE_SIGNING=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version)
            [[ $# -ge 2 ]] || { echo "error: --version requires a value" >&2; usage; exit 2; }
            VERSION="$2"
            shift 2
            ;;
        --out-dir)
            [[ $# -ge 2 ]] || { echo "error: --out-dir requires a value" >&2; usage; exit 2; }
            OUT_DIR="$2"
            shift 2
            ;;
        --bin)
            [[ $# -ge 2 ]] || { echo "error: --bin requires a value" >&2; usage; exit 2; }
            BIN_PATH="$2"
            NO_BUILD=1
            shift 2
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --require-signing)
            REQUIRE_SIGNING=1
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

SCRIPT_PATH="$(resolve_realpath "${BASH_SOURCE[0]}")"
REPO_ROOT="${CODE_BUDDY_REPO_ROOT:-$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)}"
OUT_DIR="${OUT_DIR:-${REPO_ROOT}/dist}"

if [[ -z "${VERSION}" ]]; then
    VERSION="$(read_workspace_version "${REPO_ROOT}/Cargo.toml")"
fi
if [[ -z "${VERSION}" ]] || [[ "${VERSION}" == *".."* ]] || [[ ! "${VERSION}" =~ ^[A-Za-z0-9._+-]+$ ]]; then
    echo "error: invalid --version value: '${VERSION}' (expected [A-Za-z0-9._+-]+ without '..')" >&2
    exit 2
fi
PLIST_VERSION="${VERSION#v}"
if [[ -z "${PLIST_VERSION}" ]]; then
    echo "error: invalid --version value: '${VERSION}'" >&2
    exit 2
fi

SIGN_IDENTITY="${CODE_BUDDY_SIGN_IDENTITY:-}"
NOTARY_PROFILE="${APPLE_NOTARY_KEYCHAIN_PROFILE:-}"
NOTARY_KEY_PATH="${APPLE_NOTARY_KEY_PATH:-}"
NOTARY_KEY_ID="${APPLE_NOTARY_KEY_ID:-}"
NOTARY_ISSUER_ID="${APPLE_NOTARY_ISSUER_ID:-}"

SIGNED_MODE=0
NOTARY_AUTH_MODE=""

# Preflight all signing and notarization configuration before building or writing files (PROG-064, PROG-075).
if [[ -n "${SIGN_IDENTITY}" ]]; then
    SIGNED_MODE=1
    if [[ -n "${NOTARY_PROFILE}" ]]; then
        NOTARY_AUTH_MODE="keychain-profile"
    elif [[ -n "${NOTARY_KEY_PATH}" && -n "${NOTARY_KEY_ID}" && -n "${NOTARY_ISSUER_ID}" ]]; then
        if [[ ! -f "${NOTARY_KEY_PATH}" ]]; then
            echo "error: APPLE_NOTARY_KEY_PATH does not exist: ${NOTARY_KEY_PATH}" >&2
            exit 1
        fi
        NOTARY_AUTH_MODE="api-key"
    else
        echo "error: CODE_BUDDY_SIGN_IDENTITY is set, but notarization credentials are incomplete; set APPLE_NOTARY_KEYCHAIN_PROFILE or all of APPLE_NOTARY_KEY_PATH, APPLE_NOTARY_KEY_ID, APPLE_NOTARY_ISSUER_ID" >&2
        exit 1
    fi
elif [[ "${REQUIRE_SIGNING}" -eq 1 ]]; then
    echo "error: --require-signing specified, but CODE_BUDDY_SIGN_IDENTITY is unset" >&2
    exit 1
fi

if [[ -n "${CODE_BUDDY_TMPDIR:-}" ]]; then
    TMP_ROOT="${CODE_BUDDY_TMPDIR}"
elif [[ -d "/Volumes/Tabletop" ]]; then
    TMP_ROOT="/Volumes/Tabletop/.tmp"
elif [[ -n "${TMPDIR:-}" ]]; then
    TMP_ROOT="${TMPDIR}"
else
    echo "error: /Volumes/Tabletop is not mounted and neither CODE_BUDDY_TMPDIR nor TMPDIR is set" >&2
    exit 1
fi

SWIFT_BIN="${CODE_BUDDY_SWIFT_BIN:-swift}"
CODESIGN_BIN="${CODE_BUDDY_CODESIGN_BIN:-codesign}"
XCRUN_BIN="${CODE_BUDDY_XCRUN_BIN:-xcrun}"
SPCTL_BIN="${CODE_BUDDY_SPCTL_BIN:-spctl}"
OSASCRIPT_BIN="${CODE_BUDDY_OSASCRIPT_BIN:-osascript}"
CREATE_DMG_BIN="${CODE_BUDDY_CREATE_DMG_BIN:-create-dmg}"

need_cmd() {
    local cmd="$1"
    if [[ "${cmd}" == */* ]]; then
        [[ -x "${cmd}" ]] || { echo "error: required executable not found: ${cmd}" >&2; exit 1; }
    else
        command -v "${cmd}" >/dev/null 2>&1 || { echo "error: required command not found in PATH: ${cmd}" >&2; exit 1; }
    fi
}

for cmd in "${SWIFT_BIN}" iconutil tiffutil hdiutil "${CODESIGN_BIN}" plutil shasum xattr ditto; do
    need_cmd "${cmd}"
done
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    need_cmd "${XCRUN_BIN}"
    need_cmd "${SPCTL_BIN}"
fi

INFO_PLIST_TEMPLATE="${REPO_ROOT}/packaging/Info.plist"
ICON_GENERATOR="${REPO_ROOT}/scripts/icon.swift"
[[ -f "${INFO_PLIST_TEMPLATE}" ]] || { echo "error: missing template plist: ${INFO_PLIST_TEMPLATE}" >&2; exit 1; }
[[ -f "${ICON_GENERATOR}" ]] || { echo "error: missing icon generator: ${ICON_GENERATOR}" >&2; exit 1; }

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

has_metal_toolchain() {
    command -v "${XCRUN_BIN}" >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx metal --version >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx -f metallib >/dev/null 2>&1
}

# Validate --bin early before doing work.
if [[ -n "${BIN_PATH}" ]]; then
    if [[ ! -f "${BIN_PATH}" || ! -x "${BIN_PATH}" ]]; then
        echo "error: binary not found or not executable: ${BIN_PATH}" >&2
        exit 1
    fi
elif [[ "${NO_BUILD}" -eq 1 && -n "${CODE_BUDDY_BIN:-}" ]]; then
    BIN_PATH="${CODE_BUDDY_BIN}"
    if [[ ! -f "${BIN_PATH}" || ! -x "${BIN_PATH}" ]]; then
        echo "error: CODE_BUDDY_BIN not found or not executable: ${BIN_PATH}" >&2
        exit 1
    fi
fi

# Portable Apple Silicon baseline (M1-M4), matching scripts/ship.sh.
export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}"

PRECOMPILED_SHADERS_MODE="${CODE_BUDDY_PRECOMPILED_SHADERS:-auto}"
USE_PRECOMPILED_SHADERS=0
if [[ "${NO_BUILD}" -eq 0 ]]; then
    case "${PRECOMPILED_SHADERS_MODE}" in
        auto)
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "warning: Xcode Metal Toolchain unavailable; building with GPUI runtime-shaders fallback" >&2
            fi
            ;;
        1)
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "error: CODE_BUDDY_PRECOMPILED_SHADERS=1 requested, but Xcode Metal Toolchain is unavailable" >&2
                exit 1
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
fi

CARGO_BIN=""
if [[ "${NO_BUILD}" -eq 0 || -z "${BIN_PATH}" ]]; then
    CARGO_BIN="$(resolve_cargo_bin)"
fi

mkdir -p "${TMP_ROOT}"
export TMPDIR="${TMP_ROOT}"
WORK_DIR="$(mktemp -d "${TMP_ROOT}/code-buddy-dmg.XXXXXX")"
MOUNTED_VOLUME=""
MOUNTED_DEV=""

cleanup() {
    if [[ -n "${MOUNTED_VOLUME}" ]] && mount | grep -Fq "on ${MOUNTED_VOLUME} "; then
        hdiutil detach -quiet "${MOUNTED_VOLUME}" >/dev/null 2>&1 \
            || hdiutil detach -quiet -force "${MOUNTED_VOLUME}" >/dev/null 2>&1 || true
    elif [[ -n "${MOUNTED_DEV}" ]]; then
        hdiutil detach -quiet -force "${MOUNTED_DEV}" >/dev/null 2>&1 || true
    fi
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

HOST_ARCH="$(uname -m)"
CARGO_TARGET_TRIPLE=""
if [[ "${HOST_ARCH}" != "arm64" ]]; then
    CARGO_TARGET_TRIPLE="aarch64-apple-darwin"
fi

if [[ "${NO_BUILD}" -eq 0 ]]; then
    build_args=(build --release)
    if [[ -n "${CARGO_TARGET_TRIPLE}" ]]; then
        build_args+=(--target "${CARGO_TARGET_TRIPLE}")
    fi
    if [[ "${USE_PRECOMPILED_SHADERS}" -eq 1 ]]; then
        build_args+=(-p code-buddy-app --no-default-features)
    fi
    build_args+=(--bin "${EXECUTABLE_NAME}")
    (cd "${REPO_ROOT}" && "${CARGO_BIN}" "${build_args[@]}")
fi

if [[ -z "${BIN_PATH}" ]]; then
    if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
        target_dir="${CARGO_TARGET_DIR}"
    else
        target_dir="$(
            cd "${REPO_ROOT}" && "${CARGO_BIN}" metadata --no-deps --format-version 1 \
                | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'
        )"
    fi
    if [[ -z "${target_dir}" ]]; then
        echo "error: unable to resolve cargo target_directory" >&2
        exit 1
    fi
    if [[ -n "${CARGO_TARGET_TRIPLE}" ]]; then
        BIN_PATH="${target_dir}/${CARGO_TARGET_TRIPLE}/release/${EXECUTABLE_NAME}"
    else
        BIN_PATH="${target_dir}/release/${EXECUTABLE_NAME}"
    fi
fi

if [[ ! -f "${BIN_PATH}" || ! -x "${BIN_PATH}" ]]; then
    echo "error: built binary not found or not executable: ${BIN_PATH}" >&2
    exit 1
fi

ASSETS_DIR="${WORK_DIR}/assets"
MODCACHE_DIR="${WORK_DIR}/swift-modcache"
APP_BUNDLE="${WORK_DIR}/${APP_NAME}.app"
DMG_SRC="${WORK_DIR}/dmg-src"
RW_DMG="${WORK_DIR}/rw.dmg"
DMG_NAME="${DMG_PREFIX}-${VERSION}-arm64.dmg"
DMG_STAGE="${WORK_DIR}/${DMG_NAME}"

mkdir -p "${ASSETS_DIR}" "${MODCACHE_DIR}" "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources"

ICON_MODE_FLAG="--ad-hoc"
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    ICON_MODE_FLAG="--signed"
fi
"${SWIFT_BIN}" -module-cache-path "${MODCACHE_DIR}" "${ICON_GENERATOR}" "${ICON_MODE_FLAG}" "${ASSETS_DIR}" >/dev/null
iconutil -c icns "${ASSETS_DIR}/AppIcon.iconset" -o "${APP_BUNDLE}/Contents/Resources/AppIcon.icns"

cp "${INFO_PLIST_TEMPLATE}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "${PLIST_VERSION}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${PLIST_VERSION}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -lint "${APP_BUNDLE}/Contents/Info.plist" >/dev/null

cp "${BIN_PATH}" "${APP_BUNDLE}/Contents/MacOS/${EXECUTABLE_NAME}"
chmod 0755 "${APP_BUNDLE}/Contents/MacOS/${EXECUTABLE_NAME}"
xattr -cr "${APP_BUNDLE}"

if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    "${CODESIGN_BIN}" --force --deep --options runtime --timestamp --sign "${SIGN_IDENTITY}" "${APP_BUNDLE}"
else
    "${CODESIGN_BIN}" --force --sign - "${APP_BUNDLE}"
fi
"${CODESIGN_BIN}" --verify --deep --strict "${APP_BUNDLE}"

mkdir -p "${DMG_SRC}/.background"
ditto "${APP_BUNDLE}" "${DMG_SRC}/${APP_NAME}.app"
ln -s /Applications "${DMG_SRC}/Applications"
tiffutil -cathidpicheck "${ASSETS_DIR}/background.png" "${ASSETS_DIR}/background@2x.png" \
    -out "${DMG_SRC}/.background/background.tiff" >/dev/null 2>&1

is_headless() {
    if [[ "${CODE_BUDDY_SKIP_FINDER_LAYOUT:-0}" == "1" ]]; then
        return 0
    fi
    case "${CI:-}" in
        true|TRUE|1|yes|YES)
            return 0
            ;;
    esac
    if [[ "$(launchctl managername 2>/dev/null || true)" != "Aqua" ]]; then
        return 0
    fi
    if ! pgrep -x Finder >/dev/null 2>&1; then
        return 0
    fi
    return 1
}

apply_volume_icon() {
    local volume_dir="$1"
    cp "${APP_BUNDLE}/Contents/Resources/AppIcon.icns" "${volume_dir}/.VolumeIcon.icns"
    if [[ -x /usr/bin/SetFile ]]; then
        /usr/bin/SetFile -a C "${volume_dir}"
    elif command -v SetFile >/dev/null 2>&1; then
        SetFile -a C "${volume_dir}"
    else
        xattr -wx com.apple.FinderInfo "${FINDER_CUSTOM_ICON_HEX}" "${volume_dir}"
    fi
}

BUILT_WITH_CREATE_DMG=0
if ! is_headless && command -v "${CREATE_DMG_BIN}" >/dev/null 2>&1; then
    CREATE_DMG_SRC="${WORK_DIR}/create-dmg-src"
    mkdir -p "${CREATE_DMG_SRC}"
    ditto "${APP_BUNDLE}" "${CREATE_DMG_SRC}/${APP_NAME}.app"
    if "${CREATE_DMG_BIN}" \
        --volname "${APP_NAME}" \
        --volicon "${APP_BUNDLE}/Contents/Resources/AppIcon.icns" \
        --background "${ASSETS_DIR}/background.png" \
        --window-pos 200 120 \
        --window-size 640 428 \
        --icon-size 128 \
        --text-size 13 \
        --icon "${APP_NAME}.app" 160 185 \
        --app-drop-link 480 185 \
        --no-internet-enable \
        "${DMG_STAGE}" \
        "${CREATE_DMG_SRC}" >/dev/null 2>&1; then
        BUILT_WITH_CREATE_DMG=1
    else
        echo "warning: create-dmg failed; falling back to hdiutil packager" >&2
        rm -f "${DMG_STAGE}"
    fi
fi

if [[ "${BUILT_WITH_CREATE_DMG}" -eq 0 ]]; then
    hdiutil create -quiet -volname "${APP_NAME}" -srcfolder "${DMG_SRC}" -fs HFS+ -format UDRW "${RW_DMG}"

    USE_FINDER_LAYOUT=0
    if ! is_headless && [[ ! -e "/Volumes/${APP_NAME}" ]]; then
        USE_FINDER_LAYOUT=1
    fi

    if [[ "${USE_FINDER_LAYOUT}" -eq 1 ]]; then
        attach_out="$(hdiutil attach -readwrite -noverify -noautoopen "${RW_DMG}")"
    else
        # Avoid -mountpoint inside external volumes (macOS hdiutil rejects non-/Volumes mountpoints with EACCES).
        attach_out="$(hdiutil attach -readwrite -noverify -noautoopen -nobrowse "${RW_DMG}")"
    fi
    MOUNTED_DEV="$(printf '%s\n' "${attach_out}" | awk 'NR == 1 { print $1 }')"
    MOUNTED_VOLUME="$(printf '%s\n' "${attach_out}" | awk 'index($0, "/Volumes/") { print substr($0, index($0, "/Volumes/")); exit }')"
    if [[ -z "${MOUNTED_VOLUME}" || ! -d "${MOUNTED_VOLUME}" ]]; then
        echo "error: hdiutil attach did not report a mount point" >&2
        exit 1
    fi

    if [[ "${USE_FINDER_LAYOUT}" -eq 1 && "${MOUNTED_VOLUME}" == "/Volumes/${APP_NAME}" ]]; then
        if "${OSASCRIPT_BIN}" >/dev/null 2>&1 <<EOF
tell application "Finder"
    tell disk "${APP_NAME}"
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set bounds of container window to {200, 120, 840, 548}
        set opts to icon view options of container window
        set arrangement of opts to not arranged
        set icon size of opts to 128
        set text size of opts to 13
        set background picture of opts to file ".background:background.tiff"
        set position of item "${APP_NAME}.app" of container window to {160, 185}
        set position of item "Applications" of container window to {480, 185}
        update without registering applications
        delay 1
        close
    end tell
end tell
EOF
        then
            for _ in 1 2 3 4 5; do
                [[ -e "${MOUNTED_VOLUME}/.DS_Store" ]] && break
                sleep 1
            done
        else
            echo "warning: Finder AppleScript layout unavailable; continuing with headless DMG metadata" >&2
        fi
    fi

    # Write .VolumeIcon.icns and FinderInfo after Finder runs because macOS 15 Finder can clear them on open.
    apply_volume_icon "${MOUNTED_VOLUME}"
    sync
    hdiutil detach -quiet "${MOUNTED_VOLUME}" || { sleep 2; hdiutil detach -quiet -force "${MOUNTED_VOLUME}"; }
    MOUNTED_VOLUME=""
    MOUNTED_DEV=""

    hdiutil convert -quiet "${RW_DMG}" -format UDZO -imagekey zlib-level=9 -o "${DMG_STAGE}"
fi

if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    "${CODESIGN_BIN}" --force --timestamp --sign "${SIGN_IDENTITY}" "${DMG_STAGE}"
    "${CODESIGN_BIN}" --verify --deep --strict "${DMG_STAGE}"

    if [[ "${NOTARY_AUTH_MODE}" == "keychain-profile" ]]; then
        "${XCRUN_BIN}" notarytool submit "${DMG_STAGE}" --keychain-profile "${NOTARY_PROFILE}" --wait
    else
        "${XCRUN_BIN}" notarytool submit "${DMG_STAGE}" \
            --key "${NOTARY_KEY_PATH}" \
            --key-id "${NOTARY_KEY_ID}" \
            --issuer "${NOTARY_ISSUER_ID}" \
            --wait
    fi

    "${XCRUN_BIN}" stapler staple "${DMG_STAGE}"
    "${SPCTL_BIN}" --assess --type execute --verbose=2 "${APP_BUNDLE}"
    "${SPCTL_BIN}" --assess --type open --context context:primary-signature --verbose=2 "${DMG_STAGE}"
fi

mkdir -p "${OUT_DIR}"
rm -rf "${OUT_DIR}/${APP_NAME}.app" "${OUT_DIR}/${DMG_NAME}"
ditto "${APP_BUNDLE}" "${OUT_DIR}/${APP_NAME}.app"
cp "${DMG_STAGE}" "${OUT_DIR}/${DMG_NAME}"
(cd "${OUT_DIR}" && shasum -a 256 "${DMG_NAME}" > SHA256SUMS.txt)

mode_label="ad-hoc"
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    mode_label="signed+notarized"
fi
printf 'packaged %s (%s) -> %s/%s and %s/SHA256SUMS.txt\n' \
    "${VERSION}" "${mode_label}" "${OUT_DIR}" "${DMG_NAME}" "${OUT_DIR}"
