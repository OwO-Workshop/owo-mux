#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -n "${OWO_MUX_TEST_TMP_ROOT:-}" ]]; then
    TMP_BASE="${OWO_MUX_TEST_TMP_ROOT}"
elif [[ -n "${RUNNER_TEMP:-}" ]]; then
    TMP_BASE="${RUNNER_TEMP}"
elif [[ -n "${TMPDIR:-}" ]]; then
    TMP_BASE="${TMPDIR}"
else
    TMP_BASE="/tmp"
fi
mkdir -p "${TMP_BASE}"

PASS_COUNT=0
FAIL_COUNT=0
TEST_MOUNTED_DEV=""
TEST_MOUNTED_VOL=""

run_test() {
    local name="$1"
    local workdir="${TEST_ROOT}/${name}"
    mkdir -p "${workdir}"
    if bash "${BASH_SOURCE[0]}" --run-single "${name}" "${workdir}"; then
        printf 'PASS %s\n' "${name}"
        PASS_COUNT=$((PASS_COUNT + 1))
    else
        printf 'FAIL %s\n' "${name}" >&2
        FAIL_COUNT=$((FAIL_COUNT + 1))
    fi
}

assert_eq() {
    local actual="$1"
    local expected="$2"
    local context="${3:-assertion}"
    if [[ "${actual}" != "${expected}" ]]; then
        printf '  %s: expected %q, got %q\n' "${context}" "${expected}" "${actual}" >&2
        return 1
    fi
}

assert_file_exists() {
    local path="$1"
    if [[ ! -e "${path}" ]]; then
        printf '  expected path to exist: %s\n' "${path}" >&2
        return 1
    fi
}

assert_contains() {
    local haystack="$1"
    local needle="$2"
    local context="${3:-contains}"
    if [[ "${haystack}" != *"${needle}"* ]]; then
        printf '  %s: expected output to contain %q\n  actual: %s\n' "${context}" "${needle}" "${haystack}" >&2
        return 1
    fi
}

assert_not_contains() {
    local haystack="$1"
    local needle="$2"
    local context="${3:-not_contains}"
    if [[ "${haystack}" == *"${needle}"* ]]; then
        printf '  %s: did not expect output to contain %q\n  actual: %s\n' "${context}" "${needle}" "${haystack}" >&2
        return 1
    fi
}

png_dimensions() {
    local file="$1"
    local width height
    width="$(sips -g pixelWidth "${file}" | awk '/pixelWidth:/ {print $2}')"
    height="$(sips -g pixelHeight "${file}" | awk '/pixelHeight:/ {print $2}')"
    printf '%sx%s' "${width}" "${height}"
}

assert_png_transparent_corners() {
    local file="$1"
    local context="${2:-${file}}"
    python3 - "${file}" "${context}" <<'PY'
import struct
import sys
import zlib

path, context = sys.argv[1], sys.argv[2]
with open(path, "rb") as f:
    data = f.read()

if data[:8] != b"\x89PNG\r\n\x1a\n":
    sys.stderr.write(f"  {context}: not a valid PNG file\n")
    sys.exit(1)

pos = 8
idat = bytearray()
width = height = bit_depth = color_type = interlace = None
while pos + 12 <= len(data):
    length = struct.unpack(">I", data[pos : pos + 4])[0]
    tag = data[pos + 4 : pos + 8]
    chunk = data[pos + 8 : pos + 8 + length]
    pos += 12 + length
    if tag == b"IHDR":
        width, height, bit_depth, color_type, _comp, _filt, interlace = struct.unpack(">IIBBBBB", chunk[:13])
    elif tag == b"IDAT":
        idat.extend(chunk)
    elif tag == b"IEND":
        break

if width is None or height is None or width == 0 or height == 0:
    sys.stderr.write(f"  {context}: missing or empty IHDR\n")
    sys.exit(1)
if color_type != 6 or bit_depth != 8 or interlace != 0:
    sys.stderr.write(
        f"  {context}: expected 8-bit non-interlaced RGBA PNG (ct=6, bd=8, interlace=0), "
        f"got ct={color_type}, bd={bit_depth}, interlace={interlace}\n"
    )
    sys.exit(1)

raw = zlib.decompress(bytes(idat))
bpp = 4
stride = width * bpp
expected_len = height * (stride + 1)
if len(raw) != expected_len:
    sys.stderr.write(f"  {context}: unexpected decompressed size {len(raw)} != {expected_len}\n")
    sys.exit(1)

recon = bytearray(height * stride)
for y in range(height):
    ft = raw[y * (stride + 1)]
    row = raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)]
    out = y * stride
    for x in range(stride):
        a = recon[out + x - bpp] if x >= bpp else 0
        b = recon[out - stride + x] if y > 0 else 0
        c = recon[out - stride + x - bpp] if (x >= bpp and y > 0) else 0
        v = row[x]
        if ft == 0:
            p = v
        elif ft == 1:
            p = (v + a) & 0xFF
        elif ft == 2:
            p = (v + b) & 0xFF
        elif ft == 3:
            p = (v + ((a + b) >> 1)) & 0xFF
        elif ft == 4:
            pa = abs(b - c)
            pb = abs(a - c)
            pc = abs(a + b - 2 * c)
            pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
            p = (v + pr) & 0xFF
        else:
            sys.stderr.write(f"  {context}: unsupported PNG filter {ft} on row {y}\n")
            sys.exit(1)
        recon[out + x] = p

