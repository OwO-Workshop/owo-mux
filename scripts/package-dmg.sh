#!/usr/bin/env bash
# package-dmg.sh: build OwO Mux.app and compressed Apple Silicon OwO-Mux-<X.Y.Z>-arm64.dmg + SHA256SUMS.txt.
# Supports Developer ID signing + notarytool + stapler (when OWO_MUX_SIGN_IDENTITY is set) and ad-hoc local dev fallback.
set -euo pipefail

APP_NAME="OwO Mux"
DMG_PREFIX="OwO-Mux"
EXECUTABLE_NAME="owo-mux"
FINDER_CUSTOM_ICON_HEX="0000000000000000040000000000000000000000000000000000000000000000"

# DMG Finder window geometry (640x400 Retina background + 28px Finder title bar; icons match scripts/icon.swift).
DMG_WIN_X=200
DMG_WIN_Y=120
DMG_WIN_W=640
DMG_WIN_H=428
DMG_ICON_SIZE=128
DMG_TEXT_SIZE=13
DMG_APP_X=160
DMG_APP_Y=185
DMG_APPS_X=480
DMG_APPS_Y=185

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--version <ver>] [--out-dir <dir>] [--bin <path>] [--no-build] [--require-signing]
  $0 --lint-entitlements <app-bundle>

Options:
  --version <ver>              Release version string (default: workspace.package.version from Cargo.toml)
  --out-dir <dir>              Output directory for .app, .dmg, and SHA256SUMS.txt (default: <repo>/dist)
  --bin <path>                 Use an already-built owo-mux binary (implies skipping cargo build)
  --no-build                   Skip cargo build and package an existing binary (--bin or release target)
  --require-signing            Fail closed unless Developer ID identity and notarization credentials are configured
  --lint-entitlements <bundle> Verify an .app bundle holds zero network entitlements and exit
  -h, --help                   Print this help message
