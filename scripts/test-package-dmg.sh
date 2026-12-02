#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -n "${CODE_BUDDY_TEST_TMP_ROOT:-}" ]]; then
    TMP_BASE="${CODE_BUDDY_TEST_TMP_ROOT}"
elif [[ -d "/Volumes/Tabletop/.tmp" ]]; then
    TMP_BASE="/Volumes/Tabletop/.tmp"
elif [[ -n "${TMPDIR:-}" ]]; then
    TMP_BASE="${TMPDIR}"
else
    echo "error: no temp root available (set CODE_BUDDY_TEST_TMP_ROOT or mount /Volumes/Tabletop)" >&2
    exit 1
fi
mkdir -p "${TMP_BASE}"

PASS_COUNT=0
FAIL_COUNT=0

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

png_dimensions() {
    local file="$1"
    local width height
    width="$(sips -g pixelWidth "${file}" | awk '/pixelWidth:/ {print $2}')"
    height="$(sips -g pixelHeight "${file}" | awk '/pixelHeight:/ {print $2}')"
    printf '%sx%s' "${width}" "${height}"
}

plist_value() {
    local file="$1"
    local key="$2"
    /usr/libexec/PlistBuddy -c "Print :${key}" "${file}"
}

test_gitignore_ignores_dist() {
    git -C "${REPO_ROOT}" check-ignore -q dist/CodeBuddy-0.1.0-arm64.dmg
    git -C "${REPO_ROOT}" check-ignore -q play-kit/code-buddy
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
    plutil -lint "${plist}" >/dev/null
    assert_eq "$(plist_value "${plist}" CFBundleIdentifier)" "dev.constdecimalserrno.code-buddy" "CFBundleIdentifier"
    assert_eq "$(plist_value "${plist}" CFBundleName)" "Code Buddy" "CFBundleName"
    assert_eq "$(plist_value "${plist}" CFBundleDisplayName)" "Code Buddy" "CFBundleDisplayName"
    assert_eq "$(plist_value "${plist}" CFBundleExecutable)" "code-buddy" "CFBundleExecutable"
    assert_eq "$(plist_value "${plist}" CFBundleIconFile)" "AppIcon" "CFBundleIconFile"
    assert_eq "$(plist_value "${plist}" CFBundlePackageType)" "APPL" "CFBundlePackageType"
    assert_eq "$(plist_value "${plist}" LSMinimumSystemVersion)" "13.0" "LSMinimumSystemVersion"
    assert_eq "$(plist_value "${plist}" NSHighResolutionCapable)" "true" "NSHighResolutionCapable"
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
    done

    assert_file_exists "${logo_path}"
    assert_eq "$(png_dimensions "${logo_path}")" "512x512" "logo.png dimensions"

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
    if [[ "${bad_status}" -eq 0 ]]; then
        echo "  expected icon.swift to reject unknown flag" >&2
        return 1
    fi
}

test_docs_logo_committed_and_readme_references_it() {
    assert_file_exists "${REPO_ROOT}/docs/logo.png"
    assert_eq "$(png_dimensions "${REPO_ROOT}/docs/logo.png")" "512x512" "docs/logo.png dimensions"
    if ! grep -q "docs/logo.png" "${REPO_ROOT}/README.md"; then
        echo "  README.md does not reference docs/logo.png" >&2
        return 1
    fi
}