def alpha_at(px, py):
    return recon[py * stride + px * bpp + 3]

corners = [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)]
for cx, cy in corners:
    a = alpha_at(cx, cy)
    if a != 0:
        sys.stderr.write(f"  {context}: corner ({cx},{cy}) expected alpha=0, got alpha={a}\n")
        sys.exit(1)

center_a = alpha_at(width // 2, height // 2)
if center_a != 255:
    sys.stderr.write(
        f"  {context}: center ({width // 2},{height // 2}) expected alpha=255, got alpha={center_a}\n"
    )
    sys.exit(1)
PY
}

plist_value() {
    local file="$1"
    local key="$2"
    /usr/libexec/PlistBuddy -c "Print :${key}" "${file}"
}

cleanup_test_mount() {
    if [[ -n "${TEST_MOUNTED_DEV}" ]]; then
        hdiutil detach -quiet "${TEST_MOUNTED_DEV}" >/dev/null 2>&1 \
            || hdiutil detach -quiet -force "${TEST_MOUNTED_DEV}" >/dev/null 2>&1 || true
    elif [[ -n "${TEST_MOUNTED_VOL}" ]] && mount | grep -F "on ${TEST_MOUNTED_VOL} (" >/dev/null; then
        hdiutil detach -quiet "${TEST_MOUNTED_VOL}" >/dev/null 2>&1 \
            || hdiutil detach -quiet -force "${TEST_MOUNTED_VOL}" >/dev/null 2>&1 || true
    fi
    TEST_MOUNTED_DEV=""
    TEST_MOUNTED_VOL=""
}

test_gitignore_ignores_dist() {
    git -C "${REPO_ROOT}" check-ignore -q dist/OwO-Mux-0.1.0-arm64.dmg
    git -C "${REPO_ROOT}" check-ignore -q play-kit/owo-mux
}

test_bash_syntax_packaging_scripts() {
    bash -n "${REPO_ROOT}/scripts/package-dmg.sh"
    bash -n "${REPO_ROOT}/scripts/test-package-dmg.sh"
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "${REPO_ROOT}/scripts/package-dmg.sh" "${REPO_ROOT}/scripts/test-package-dmg.sh"
    fi
}

test_info_plist_valid_and_required_keys() {
    local plist="${REPO_ROOT}/packaging/Info.plist"
    assert_file_exists "${plist}"
    plutil -lint -s "${plist}"
    assert_eq "$(plist_value "${plist}" CFBundleIdentifier)" "dev.constdecimalserrno.owo-mux" "CFBundleIdentifier"
    assert_eq "$(plist_value "${plist}" CFBundleName)" "OwO Mux" "CFBundleName"
    assert_eq "$(plist_value "${plist}" CFBundleDisplayName)" "OwO Mux" "CFBundleDisplayName"
    assert_eq "$(plist_value "${plist}" CFBundleExecutable)" "owo-mux" "CFBundleExecutable"
    assert_eq "$(plist_value "${plist}" CFBundleIconFile)" "AppIcon" "CFBundleIconFile"
    assert_eq "$(plist_value "${plist}" CFBundlePackageType)" "APPL" "CFBundlePackageType"
    assert_eq "$(plist_value "${plist}" LSApplicationCategoryType)" "public.app-category.developer-tools" "LSApplicationCategoryType"
    assert_eq "$(plist_value "${plist}" LSMinimumSystemVersion)" "13.0" "LSMinimumSystemVersion"
    assert_eq "$(plist_value "${plist}" NSHighResolutionCapable)" "true" "NSHighResolutionCapable"
    assert_eq "$(plist_value "${plist}" CFBundleURLTypes:0:CFBundleURLSchemes:0)" "owo" "CFBundleURLTypes[0].CFBundleURLSchemes[0]"
    assert_eq "$(plist_value "${plist}" OwOComponent:product_id)" "mux" "OwOComponent.product_id"
    assert_eq "$(plist_value "${plist}" OwOComponent:schema_version)" "1" "OwOComponent.schema_version"
    assert_eq "$(plist_value "${plist}" OwOComponent:socket_path)" \~"/Library/Application Support/owo/mux/control.sock" "OwOComponent.socket_path"
    assert_eq "$(plist_value "${plist}" OwOComponent:capabilities:0)" "terminal-mux" "OwOComponent.capabilities[0]"
    assert_eq "$(plist_value "${plist}" OwOComponent:capabilities:1)" "webview-host" "OwOComponent.capabilities[1]"
    assert_eq "$(plist_value "${plist}" OwOComponent:capabilities:2)" "control-rpc" "OwOComponent.capabilities[2]"
    assert_eq "$(plist_value "${plist}" OwOComponent:capabilities:3)" "external-app-dock" "OwOComponent.capabilities[3]"
}