USAGE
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
LINT_ENTITLEMENTS_TARGET=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: --version requires a non-empty value" >&2; usage; exit 2; }
            VERSION="$2"
            shift 2
            ;;
        --out-dir)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: --out-dir requires a non-empty value" >&2; usage; exit 2; }
            OUT_DIR="$2"
            shift 2
            ;;
        --bin)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: --bin requires a non-empty value" >&2; usage; exit 2; }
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
        --lint-entitlements)
            [[ $# -ge 2 && -n "$2" ]] || { echo "error: --lint-entitlements requires a non-empty value" >&2; usage; exit 2; }
            LINT_ENTITLEMENTS_TARGET="$2"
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

CODESIGN_BIN="${OWO_MUX_CODESIGN_BIN:-codesign}"

need_cmd() {
    local cmd="$1"
    if [[ "${cmd}" == */* ]]; then
        [[ -x "${cmd}" ]] || { echo "error: required executable not found: ${cmd}" >&2; exit 1; }
    else
        command -v "${cmd}" >/dev/null 2>&1 || { echo "error: required command not found in PATH: ${cmd}" >&2; exit 1; }
    fi
}

lint_zero_network_entitlements() {
    local target="$1"
    if [[ ! -d "${target}" ]]; then
        echo "error: entitlements lint target bundle not found: ${target}" >&2
        return 1
    fi

    local ent_xml=""
    if ! ent_xml="$("${CODESIGN_BIN}" -d --entitlements - --xml -- "${target}" 2>&1)"; then
        echo "error: codesign entitlements inspection failed for ${target}: ${ent_xml}" >&2
        return 1
    fi

    local forbidden
    for forbidden in \
        "com.apple.security.network.client" \
        "com.apple.security.network.server"; do
        if [[ "${ent_xml}" == *"<key>${forbidden}</key>"* ]]; then
            echo "error: forbidden Zone B1 network entitlement '${forbidden}' found in ${target}" >&2
            return 1
        fi
    done
}

if [[ -n "${LINT_ENTITLEMENTS_TARGET}" ]]; then
    need_cmd "${CODESIGN_BIN}"
    lint_zero_network_entitlements "${LINT_ENTITLEMENTS_TARGET}"
    exit 0
fi

SCRIPT_PATH="$(realpath "${BASH_SOURCE[0]}")"
REPO_ROOT="$(cd "$(dirname "${SCRIPT_PATH}")/.." && pwd)"
OUT_DIR="${OUT_DIR:-${REPO_ROOT}/dist}"

if [[ -z "${VERSION}" ]]; then
    VERSION="$(read_workspace_version "${REPO_ROOT}/Cargo.toml")"
fi
if [[ -z "${VERSION}" ]] || [[ "${VERSION}" == *".."* ]] || [[ ! "${VERSION}" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]]; then
    echo "error: invalid --version value: '${VERSION}' (expected [A-Za-z0-9][A-Za-z0-9._+-]* without '..')" >&2
    exit 2
fi
PLIST_VERSION="${VERSION#v}"
if [[ -z "${PLIST_VERSION}" ]]; then
    echo "error: invalid --version value: '${VERSION}'" >&2
    exit 2
fi

if [[ -e "${OUT_DIR}" && ! -d "${OUT_DIR}" ]]; then
    echo "error: --out-dir exists and is not a directory: ${OUT_DIR}" >&2
    exit 1
fi

SIGN_IDENTITY="${OWO_MUX_SIGN_IDENTITY:-}"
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
        echo "error: OWO_MUX_SIGN_IDENTITY is set, but notarization credentials are incomplete; set APPLE_NOTARY_KEYCHAIN_PROFILE or all of APPLE_NOTARY_KEY_PATH, APPLE_NOTARY_KEY_ID, APPLE_NOTARY_ISSUER_ID" >&2
        exit 1
    fi
elif [[ "${REQUIRE_SIGNING}" -eq 1 ]]; then
    echo "error: --require-signing specified, but OWO_MUX_SIGN_IDENTITY is unset" >&2
    exit 1
fi

is_ci_env() {
    case "${CI:-}" in
        true|TRUE|1|yes|YES) return 0 ;;
        *) return 1 ;;
    esac
}

if [[ -n "${OWO_MUX_TMPDIR:-}" ]]; then
    TMP_ROOT="${OWO_MUX_TMPDIR}"
elif [[ -n "${RUNNER_TEMP:-}" ]]; then
    TMP_ROOT="${RUNNER_TEMP}"
elif [[ -n "${TMPDIR:-}" ]]; then
    TMP_ROOT="${TMPDIR}"
else
    TMP_ROOT="/tmp"
fi

XCRUN_BIN="${OWO_MUX_XCRUN_BIN:-xcrun}"
SPCTL_BIN="${OWO_MUX_SPCTL_BIN:-spctl}"
CREATE_DMG_BIN="${OWO_MUX_CREATE_DMG_BIN:-create-dmg}"

for cmd in swift iconutil tiffutil hdiutil "${CODESIGN_BIN}" plutil python3 shasum xattr ditto; do
    need_cmd "${cmd}"
done
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    need_cmd "${XCRUN_BIN}"
    need_cmd "${SPCTL_BIN}"
fi

INFO_PLIST_TEMPLATE="${REPO_ROOT}/packaging/Info.plist"
COMPONENT_MANIFEST_TEMPLATE="${REPO_ROOT}/packaging/owo-component.json"
MUX_CONFIG_SCHEMA_TEMPLATE="${REPO_ROOT}/.owo-spec/schemas/v1/mux.schema.json"
ICON_GENERATOR="${REPO_ROOT}/scripts/icon.swift"
UNINSTALL_SCRIPT="${REPO_ROOT}/scripts/uninstall.sh"
BUNDLED_FONTS_DIR="${REPO_ROOT}/crates/owo-mux-app/assets/fonts"
[[ -f "${INFO_PLIST_TEMPLATE}" ]] || { echo "error: missing template plist: ${INFO_PLIST_TEMPLATE}" >&2; exit 1; }
[[ -f "${COMPONENT_MANIFEST_TEMPLATE}" ]] || { echo "error: missing component manifest: ${COMPONENT_MANIFEST_TEMPLATE}" >&2; exit 1; }
[[ -f "${MUX_CONFIG_SCHEMA_TEMPLATE}" ]] || { echo "error: missing mux config schema: ${MUX_CONFIG_SCHEMA_TEMPLATE}" >&2; exit 1; }
[[ -f "${ICON_GENERATOR}" ]] || { echo "error: missing icon generator: ${ICON_GENERATOR}" >&2; exit 1; }
[[ -f "${UNINSTALL_SCRIPT}" ]] || { echo "error: missing uninstall script: ${UNINSTALL_SCRIPT}" >&2; exit 1; }
[[ -d "${BUNDLED_FONTS_DIR}" ]] || { echo "error: missing bundled fonts dir: ${BUNDLED_FONTS_DIR}" >&2; exit 1; }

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

has_metal_toolchain() {
    command -v "${XCRUN_BIN}" >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx metal --version >/dev/null 2>&1 \
        && "${XCRUN_BIN}" -sdk macosx -f metallib >/dev/null 2>&1
}

if [[ -n "${BIN_PATH}" ]]; then
    if [[ ! -f "${BIN_PATH}" || ! -x "${BIN_PATH}" ]]; then
        echo "error: binary not found or not executable: ${BIN_PATH}" >&2
        exit 1
    fi
fi

# Portable Apple Silicon baseline (M1-M4), matching scripts/ship.sh.
export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}"

PRECOMPILED_SHADERS_MODE="${OWO_MUX_PRECOMPILED_SHADERS:-auto}"
USE_PRECOMPILED_SHADERS=0
if [[ "${NO_BUILD}" -eq 0 ]]; then
    case "${PRECOMPILED_SHADERS_MODE}" in
        auto)
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "warning: Xcode Metal Toolchain unavailable (run 'xcodebuild -downloadComponent MetalToolchain'); building with GPUI runtime-shaders fallback" >&2
            fi
            ;;
        1)
            if has_metal_toolchain; then
                USE_PRECOMPILED_SHADERS=1
            else
                echo "error: OWO_MUX_PRECOMPILED_SHADERS=1 requested, but Xcode Metal Toolchain is unavailable" >&2
                exit 1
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
fi

CARGO_BIN=""
if [[ "${NO_BUILD}" -eq 0 || -z "${BIN_PATH}" ]]; then
    CARGO_BIN="$(resolve_cargo_bin)"
fi

mkdir -p "${TMP_ROOT}"
export TMPDIR="${TMP_ROOT}"
WORK_DIR="$(mktemp -d "${TMP_ROOT}/owo-mux-dmg.XXXXXX")"
MOUNTED_VOLUME=""
MOUNTED_DEV=""

detach_volume() {
    local target="$1"
    for _ in 1 2 3 4 5; do
        if hdiutil detach -quiet "${target}" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    hdiutil detach -quiet -force "${target}" >/dev/null 2>&1 || true
}

cleanup() {
    if [[ -n "${MOUNTED_DEV}" ]]; then
        detach_volume "${MOUNTED_DEV}"
    elif [[ -n "${MOUNTED_VOLUME}" ]] && mount | grep -F "on ${MOUNTED_VOLUME} (" >/dev/null; then
        detach_volume "${MOUNTED_VOLUME}"
    fi
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

HOST_ARCH="$(uname -m)"
CARGO_TARGET_TRIPLE=""
if [[ "${HOST_ARCH}" != "arm64" ]]; then
    CARGO_TARGET_TRIPLE="aarch64-apple-darwin"
fi

if [[ "${NO_BUILD}" -eq 0 ]]; then
    build_args=(build --release --locked)
    if [[ -n "${CARGO_TARGET_TRIPLE}" ]]; then
        build_args+=(--target "${CARGO_TARGET_TRIPLE}")
    fi
    if [[ "${USE_PRECOMPILED_SHADERS}" -eq 1 ]]; then
        build_args+=(-p owo-mux-app --no-default-features)
    fi
    build_args+=(--bin "${EXECUTABLE_NAME}")
    # Utility QoS and a job cap keep the build behind terminals, tmux and sshd on a shared build box (#408).
    (cd "${REPO_ROOT}" && CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" taskpolicy -c utility "${CARGO_BIN}" "${build_args[@]}")
fi

if [[ -z "${BIN_PATH}" ]]; then
    target_dir="$(
        cd "${REPO_ROOT}" && "${CARGO_BIN}" metadata --no-deps --format-version 1 \
            | plutil -extract target_directory raw -
    )"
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
DMG_NAME="${DMG_PREFIX}-${PLIST_VERSION}-arm64.dmg"
DMG_STAGE="${WORK_DIR}/${DMG_NAME}"

mkdir -p "${ASSETS_DIR}" "${MODCACHE_DIR}" "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources" "${APP_BUNDLE}/Contents/Resources/Fonts"

ICON_MODE_FLAG="--ad-hoc"
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    ICON_MODE_FLAG="--signed"
fi
swift -module-cache-path "${MODCACHE_DIR}" "${ICON_GENERATOR}" "${ICON_MODE_FLAG}" "${ASSETS_DIR}" >/dev/null
iconutil -c icns "${ASSETS_DIR}/AppIcon.iconset" -o "${APP_BUNDLE}/Contents/Resources/AppIcon.icns"

cp "${INFO_PLIST_TEMPLATE}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "${PLIST_VERSION}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -replace CFBundleVersion -string "${PLIST_VERSION}" "${APP_BUNDLE}/Contents/Info.plist"
plutil -lint -s "${APP_BUNDLE}/Contents/Info.plist"

cp "${BIN_PATH}" "${APP_BUNDLE}/Contents/MacOS/${EXECUTABLE_NAME}"
chmod 0755 "${APP_BUNDLE}/Contents/MacOS/${EXECUTABLE_NAME}"
cp "${UNINSTALL_SCRIPT}" "${APP_BUNDLE}/Contents/Resources/uninstall.sh"
chmod 0755 "${APP_BUNDLE}/Contents/Resources/uninstall.sh"
cp "${COMPONENT_MANIFEST_TEMPLATE}" "${APP_BUNDLE}/Contents/Resources/owo-component.json"
chmod 0644 "${APP_BUNDLE}/Contents/Resources/owo-component.json"
cp "${MUX_CONFIG_SCHEMA_TEMPLATE}" "${APP_BUNDLE}/Contents/Resources/mux.schema.json"
chmod 0644 "${APP_BUNDLE}/Contents/Resources/mux.schema.json"
cp "${BUNDLED_FONTS_DIR}"/*.ttf "${BUNDLED_FONTS_DIR}"/OFL-0xProto.txt "${APP_BUNDLE}/Contents/Resources/Fonts/"
chmod 0644 "${APP_BUNDLE}/Contents/Resources/Fonts/"*
python3 - "${APP_BUNDLE}/Contents/Resources/owo-component.json" "${APP_BUNDLE}/Contents/Resources/mux.schema.json" <<'PY'
import json
import sys

manifest_path, schema_path = sys.argv[1], sys.argv[2]
with open(manifest_path, "r", encoding="utf-8") as f:
    manifest = json.load(f)
with open(schema_path, "r", encoding="utf-8") as f:
    schema = json.load(f)

if not isinstance(manifest, dict) or manifest.get("schema_version") != 1 or manifest.get("service_id") != "mux":
    sys.stderr.write("error: invalid owo-component.json manifest metadata\n")
    sys.exit(1)
if not isinstance(schema, dict) or "$schema" not in schema:
    sys.stderr.write("error: invalid mux.schema.json\n")
    sys.exit(1)
PY
xattr -cr "${APP_BUNDLE}"

notarize_artifact() {
    local artifact_path="$1"
    local result_json="$2"
    local notary_auth_args=()
    if [[ "${NOTARY_AUTH_MODE}" == "keychain-profile" ]]; then
        notary_auth_args=(--keychain-profile "${NOTARY_PROFILE}")
    else
        notary_auth_args=(--key "${NOTARY_KEY_PATH}" --key-id "${NOTARY_KEY_ID}" --issuer "${NOTARY_ISSUER_ID}")
    fi

    "${XCRUN_BIN}" notarytool submit "${artifact_path}" "${notary_auth_args[@]}" --wait --output-format json >"${result_json}"
    local notary_status notary_id
    notary_status="$(plutil -extract status raw "${result_json}" 2>/dev/null || true)"
    notary_id="$(plutil -extract id raw "${result_json}" 2>/dev/null || true)"
    if [[ "${notary_status}" != "Accepted" ]]; then
        echo "error: Apple notarization did not return Accepted for ${artifact_path} (status=${notary_status:-unknown}, id=${notary_id:-unknown})" >&2
        if [[ -n "${notary_id}" ]]; then
            "${XCRUN_BIN}" notarytool log "${notary_id}" "${notary_auth_args[@]}" >&2 || true
        fi
        exit 1
    fi
}

if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    "${CODESIGN_BIN}" --force --deep --options runtime --timestamp --sign "${SIGN_IDENTITY}" "${APP_BUNDLE}"
else
    "${CODESIGN_BIN}" --force --sign - "${APP_BUNDLE}"
fi
"${CODESIGN_BIN}" --verify --deep --strict "${APP_BUNDLE}"
lint_zero_network_entitlements "${APP_BUNDLE}"

# Notarize and staple the .app BEFORE copying it into the DMG so the bundled .app passes stapler validate inside the DMG.
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    APP_NOTARY_ZIP="${WORK_DIR}/${APP_NAME}.app.zip"
    ditto -c -k --keepParent "${APP_BUNDLE}" "${APP_NOTARY_ZIP}"
    notarize_artifact "${APP_NOTARY_ZIP}" "${WORK_DIR}/notary-app-result.json"
    rm -f "${APP_NOTARY_ZIP}"
    "${XCRUN_BIN}" stapler staple "${APP_BUNDLE}"
    "${XCRUN_BIN}" stapler validate "${APP_BUNDLE}"
    "${SPCTL_BIN}" --assess --type execute --verbose=2 "${APP_BUNDLE}"
fi

mkdir -p "${DMG_SRC}/.background"
ditto "${APP_BUNDLE}" "${DMG_SRC}/${APP_NAME}.app"
ln -s /Applications "${DMG_SRC}/Applications"
if ! tiff_err="$(tiffutil -cathidpicheck "${ASSETS_DIR}/background.png" "${ASSETS_DIR}/background@2x.png" \
    -out "${DMG_SRC}/.background/background.tiff" 2>&1)"; then
    echo "error: tiffutil failed: ${tiff_err}" >&2
    exit 1
fi

is_headless() {
    if [[ "${OWO_MUX_SKIP_FINDER_LAYOUT:-}" == "1" ]]; then
        return 0
    fi
    if [[ "${OWO_MUX_SKIP_FINDER_LAYOUT:-}" == "0" ]]; then
        return 1
    fi
    if is_ci_env; then
        return 0
    fi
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
    if [[ -x /usr/bin/SetFile ]] && /usr/bin/SetFile -a C "${volume_dir}" >/dev/null 2>&1; then
        return 0
    fi
    if command -v SetFile >/dev/null 2>&1 && SetFile -a C "${volume_dir}" >/dev/null 2>&1; then
        return 0
    fi
    xattr -wx com.apple.FinderInfo "${FINDER_CUSTOM_ICON_HEX}" "${volume_dir}"
}

BUILT_WITH_CREATE_DMG=0
if ! is_headless && [[ ! -e "/Volumes/${APP_NAME}" ]] && command -v "${CREATE_DMG_BIN}" >/dev/null 2>&1; then
    CREATE_DMG_SRC="${WORK_DIR}/create-dmg-src"
    CREATE_DMG_LOG="${WORK_DIR}/create-dmg.log"
    mkdir -p "${CREATE_DMG_SRC}"
    ditto "${APP_BUNDLE}" "${CREATE_DMG_SRC}/${APP_NAME}.app"
    if "${CREATE_DMG_BIN}" \
        --volname "${APP_NAME}" \
        --volicon "${APP_BUNDLE}/Contents/Resources/AppIcon.icns" \
        --background "${DMG_SRC}/.background/background.tiff" \
        --window-pos "${DMG_WIN_X}" "${DMG_WIN_Y}" \
        --window-size "${DMG_WIN_W}" "${DMG_WIN_H}" \
        --icon-size "${DMG_ICON_SIZE}" \
        --text-size "${DMG_TEXT_SIZE}" \
        --icon "${APP_NAME}.app" "${DMG_APP_X}" "${DMG_APP_Y}" \
        --app-drop-link "${DMG_APPS_X}" "${DMG_APPS_Y}" \
        --no-internet-enable \
        "${DMG_STAGE}" \
        "${CREATE_DMG_SRC}" >"${CREATE_DMG_LOG}" 2>&1; then
        BUILT_WITH_CREATE_DMG=1
    else
        echo "warning: create-dmg failed ($(tail -n 3 "${CREATE_DMG_LOG}" | tr '\n' ' ')); falling back to hdiutil packager" >&2
        if mount | grep -F "on /Volumes/${APP_NAME} (" >/dev/null; then
            detach_volume "/Volumes/${APP_NAME}"
        fi
        rm -f "${DMG_STAGE}"
    fi
fi

if [[ "${BUILT_WITH_CREATE_DMG}" -eq 0 ]]; then
    hdiutil create -quiet -volname "${APP_NAME}" -srcfolder "${DMG_SRC}" -fs HFS+ -format UDRW "${RW_DMG}"

    USE_FINDER_LAYOUT=0
    if ! is_headless; then
        if [[ -e "/Volumes/${APP_NAME}" ]]; then
            echo "warning: /Volumes/${APP_NAME} is already mounted; skipping Finder window layout" >&2
        else
            USE_FINDER_LAYOUT=1
        fi
    fi

    if [[ "${USE_FINDER_LAYOUT}" -eq 1 ]]; then
        attach_out="$(hdiutil attach -readwrite -noverify -noautoopen "${RW_DMG}")"
    else
        # Avoid -mountpoint inside external volumes (macOS hdiutil rejects non-/Volumes mountpoints with EACCES).
        attach_out="$(hdiutil attach -readwrite -noverify -noautoopen -nobrowse "${RW_DMG}")"
    fi
    MOUNTED_DEV="$(printf '%s\n' "${attach_out}" | awk '/^\/dev\// { print $1; exit }')"
    MOUNTED_VOLUME="$(printf '%s\n' "${attach_out}" | awk 'index($0, "/Volumes/") { print substr($0, index($0, "/Volumes/")); exit }')"
    if [[ -z "${MOUNTED_VOLUME}" || ! -d "${MOUNTED_VOLUME}" ]]; then
        echo "error: hdiutil attach did not report a mount point" >&2
        exit 1
    fi

    if [[ "${USE_FINDER_LAYOUT}" -eq 1 && "${MOUNTED_VOLUME}" == "/Volumes/${APP_NAME}" ]]; then
        OSASCRIPT_LOG="${WORK_DIR}/osascript.log"
        DMG_WIN_RIGHT=$((DMG_WIN_X + DMG_WIN_W))
        DMG_WIN_BOTTOM=$((DMG_WIN_Y + DMG_WIN_H))
        if osascript >"${OSASCRIPT_LOG}" 2>&1 <<EOF
tell application "Finder"
    tell disk "${APP_NAME}"
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set bounds of container window to {${DMG_WIN_X}, ${DMG_WIN_Y}, ${DMG_WIN_RIGHT}, ${DMG_WIN_BOTTOM}}
        set opts to icon view options of container window
        set arrangement of opts to not arranged
        set icon size of opts to ${DMG_ICON_SIZE}
        set text size of opts to ${DMG_TEXT_SIZE}
        set background picture of opts to file ".background:background.tiff"
        set position of item "${APP_NAME}.app" of container window to {${DMG_APP_X}, ${DMG_APP_Y}}
        set position of item "Applications" of container window to {${DMG_APPS_X}, ${DMG_APPS_Y}}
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
            echo "warning: Finder AppleScript layout unavailable ($(tail -n 2 "${OSASCRIPT_LOG}" | tr '\n' ' ')); continuing with headless DMG metadata" >&2
        fi
    fi

    # Write .VolumeIcon.icns and FinderInfo after Finder runs because macOS 15 Finder can clear them on open.
    apply_volume_icon "${MOUNTED_VOLUME}"
    sync
    detach_volume "${MOUNTED_DEV}"
    MOUNTED_VOLUME=""
    MOUNTED_DEV=""

    hdiutil convert -quiet "${RW_DMG}" -format UDZO -imagekey zlib-level=9 -o "${DMG_STAGE}"
fi

if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    "${CODESIGN_BIN}" --force --timestamp --sign "${SIGN_IDENTITY}" "${DMG_STAGE}"
    "${CODESIGN_BIN}" --verify --deep --strict "${DMG_STAGE}"

    notarize_artifact "${DMG_STAGE}" "${WORK_DIR}/notary-dmg-result.json"

    "${XCRUN_BIN}" stapler staple "${DMG_STAGE}"
    "${XCRUN_BIN}" stapler validate "${DMG_STAGE}"
    "${SPCTL_BIN}" --assess --type open --context context:primary-signature --verbose=2 "${DMG_STAGE}"
fi

mkdir -p "${OUT_DIR}"
STAGE_APP="${OUT_DIR}/.${APP_NAME}.app.tmp.$$"
STAGE_DMG="${OUT_DIR}/.${DMG_NAME}.tmp.$$"
STAGE_SUMS="${OUT_DIR}/.SHA256SUMS.txt.tmp.$$"
rm -rf "${STAGE_APP}" "${STAGE_DMG}" "${STAGE_SUMS}"

ditto "${APP_BUNDLE}" "${STAGE_APP}"
cp "${DMG_STAGE}" "${STAGE_DMG}"
dmg_sha256="$(shasum -a 256 "${STAGE_DMG}" | awk '{ print $1 }')"
printf '%s  %s\n' "${dmg_sha256}" "${DMG_NAME}" > "${STAGE_SUMS}"

rm -rf "${OUT_DIR}/${APP_NAME}.app"
mv "${STAGE_APP}" "${OUT_DIR}/${APP_NAME}.app"
mv -f "${STAGE_DMG}" "${OUT_DIR}/${DMG_NAME}"
mv -f "${STAGE_SUMS}" "${OUT_DIR}/SHA256SUMS.txt"

mode_label="ad-hoc"
if [[ "${SIGNED_MODE}" -eq 1 ]]; then
    mode_label="signed+notarized"
fi
printf 'packaged %s (%s) -> %s/%s and %s/SHA256SUMS.txt\n' \
    "${VERSION}" "${mode_label}" "${OUT_DIR}" "${DMG_NAME}" "${OUT_DIR}"