test_package_dmg_ad_hoc_no_build_produces_valid_app_dmg_and_checksums() {
    local dir="$1"
    local dummy_bin="${dir}/code-buddy"
    local out_dir="${dir}/out"
    local mnt_dir="${dir}/mnt"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp" \
    CODE_BUDDY_SIGN_IDENTITY="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.3" \
            --out-dir "${out_dir}" >/dev/null

    local app="${out_dir}/Code Buddy.app"
    local dmg="${out_dir}/CodeBuddy-0.2.3-arm64.dmg"
    local sums="${out_dir}/SHA256SUMS.txt"

    assert_file_exists "${app}/Contents/Info.plist"
    assert_file_exists "${app}/Contents/Resources/AppIcon.icns"
    assert_file_exists "${app}/Contents/MacOS/code-buddy"
    assert_file_exists "${dmg}"
    assert_file_exists "${sums}"

    plutil -lint "${app}/Contents/Info.plist" >/dev/null
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleIdentifier)" "dev.constdecimalserrno.code-buddy" "bundle id"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleShortVersionString)" "0.2.3" "short version"
    assert_eq "$(plist_value "${app}/Contents/Info.plist" CFBundleVersion)" "0.2.3" "bundle version"

    local icns_magic
    icns_magic="$(head -c 4 "${app}/Contents/Resources/AppIcon.icns")"
    assert_eq "${icns_magic}" "icns" "AppIcon.icns magic header"

    codesign --verify --deep --strict "${app}"

    (cd "${out_dir}" && shasum -a 256 -c SHA256SUMS.txt >/dev/null)

    local mounted_vol=""
    cleanup_mount() {
        if [[ -n "${mounted_vol}" ]] && mount | grep -Fq "on ${mounted_vol} "; then
            hdiutil detach -quiet "${mounted_vol}" || hdiutil detach -quiet -force "${mounted_vol}" || true
        fi
    }
    trap cleanup_mount EXIT

    local attach_out
    attach_out="$(hdiutil attach -readonly -nobrowse -noverify -noautoopen "${dmg}")"
    mounted_vol="$(printf '%s\n' "${attach_out}" | awk 'index($0, "/Volumes/") { print substr($0, index($0, "/Volumes/")); exit }')"
    if [[ -z "${mounted_vol}" || ! -d "${mounted_vol}" ]]; then
        echo "  failed to mount produced DMG" >&2
        return 1
    fi
    assert_file_exists "${mounted_vol}/Code Buddy.app/Contents/MacOS/code-buddy"
    assert_file_exists "${mounted_vol}/Code Buddy.app/Contents/Resources/AppIcon.icns"
    assert_file_exists "${mounted_vol}/.background/background.tiff"
    assert_file_exists "${mounted_vol}/.VolumeIcon.icns"
    if [[ ! -L "${mounted_vol}/Applications" ]]; then
        echo "  expected Applications symlink inside mounted DMG" >&2
        return 1
    fi
    assert_eq "$(readlink "${mounted_vol}/Applications")" "/Applications" "Applications symlink target"

    hdiutil detach -quiet "${mounted_vol}"
    mounted_vol=""
    trap - EXIT
}

test_package_dmg_require_signing_fails_closed() {
    local dir="$1"
    local dummy_bin="${dir}/code-buddy"
    local out_dir="${dir}/out"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    local err_file="${dir}/err1.txt"
    local status=0
    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp" \
    CODE_BUDDY_SIGN_IDENTITY="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "0.2.3" \
            --out-dir "${out_dir}" \
            --require-signing > /dev/null 2>"${err_file}" || status=$?

    if [[ "${status}" -eq 0 ]]; then
        echo "  expected --require-signing without CODE_BUDDY_SIGN_IDENTITY to fail" >&2
        return 1
    fi
    assert_contains "$(cat "${err_file}")" "CODE_BUDDY_SIGN_IDENTITY" "missing identity error"
    if [[ -e "${out_dir}/CodeBuddy-0.2.3-arm64.dmg" ]]; then
        echo "  expected no DMG written on preflight failure" >&2
        return 1
    fi

    local err_file2="${dir}/err2.txt"
    status=0
    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp" \
    CODE_BUDDY_SIGN_IDENTITY="Developer ID Application: Example (TEAMID)" \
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

    if [[ "${status}" -eq 0 ]]; then
        echo "  expected --require-signing without notary creds to fail" >&2
        return 1
    fi
    assert_contains "$(cat "${err_file2}")" "APPLE_NOTARY_" "missing notary creds error"
}