test_component_manifest_valid_and_schema_compliant() {
    local manifest="${REPO_ROOT}/packaging/owo-component.json"
    local component_schema="${REPO_ROOT}/.owo-spec/schemas/v1/component-manifest.schema.json"
    local mux_schema="${REPO_ROOT}/.owo-spec/schemas/v1/mux.schema.json"
    assert_file_exists "${manifest}"
    assert_file_exists "${component_schema}"
    assert_file_exists "${mux_schema}"

    python3 - "${manifest}" "${component_schema}" "${mux_schema}" <<'PY'
import json
import re
import sys

manifest_path, comp_schema_path, mux_schema_path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(manifest_path, "r", encoding="utf-8") as f:
    m = json.load(f)
with open(comp_schema_path, "r", encoding="utf-8") as f:
    comp_schema = json.load(f)
with open(mux_schema_path, "r", encoding="utf-8") as f:
    mux_schema = json.load(f)

allowed_top = set(comp_schema["properties"].keys())
required_top = set(comp_schema["required"])
actual_top = set(m.keys())
assert required_top.issubset(actual_top), f"missing required keys: {required_top - actual_top}"
assert actual_top.issubset(allowed_top), f"unexpected keys: {actual_top - allowed_top}"

assert m["schema_version"] == 1
assert m["protocol_version"] == "2.0.0"
assert m["min_protocol_version"] == "2.0.0"
assert m["service_id"] == "mux"
assert m["display_name"] == "OwO Mux"
assert m["binary_path"] == "Contents/MacOS/owo-mux"
assert m["direct_socket"] == "~/Library/Application Support/owo/mux/control.sock"
assert len(m["direct_socket"].encode("utf-8")) <= 103
assert m["config_file"] == "mux.toml"
assert m["config_schema_path"] == "mux.schema.json"
assert m["default_policy_tier"] == "allow"

ui = m["ui_surface"]
assert set(ui.keys()) <= set(comp_schema["$defs"]["uiSurface"]["properties"].keys())
assert set(comp_schema["$defs"]["uiSurface"]["required"]) <= set(ui.keys())
assert ui["surface"] == "mux"

purge = m["purge_metadata"]
assert set(purge.keys()) <= set(comp_schema["$defs"]["purgeMetadata"]["properties"].keys())
assert purge["runtime_dir"] == "mux"
assert purge["bundle_id"] == "dev.constdecimalserrno.owo-mux"
assert purge["tcc_reset"] is True

cold = m["cold_start"]
assert set(cold.keys()) <= set(comp_schema["$defs"]["coldStart"]["properties"].keys())
assert cold["kind"] == "app_bundle"
assert cold["label"] == "dev.constdecimalserrno.owo-mux"

for field_val in [m["binary_path"], m["direct_socket"], m["config_schema_path"], ui["bundle_dir"], ui.get("icon", "")]:
    assert not re.search(r"(^|/)\.\.(/|$)", field_val), f"traversal found in {field_val}"

assert isinstance(mux_schema, dict) and "$schema" in mux_schema
PY
}

test_icon_swift_generates_iconset_backgrounds_and_logo() {
    local dir="$1"
    local modcache="${dir}/swift-modcache"
    local out_adhoc="${dir}/adhoc"
    local out_signed="${dir}/signed"
    local logo_path="${dir}/logo.png"
    mkdir -p "${modcache}"

    assert_file_exists "${REPO_ROOT}/scripts/icon.swift"

    swift -module-cache-path "${modcache}" "${REPO_ROOT}/scripts/icon.swift" --ad-hoc "${out_adhoc}" "${logo_path}" >/dev/null
    swift -module-cache-path "${modcache}" "${REPO_ROOT}/scripts/icon.swift" --signed "${out_signed}" >/dev/null

    local expected_pairs=(
        "icon_16x16.png:16x16"
        "icon_16x16@2x.png:32x32"
        "icon_32x32.png:32x32"
        "icon_32x32@2x.png:64x64"
        "icon_128x128.png:128x128"
        "icon_128x128@2x.png:256x256"
        "icon_256x256.png:256x256"
        "icon_256x256@2x.png:512x512"
        "icon_512x512.png:512x512"
        "icon_512x512@2x.png:1024x1024"
    )
    local entry fname dims
    for entry in "${expected_pairs[@]}"; do
        fname="${entry%%:*}"
        dims="${entry##*:}"
        assert_file_exists "${out_adhoc}/AppIcon.iconset/${fname}"
        assert_eq "$(png_dimensions "${out_adhoc}/AppIcon.iconset/${fname}")" "${dims}" "${fname} dimensions"
        assert_png_transparent_corners "${out_adhoc}/AppIcon.iconset/${fname}" "AppIcon.iconset/${fname}"
    done

    assert_file_exists "${logo_path}"
    assert_eq "$(png_dimensions "${logo_path}")" "512x512" "logo.png dimensions"
    assert_png_transparent_corners "${logo_path}" "generated logo.png"

    local figma_icon="${REPO_ROOT}/.owo-spec/assets/product-icons/png/owo-mux.png"
    assert_file_exists "${figma_icon}"
    assert_eq "$(png_dimensions "${figma_icon}")" "1024x1024" "canonical Figma icon dimensions"
    if ! cmp -s "${out_adhoc}/AppIcon.iconset/icon_512x512@2x.png" "${figma_icon}"; then
        echo "  expected icon_512x512@2x.png to match canonical Figma icon ${figma_icon}" >&2
        return 1
    fi

    assert_file_exists "${out_adhoc}/background.png"
    assert_file_exists "${out_adhoc}/background@2x.png"
    assert_eq "$(png_dimensions "${out_adhoc}/background.png")" "640x400" "ad-hoc background.png"
    assert_eq "$(png_dimensions "${out_adhoc}/background@2x.png")" "1280x800" "ad-hoc background@2x.png"

    assert_file_exists "${out_signed}/background.png"
    assert_file_exists "${out_signed}/background@2x.png"
    assert_eq "$(png_dimensions "${out_signed}/background.png")" "640x400" "signed background.png"
    assert_eq "$(png_dimensions "${out_signed}/background@2x.png")" "1280x800" "signed background@2x.png"

    if cmp -s "${out_adhoc}/background@2x.png" "${out_signed}/background@2x.png"; then
        echo "  expected --signed and --ad-hoc backgrounds to differ (Gatekeeper hint line)" >&2
        return 1
    fi

    local bad_status=0
    swift -module-cache-path "${modcache}" "${REPO_ROOT}/scripts/icon.swift" --bogus-flag "${dir}/bad" >/dev/null 2>&1 || bad_status=$?
    assert_eq "${bad_status}" "2" "unknown flag exit code"
    if [[ -e "${dir}/bad" ]]; then
        echo "  expected no output dir created on invalid flag" >&2
        return 1
    fi

    local empty_status=0
    swift -module-cache-path "${modcache}" "${REPO_ROOT}/scripts/icon.swift" "" >/dev/null 2>&1 || empty_status=$?
    assert_eq "${empty_status}" "2" "empty out-dir exit code"
}

test_docs_logo_committed_and_readme_references_it() {
    assert_file_exists "${REPO_ROOT}/docs/logo.png"
    assert_eq "$(png_dimensions "${REPO_ROOT}/docs/logo.png")" "512x512" "docs/logo.png dimensions"
    assert_png_transparent_corners "${REPO_ROOT}/docs/logo.png" "docs/logo.png"
    if ! grep -q "docs/logo.png" "${REPO_ROOT}/README.md"; then
        echo "  README.md does not reference docs/logo.png" >&2
        return 1
    fi
}

test_package_dmg_ad_hoc_no_build_produces_valid_app_dmg_and_checksums() {
    local dir="$1"
    local dummy_bin="${dir}/owo-mux"
    local out_dir="${dir}/out"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_SIGN_IDENTITY="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "v0.2.3" \
            --out-dir "${out_dir}" >/dev/null

    local app="${out_dir}/OwO Mux.app"
    local dmg="${out_dir}/OwO-Mux-0.2.3-arm64.dmg"
    local sums="${out_dir}/SHA256SUMS.txt"

    assert_file_exists "${app}/Contents/Info.plist"
    assert_file_exists "${app}/Contents/Resources/AppIcon.icns"
    assert_file_exists "${app}/Contents/Resources/uninstall.sh"
    assert_file_exists "${app}/Contents/Resources/owo-component.json"
    assert_file_exists "${app}/Contents/Resources/mux.schema.json"
    if ! cmp -s "${app}/Contents/Resources/owo-component.json" "${REPO_ROOT}/packaging/owo-component.json"; then
        echo "  packaged owo-component.json differs from packaging/owo-component.json" >&2
        return 1
    fi
    if ! cmp -s "${app}/Contents/Resources/mux.schema.json" "${REPO_ROOT}/.owo-spec/schemas/v1/mux.schema.json"; then
        echo "  packaged mux.schema.json differs from .owo-spec/schemas/v1/mux.schema.json" >&2
        return 1
    fi
    if [[ ! -x "${app}/Contents/Resources/uninstall.sh" ]]; then
        echo "  expected bundled uninstall.sh to be executable" >&2
        return 1
    fi
    assert_file_exists "${app}/Contents/MacOS/owo-mux"
    assert_file_exists "${dmg}"
    assert_file_exists "${sums}"

    plutil -lint -s "${app}/Contents/Info.plist"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleIdentifier)" "dev.constdecimalserrno.owo-mux" "bundle id"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleShortVersionString)" "0.2.3" "short version strips leading v"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleVersion)" "0.2.3" "bundle version strips leading v"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" OwOComponent:product_id)" "mux" "packaged OwOComponent.product_id"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" OwOComponent:schema_version)" "1" "packaged OwOComponent.schema_version"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleURLTypes:0:CFBundleURLSchemes:0)" "owo" "packaged CFBundleURLTypes[0].CFBundleURLSchemes[0]"
    "${REPO_ROOT}/scripts/package-dmg.sh" --lint-entitlements "${app}" >/dev/null

    local icns_magic
    icns_magic="$(head -c 4 "${app}/Contents/Resources/AppIcon.icns")"
    assert_eq "${icns_magic}" "icns" "AppIcon.icns magic header"

    codesign --verify --deep --strict "${app}"

    # Tampering with Contents/Resources/owo-component.json must break codesign sealing.
    local tampered_app="${dir}/tampered/OwO Mux.app"
    mkdir -p "${dir}/tampered"
    ditto "${app}" "${tampered_app}"
    printf ' ' >> "${tampered_app}/Contents/Resources/owo-component.json"
    if codesign --verify --deep --strict "${tampered_app}" >/dev/null 2>&1; then
        echo "  expected tampered owo-component.json to fail codesign --verify --deep --strict" >&2
        return 1
    fi

    local dmg_format
    dmg_format="$(hdiutil imageinfo "${dmg}" | awk '/Format:/ { print $2; exit }')"
    assert_eq "${dmg_format}" "UDZO" "compressed DMG format"

    (cd "${out_dir}" && shasum -a 256 -c SHA256SUMS.txt >/dev/null)

    trap cleanup_test_mount EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    local attach_out
    attach_out="$(hdiutil attach -readonly -nobrowse -noverify -noautoopen "${dmg}")"
    TEST_MOUNTED_DEV="$(printf '%s\n' "${attach_out}" | awk '/^\/dev\// { print $1; exit }')"
    TEST_MOUNTED_VOL="$(printf '%s\n' "${attach_out}" | awk 'index($0, "/Volumes/") { print substr($0, index($0, "/Volumes/")); exit }')"
    if [[ -z "${TEST_MOUNTED_VOL}" || ! -d "${TEST_MOUNTED_VOL}" ]]; then
        echo "  failed to mount produced DMG" >&2
        return 1
    fi

    assert_file_exists "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/MacOS/owo-mux"
    assert_file_exists "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/Resources/AppIcon.icns"
    assert_file_exists "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/Resources/uninstall.sh"
    assert_file_exists "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/Resources/owo-component.json"
    assert_file_exists "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/Resources/mux.schema.json"
    if [[ ! -x "${TEST_MOUNTED_VOL}/OwO Mux.app/Contents/Resources/uninstall.sh" ]]; then
        echo "  expected mounted DMG uninstall.sh to be executable" >&2
        return 1
    fi
    assert_file_exists "${TEST_MOUNTED_VOL}/.background/background.tiff"
    assert_file_exists "${TEST_MOUNTED_VOL}/.VolumeIcon.icns"

    codesign --verify --deep --strict "${TEST_MOUNTED_VOL}/OwO Mux.app"

    local tiff_dirs
    tiff_dirs="$(tiffutil -info "${TEST_MOUNTED_VOL}/.background/background.tiff" | grep -c '^Directory at')"
    assert_eq "${tiff_dirs}" "2" "Retina TIFF contains both 1x and 2x directories"

    local finder_info
    finder_info="$(xattr -px com.apple.FinderInfo "${TEST_MOUNTED_VOL}" | tr -d '[:space:]' | tr '[:lower:]' '[:upper:]')"
    assert_contains "${finder_info}" "0400" "mounted DMG has custom-icon FinderInfo flag"

    if [[ ! -L "${TEST_MOUNTED_VOL}/Applications" ]]; then
        echo "  expected Applications symlink inside mounted DMG" >&2
        return 1
    fi
    assert_eq "$(readlink "${TEST_MOUNTED_VOL}/Applications")" "/Applications" "Applications symlink target"

    cleanup_test_mount
    trap - EXIT INT TERM
}