test_package_dmg_signed_mode_invokes_codesign_notary_stapler_spctl() {
    local dir="$1"
    local dummy_bin="${dir}/code-buddy"
    local mock_bin="${dir}/mock-bin"
    local fake_key="${dir}/AuthKey_TEST.p8"
    local log_file="${dir}/calls.log"
    mkdir -p "${mock_bin}"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"
    printf 'fake-key' > "${fake_key}"

    cat > "${mock_bin}/codesign" <<EOF
#!/usr/bin/env bash
printf 'codesign %s\n' "\$*" >> "${log_file}"
exit 0
EOF
    cat > "${mock_bin}/xcrun" <<EOF
#!/usr/bin/env bash
printf 'xcrun %s\n' "\$*" >> "${log_file}"
exit 0
EOF
    cat > "${mock_bin}/spctl" <<EOF
#!/usr/bin/env bash
printf 'spctl %s\n' "\$*" >> "${log_file}"
exit 0
EOF
    chmod 0755 "${mock_bin}/codesign" "${mock_bin}/xcrun" "${mock_bin}/spctl"

    # Case 1: App Store Connect API key env vars
    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp1" \
    CODE_BUDDY_CODESIGN_BIN="${mock_bin}/codesign" \
    CODE_BUDDY_XCRUN_BIN="${mock_bin}/xcrun" \
    CODE_BUDDY_SPCTL_BIN="${mock_bin}/spctl" \
    CODE_BUDDY_SIGN_IDENTITY="Developer ID Application: Test (TEAM123)" \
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

    local calls
    calls="$(cat "${log_file}")"
    assert_contains "${calls}" "codesign --force --deep --options runtime --timestamp --sign Developer ID Application: Test (TEAM123)" "sign app"
    assert_contains "${calls}" "codesign --force --timestamp --sign Developer ID Application: Test (TEAM123)" "sign dmg"
    assert_contains "${calls}" "xcrun notarytool submit" "notarytool submit"
    assert_contains "${calls}" "--key ${fake_key} --key-id KEY123 --issuer ISSUER123 --wait" "notarytool API key flags"
    assert_contains "${calls}" "xcrun stapler staple" "stapler staple"
    assert_contains "${calls}" "codesign --verify --deep --strict" "codesign verify"
    assert_contains "${calls}" "spctl --assess --type execute" "spctl app assess"
    assert_contains "${calls}" "spctl --assess --type open" "spctl dmg assess"
    assert_file_exists "${dir}/out1/CodeBuddy-1.0.0-arm64.dmg"
    (cd "${dir}/out1" && shasum -a 256 -c SHA256SUMS.txt >/dev/null)

    # Case 2: Keychain profile auth
    : > "${log_file}"
    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp2" \
    CODE_BUDDY_CODESIGN_BIN="${mock_bin}/codesign" \
    CODE_BUDDY_XCRUN_BIN="${mock_bin}/xcrun" \
    CODE_BUDDY_SPCTL_BIN="${mock_bin}/spctl" \
    CODE_BUDDY_SIGN_IDENTITY="Developer ID Application: Test (TEAM123)" \
    APPLE_NOTARY_KEYCHAIN_PROFILE="code-buddy-notary" \
    APPLE_NOTARY_KEY_PATH="" \
    APPLE_NOTARY_KEY_ID="" \
    APPLE_NOTARY_ISSUER_ID="" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "1.0.1" \
            --out-dir "${dir}/out2" \
            --require-signing >/dev/null

    calls="$(cat "${log_file}")"
    assert_contains "${calls}" "--keychain-profile code-buddy-notary --wait" "notarytool keychain profile"
}

test_package_dmg_rejects_invalid_version() {
    local dir="$1"
    local dummy_bin="${dir}/code-buddy"
    cp /usr/bin/true "${dummy_bin}"
    chmod 0755 "${dummy_bin}"

    local status=0
    CI=true \
    CODE_BUDDY_TMPDIR="${dir}/tmp" \
        "${REPO_ROOT}/scripts/package-dmg.sh" \
            --no-build \
            --bin "${dummy_bin}" \
            --version "../escape" \
            --out-dir "${dir}/out" >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "invalid version exit code"
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="$2"
    workdir="$3"
    "${test_name}" "${workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/code-buddy-pkg-tests.XXXXXX")"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT INT TERM

run_test test_gitignore_ignores_dist
run_test test_bash_syntax_packaging_scripts
run_test test_info_plist_valid_and_required_keys
run_test test_icon_swift_generates_iconset_backgrounds_and_logo
run_test test_docs_logo_committed_and_readme_references_it
run_test test_package_dmg_ad_hoc_no_build_produces_valid_app_dmg_and_checksums
run_test test_package_dmg_require_signing_fails_closed
run_test test_package_dmg_signed_mode_invokes_codesign_notary_stapler_spctl
run_test test_package_dmg_rejects_invalid_version

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
    exit 1
fi