test_package_dmg_require_signing_fails_closed() {
    local dir="$1"
    local dummy_bin="${dir}/owo-mux"
    local out_dir="${dir}/out"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    local err_file="${dir}/err1.txt"
    local status=0
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_SIGN_IDENTITY="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.3" \
            --out-dir "${out_dir}" \
            --require-signing > /dev/null 2>"${err_file}" || status=$?

    assert_eq "${status}" "1" "missing identity exit code"
    assert_contains "$(cat "${err_file}")" "OWO_MUX_SIGN_IDENTITY" "missing identity error"
    if [[ -e "${out_dir}" ]]; then
        echo "  expected out_dir untouched on preflight failure" >&2
        return 1
    fi

    local err_file2="${dir}/err2.txt"
    status=0
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_SIGN_IDENTITY="Developer ID Application: Example (TEAMID)" \
    APPLE_NOTARY_KEYCHAIN_PROFILE="" \
    APPLE_NOTARY_KEY_PATH="" \
    APPLE_NOTARY_KEY_ID="" \
    APPLE_NOTARY_ISSUER_ID="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.3" \
            --out-dir "${out_dir}" \
            --require-signing > /dev/null 2>"${err_file2}" || status=$?

    assert_eq "${status}" "1" "missing notary creds exit code"
    assert_contains "$(cat "${err_file2}")" "APPLE_NOTARY_" "missing notary creds error"
    if [[ -e "${out_dir}" ]]; then
        echo "  expected out_dir untouched on notary preflight failure" >&2
        return 1
    fi
}

test_package_dmg_signed_mode_invokes_codesign_notary_stapler_spctl() {
    local dir="$1"
    local dummy_bin="${dir}/owo-mux"
    local mock_bin="${dir}/mock-bin"
    local fake_key="${dir}/AuthKey_TEST.p8"
    local log_file="${dir}/calls.log"
    mkdir -p "${mock_bin}"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"
    printf 'fake-key' > "${fake_key}"

    cat > "${mock_bin}/codesign" <<EOF
#!/usr/bin/env bash
{ printf 'codesign'; for a in "\$@"; do printf ' [%s]' "\$a"; done; printf '\n'; } >> "${log_file}"
exit 0
EOF
    cat > "${mock_bin}/xcrun" <<EOF
#!/usr/bin/env bash
{ printf 'xcrun'; for a in "\$@"; do printf ' [%s]' "\$a"; done; printf '\n'; } >> "${log_file}"
if [[ "\${1:-}" == "notarytool" && "\${2:-}" == "submit" ]]; then
    printf '{"id":"sub-123","status":"%s"}\n' "\${MOCK_NOTARY_STATUS:-Accepted}"
elif [[ "\${1:-}" == "notarytool" && "\${2:-}" == "log" ]]; then
    printf '{"issues":[{"message":"mock rejection"}]}\n'
fi
exit 0
EOF
    cat > "${mock_bin}/spctl" <<EOF
#!/usr/bin/env bash
{ printf 'spctl'; for a in "\$@"; do printf ' [%s]' "\$a"; done; printf '\n'; } >> "${log_file}"
exit 0
EOF
    chmod 0755 "${mock_bin}/codesign" "${mock_bin}/xcrun" "${mock_bin}/spctl"

    # Case 1: App Store Connect API key env vars + exact ordered sequence
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp1" \
    OWO_MUX_CODESIGN_BIN="${mock_bin}/codesign" \
    OWO_MUX_XCRUN_BIN="${mock_bin}/xcrun" \
    OWO_MUX_SPCTL_BIN="${mock_bin}/spctl" \
    OWO_MUX_SIGN_IDENTITY="Developer ID Application: Test (TEAM123)" \
    APPLE_NOTARY_KEY_PATH="${fake_key}" \
    APPLE_NOTARY_KEY_ID="KEY123" \
    APPLE_NOTARY_ISSUER_ID="ISSUER123" \
    APPLE_NOTARY_KEYCHAIN_PROFILE="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "1.0.0" \
            --out-dir "${dir}/out1" \
            --require-signing >/dev/null

    local line_num=0
    local expected_ordered=(
        "codesign [--force] [--deep] [--options] [runtime] [--timestamp] [--sign] [Developer ID Application: Test (TEAM123)]"
        "codesign [--verify] [--deep] [--strict]"
        "codesign [-d] [--entitlements] [-] [--xml] [--]"
        "xcrun [notarytool] [submit]"
        "xcrun [stapler] [staple]"
        "xcrun [stapler] [validate]"
        "spctl [--assess] [--type] [execute] [--verbose=2]"
        "codesign [--force] [--timestamp] [--sign] [Developer ID Application: Test (TEAM123)]"
        "codesign [--verify] [--deep] [--strict]"
        "xcrun [notarytool] [submit]"
        "xcrun [stapler] [staple]"
        "xcrun [stapler] [validate]"
        "spctl [--assess] [--type] [open] [--context] [context:primary-signature] [--verbose=2]"
    )
    local actual_lines=()
    while IFS= read -r line; do
        actual_lines+=("${line}")
    done < "${log_file}"
    assert_eq "${#actual_lines[@]}" "${#expected_ordered[@]}" "signed workflow call count"
    for line_num in "${!expected_ordered[@]}"; do
        assert_contains "${actual_lines[${line_num}]}" "${expected_ordered[${line_num}]}" "ordered call #$((line_num + 1))"
    done
    assert_contains "${actual_lines[3]}" "OwO Mux.app.zip]" "notarize app zip before DMG"
    assert_contains "${actual_lines[3]}" "[--key] [${fake_key}] [--key-id] [KEY123] [--issuer] [ISSUER123] [--wait] [--output-format] [json]" "app notarytool API key flags"
    assert_contains "${actual_lines[4]}" "OwO Mux.app]" "staple app before DMG"
    assert_contains "${actual_lines[9]}" "OwO-Mux-1.0.0-arm64.dmg]" "notarize dmg"
    assert_contains "${actual_lines[9]}" "[--key] [${fake_key}] [--key-id] [KEY123] [--issuer] [ISSUER123] [--wait] [--output-format] [json]" "dmg notarytool API key flags"
    assert_contains "${actual_lines[10]}" "OwO-Mux-1.0.0-arm64.dmg]" "staple dmg"
    assert_file_exists "${dir}/out1/OwO-Mux-1.0.0-arm64.dmg"
    (cd "${dir}/out1" && shasum -a 256 -c SHA256SUMS.txt >/dev/null)

    # Case 2: Keychain profile auth omits API key flags
    : > "${log_file}"
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp2" \
    OWO_MUX_CODESIGN_BIN="${mock_bin}/codesign" \
    OWO_MUX_XCRUN_BIN="${mock_bin}/xcrun" \
    OWO_MUX_SPCTL_BIN="${mock_bin}/spctl" \
    OWO_MUX_SIGN_IDENTITY="Developer ID Application: Test (TEAM123)" \
    APPLE_NOTARY_KEYCHAIN_PROFILE="owo-mux-notary" \
    APPLE_NOTARY_KEY_PATH="" \
    APPLE_NOTARY_KEY_ID="" \
    APPLE_NOTARY_ISSUER_ID="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "1.0.1" \
            --out-dir "${dir}/out2" \
            --require-signing >/dev/null

    local calls
    calls="$(cat "${log_file}")"
    assert_contains "${calls}" "[--keychain-profile] [owo-mux-notary] [--wait] [--output-format] [json]" "notarytool keychain profile"
    assert_not_contains "${calls}" "[--key]" "keychain profile omits --key"

    # Case 3: Rejected notarization (status=Invalid) fails closed and fetches notarytool log
    : > "${log_file}"
    local reject_status=0
    local reject_err="${dir}/reject.err"
    CI=true \
    MOCK_NOTARY_STATUS="Invalid" \
    OWO_MUX_TMPDIR="${dir}/tmp3" \
    OWO_MUX_CODESIGN_BIN="${mock_bin}/codesign" \
    OWO_MUX_XCRUN_BIN="${mock_bin}/xcrun" \
    OWO_MUX_SPCTL_BIN="${mock_bin}/spctl" \
    OWO_MUX_SIGN_IDENTITY="Developer ID Application: Test (TEAM123)" \
    APPLE_NOTARY_KEYCHAIN_PROFILE="owo-mux-notary" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "1.0.2" \
            --out-dir "${dir}/out3" \
            --require-signing >/dev/null 2>"${reject_err}" || reject_status=$?
    assert_eq "${reject_status}" "1" "rejected notarization exit code"
    assert_contains "$(cat "${log_file}")" "xcrun [notarytool] [log] [sub-123]" "fetches notarytool log on rejection"
    if [[ -e "${dir}/out3/OwO-Mux-1.0.2-arm64.dmg" ]]; then
        echo "  expected no DMG published on rejected notarization" >&2
        return 1
    fi
}

test_package_dmg_default_build_and_cli_validation() {
    local dir="$1"
    local fake_bin="${dir}/fake-bin"
    local fake_target="${dir}/cargo-target"
    local cargo_log="${dir}/cargo.log"
    mkdir -p "${fake_bin}" "${fake_target}/release"

    cat > "${fake_bin}/cargo" <<EOF
#!/usr/bin/env bash
printf 'cargo %s|JOBS=%s|PRI=%s\n' "\$*" "\${CARGO_BUILD_JOBS:-}" "\$(ps -o pri= -p \$\$ | tr -d ' ')" >> "${cargo_log}"
if [[ "\${1:-}" == "metadata" ]]; then
    printf '{"target_directory":"%s"}\n' "${fake_target}"
    exit 0
fi
cp /usr/bin/true "${fake_target}/release/owo-mux"
chmod 0755 "${fake_target}/release/owo-mux"
exit 0
EOF
    chmod 0755 "${fake_bin}/cargo"

    env -u CARGO_BUILD_JOBS \
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_CARGO_BIN="${fake_bin}/cargo" \
    OWO_MUX_PRECOMPILED_SHADERS="0" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --out-dir "${dir}/out" >/dev/null

    local expected_version
    expected_version="$(awk '/^\[workspace\.package\]/{f=1;next}/^\[/{f=0}f && /^version/{gsub(/.*=[[:space:]]*"/,"");gsub(/".*/,"");print;exit}' "${REPO_ROOT}/Cargo.toml")"
    assert_file_exists "${dir}/out/OwO-Mux-${expected_version}-arm64.dmg"
    local utility_pri
    utility_pri="$(taskpolicy -c utility sh -c 'ps -o pri= -p $$' | tr -d ' ')"
    assert_contains "$(cat "${cargo_log}")" "cargo build --release --locked --bin owo-mux|JOBS=4|PRI=${utility_pri}" "default build invoked cargo --locked at utility QoS with a job cap"

    # Reject invalid version, leading-dash version, empty option value, and regular-file --out-dir
    local dummy_bin="${dir}/owo-mux"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    local status=0
    CI=true OWO_MUX_TMPDIR="${dir}/tmp" \
        "${REPO_ROOT}/scripts/package-dmg.sh" --no-build --bin "${dummy_bin}" --version "../escape" --out-dir "${dir}/bad1" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "path traversal version exit code"

    status=0
    CI=true OWO_MUX_TMPDIR="${dir}/tmp" \
        "${REPO_ROOT}/scripts/package-dmg.sh" --no-build --bin "${dummy_bin}" --version "--no-build" --out-dir "${dir}/bad2" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "leading-dash version exit code"

    status=0
    CI=true OWO_MUX_TMPDIR="${dir}/tmp" \
        "${REPO_ROOT}/scripts/package-dmg.sh" --no-build --bin "${dummy_bin}" --version "" --out-dir "${dir}/bad3" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "empty --version exit code"

    local not_a_dir="${dir}/existing-file"
    printf 'file' > "${not_a_dir}"
    status=0
    CI=true OWO_MUX_TMPDIR="${dir}/tmp" \
        "${REPO_ROOT}/scripts/package-dmg.sh" --no-build --bin "${dummy_bin}" --version "0.1.0" --out-dir "${not_a_dir}" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "1" "regular file --out-dir exit code"
}

make_dummy_app_bundle() {
    local app_path="$1"
    mkdir -p "${app_path}/Contents/MacOS"
    cp "${REPO_ROOT}/packaging/Info.plist" "${app_path}/Contents/Info.plist"
    cp /usr/bin/true "${app_path}/Contents/MacOS/owo-mux"
    chmod 0755 "${app_path}/Contents/MacOS/owo-mux"
}

test_zero_network_entitlements_lint() {
    local dir="$1"

    # Case 1: Real ad-hoc signed bundle with zero entitlements passes lint
    local clean_app="${dir}/Clean.app"
    make_dummy_app_bundle "${clean_app}"
    codesign --force --sign - "${clean_app}" >/dev/null 2>&1
    "${REPO_ROOT}/scripts/package-dmg.sh" --lint-entitlements "${clean_app}" >/dev/null

    # Case 2: Real bundle carrying com.apple.security.network.client is rejected
    local client_app="${dir}/NetClient.app"
    local client_ent="${dir}/net-client.entitlements"
    make_dummy_app_bundle "${client_app}"
    cat > "${client_ent}" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.security.network.client</key>
	<true/>
</dict>
</plist>
EOF
    codesign --force --sign - --entitlements "${client_ent}" "${client_app}" >/dev/null 2>&1
    local status=0 err_file="${dir}/client.err"
    "${REPO_ROOT}/scripts/package-dmg.sh" --lint-entitlements "${client_app}" >/dev/null 2>"${err_file}" || status=$?
    assert_eq "${status}" "1" "network.client bundle exit code"
    assert_contains "$(cat "${err_file}")" "com.apple.security.network.client" "network.client error message"

    # Case 3: Real bundle carrying com.apple.security.network.server is rejected
    local server_app="${dir}/NetServer.app"
    local server_ent="${dir}/net-server.entitlements"
    make_dummy_app_bundle "${server_app}"
    cat > "${server_ent}" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.security.network.server</key>
	<true/>
</dict>
</plist>
EOF
    codesign --force --sign - --entitlements "${server_ent}" "${server_app}" >/dev/null 2>&1
    status=0
    local server_err="${dir}/server.err"
    "${REPO_ROOT}/scripts/package-dmg.sh" --lint-entitlements "${server_app}" >/dev/null 2>"${server_err}" || status=$?
    assert_eq "${status}" "1" "network.server bundle exit code"
    assert_contains "$(cat "${server_err}")" "com.apple.security.network.server" "network.server error message"

    # Case 4: Missing bundle path fails closed
    status=0
    "${REPO_ROOT}/scripts/package-dmg.sh" --lint-entitlements "${dir}/DoesNotExist.app" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "1" "missing bundle path exit code"

    # Case 5: End-to-end package-dmg.sh fails closed when codesign -d reports network.client
    local dummy_bin="${dir}/owo-mux"
    local mock_bin="${dir}/mock-bin"
    mkdir -p "${mock_bin}"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"
    cat > "${mock_bin}/codesign" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "-d" ]]; then
    if [[ "${MOCK_CODESIGN_DUMP_FAIL:-0}" == "1" ]]; then
        echo "codesign: mock dump failure" >&2
        exit 1
    fi
    cat <<'XML'
<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>com.apple.security.network.client</key><true/></dict></plist>
XML
    exit 0
fi
exit 0
EOF
    chmod 0755 "${mock_bin}/codesign"

    status=0
    local e2e_err="${dir}/e2e-net.err"
    CI=true \
    OWO_MUX_TMPDIR="${dir}/tmp-e2e1" \
    OWO_MUX_CODESIGN_BIN="${mock_bin}/codesign" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.4" \
            --out-dir "${dir}/out-e2e1" >/dev/null 2>"${e2e_err}" || status=$?
    assert_eq "${status}" "1" "e2e package-dmg network.client exit code"
    assert_contains "$(cat "${e2e_err}")" "com.apple.security.network.client" "e2e network.client error message"
    if [[ -e "${dir}/out-e2e1/OwO-Mux-0.2.4-arm64.dmg" ]]; then
        echo "  expected no DMG published when entitlements lint fails" >&2
        return 1
    fi

    # Case 6: End-to-end package-dmg.sh fails closed when codesign -d exits non-zero
    status=0
    local dump_err="${dir}/e2e-dump-fail.err"
    CI=true \
    MOCK_CODESIGN_DUMP_FAIL="1" \
    OWO_MUX_TMPDIR="${dir}/tmp-e2e2" \
    OWO_MUX_CODESIGN_BIN="${mock_bin}/codesign" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.5" \
            --out-dir "${dir}/out-e2e2" >/dev/null 2>"${dump_err}" || status=$?
    assert_eq "${status}" "1" "e2e codesign dump failure exit code"
    assert_contains "$(cat "${dump_err}")" "mock dump failure" "e2e codesign dump failure surfaces stderr"
    if [[ -e "${dir}/out-e2e2/OwO-Mux-0.2.5-arm64.dmg" ]]; then
        echo "  expected no DMG published when codesign dump fails" >&2
        return 1
    fi
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="$2"
    workdir="$3"
    "${test_name}" "${workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/owo-mux-pkg-tests.XXXXXX")"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_test test_gitignore_ignores_dist
run_test test_bash_syntax_packaging_scripts
run_test test_info_plist_valid_and_required_keys
run_test test_component_manifest_valid_and_schema_compliant
run_test test_icon_swift_generates_iconset_backgrounds_and_logo
run_test test_docs_logo_committed_and_readme_references_it
run_test test_package_dmg_ad_hoc_no_build_produces_valid_app_dmg_and_checksums
run_test test_package_dmg_require_signing_fails_closed
run_test test_package_dmg_signed_mode_invokes_codesign_notary_stapler_spctl
run_test test_package_dmg_default_build_and_cli_validation
run_test test_zero_network_entitlements_lint

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
    exit 1
fi
