#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNINSTALL_SCRIPT="${REPO_ROOT}/scripts/uninstall.sh"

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

run_test() {
    local name="$1"
    local workdir="${TEST_ROOT}/${name}"
    mkdir -p "${workdir}"
    if /bin/bash "${BASH_SOURCE[0]}" --run-single "${name}" "${workdir}"; then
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

assert_exists() {
    local path="$1"
    if [[ ! -e "${path}" && ! -L "${path}" ]]; then
        printf '  expected path to exist: %s\n' "${path}" >&2
        return 1
    fi
}

assert_not_exists() {
    local path="$1"
    if [[ -e "${path}" || -L "${path}" ]]; then
        printf '  expected path to be removed: %s\n' "${path}" >&2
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

setup_sandbox() {
    local dir="$1"
    local fake_home="${dir}/home"
    local fake_apps="${dir}/Applications"
    local fake_brew_bin="${dir}/homebrew-bin"
    local fake_usr_local_bin="${dir}/usr-local-bin"
    local fake_darwin_tmp="${dir}/darwin-tmp"
    local mock_bin="${dir}/mock-bin"
    local calls_log="${dir}/calls.log"

    mkdir -p \
        "${fake_home}/Library/Application Support/owo/mux" \
        "${fake_home}/Library/Application Support/owo/speak" \
        "${fake_home}/Library/Application Support/owo-mux" \
        "${fake_home}/Library/Caches/owo-mux/screenshots" \
        "${fake_home}/Library/Caches/dev.constdecimalserrno.owo-mux" \
        "${fake_home}/Library/LaunchAgents" \
        "${fake_home}/Library/Preferences" \
        "${fake_home}/Library/Saved Application State/dev.constdecimalserrno.owo-mux.savedState" \
        "${fake_home}/.config/owo" \
        "${fake_home}/.local/bin" \
        "${fake_home}/.cargo/bin" \
        "${fake_apps}/OwO Mux.app/Contents/MacOS" \
        "${fake_brew_bin}" \
        "${fake_usr_local_bin}" \
        "${fake_darwin_tmp}/owo-ssh" \
        "${mock_bin}"

    : > "${calls_log}"

    # Populate Tier-1 runtime artifacts
    printf '#!/bin/sh\nexit 0\n' > "${fake_apps}/OwO Mux.app/Contents/MacOS/owo-mux"
    chmod 0755 "${fake_apps}/OwO Mux.app/Contents/MacOS/owo-mux"
    ln -s "${fake_apps}/OwO Mux.app/Contents/MacOS/owo-mux" "${fake_brew_bin}/owo-mux"
    ln -s "${fake_apps}/OwO Mux.app/Contents/MacOS/owo-mux" "${fake_home}/.local/bin/owo-mux"
    ln -s "${fake_apps}/OwO Mux.app/Contents/MacOS/owo-mux" "${fake_home}/.cargo/bin/owo-mux"
    printf 'plist' > "${fake_home}/Library/LaunchAgents/dev.constdecimalserrno.owo-mux.tmux-aqua.plist"
    printf 'sock' > "${fake_home}/Library/Application Support/owo/mux/control.sock"
    printf 'legacy-sock' > "${fake_home}/Library/Application Support/owo-mux/control.sock"
    printf 'marker' > "${fake_home}/Library/Application Support/owo/mux/lid-sleep-disabled.marker"
    printf 'ssh-sock' > "${fake_darwin_tmp}/owo-ssh/s-demo.sock"
    printf 'shot' > "${fake_home}/Library/Caches/owo-mux/screenshots/shot.png"
    printf 'cache' > "${fake_home}/Library/Caches/dev.constdecimalserrno.owo-mux/data"

    # Populate Tier-2 user data & config
    printf '{"theme":"dark"}\n' > "${fake_home}/Library/Application Support/owo/mux/settings.json"
    printf '{"sessions":[]}\n' > "${fake_home}/Library/Application Support/owo-mux/sessions.json"
    printf '[ui]\n' > "${fake_home}/.config/owo/mux.toml"
    printf 'prefs' > "${fake_home}/Library/Preferences/dev.constdecimalserrno.owo-mux.plist"
    printf 'state' > "${fake_home}/Library/Saved Application State/dev.constdecimalserrno.owo-mux.savedState/window.plist"

    # Populate sibling OwO product files that MUST survive even --purge-data
    printf 'vault' > "${fake_home}/Library/Application Support/owo/speak/vault.owoe"
    printf '[global]\n' > "${fake_home}/.config/owo/owo.toml"
    printf 'default = "off"\n' > "${fake_home}/.config/owo/mcp-policy.toml"

    # Mock macOS system tools so tests never touch host Keychain, launchd, TCC, or running apps
    cat > "${mock_bin}/pgrep" <<EOF
#!/bin/sh
printf 'pgrep %s\n' "\$*" >> "${calls_log}"
if [ "\${MOCK_PGREP_RUNNING:-0}" = "1" ]; then
    printf '99999\n'
    exit 0
fi
exit 1
EOF
    cat > "${mock_bin}/pkill" <<EOF
#!/bin/sh
printf 'pkill %s\n' "\$*" >> "${calls_log}"
exit 0
EOF
    cat > "${mock_bin}/osascript" <<EOF
#!/bin/sh
printf 'osascript %s\n' "\$*" >> "${calls_log}"
exit 0
EOF
    cat > "${mock_bin}/launchctl" <<EOF
#!/bin/sh
printf 'launchctl %s\n' "\$*" >> "${calls_log}"
exit 0
EOF
    cat > "${mock_bin}/security" <<EOF
#!/bin/sh
printf 'security %s\n' "\$*" >> "${calls_log}"
count_file="${dir}/keychain-count"
if [ -f "\${count_file}" ]; then
    remaining=\$(cat "\${count_file}")
    if [ "\${remaining}" -gt 0 ]; then
        printf '%d\n' \$((remaining - 1)) > "\${count_file}"
        exit 0
    fi
fi
exit 44
EOF
    cat > "${mock_bin}/tccutil" <<EOF
#!/bin/sh
printf 'tccutil %s\n' "\$*" >> "${calls_log}"
exit 0
EOF
    chmod 0755 \
        "${mock_bin}/pgrep" \
        "${mock_bin}/pkill" \
        "${mock_bin}/osascript" \
        "${mock_bin}/launchctl" \
        "${mock_bin}/security" \
        "${mock_bin}/tccutil"
}

run_in_sandbox() {
    local dir="$1"
    shift
    env \
        HOME="${dir}/home" \
        DARWIN_USER_TEMP_DIR="${dir}/darwin-tmp" \
        OWO_MUX_APPLICATIONS_DIR="${dir}/Applications" \
        OWO_MUX_BREW_BIN_DIR="${dir}/homebrew-bin" \
        OWO_MUX_USR_LOCAL_BIN_DIR="${dir}/usr-local-bin" \
        PATH="${dir}/mock-bin:/usr/bin:/bin" \
        /bin/bash "${UNINSTALL_SCRIPT}" "$@"
}

test_syntax_and_security_hygiene() {
    assert_exists "${UNINSTALL_SCRIPT}"
    if [[ ! -x "${UNINSTALL_SCRIPT}" ]]; then
        echo "  scripts/uninstall.sh must be executable" >&2
        return 1
    fi

    /bin/bash -n "${UNINSTALL_SCRIPT}"
    /bin/bash -n "${BASH_SOURCE[0]}"

    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "${UNINSTALL_SCRIPT}" "${BASH_SOURCE[0]}"
    fi

    # Verify zero eval / sh -c / bash -c per policies/security.md §4
    if grep -nE '(^|[^A-Za-z0-9_])(eval|sh -c|bash -c)([^A-Za-z0-9_]|$)' "${UNINSTALL_SCRIPT}" | grep -v '^[0-9]*:[[:space:]]*#'; then
        echo "  scripts/uninstall.sh must not use eval, sh -c, or bash -c" >&2
        return 1
    fi
}

test_dry_run_tier1_prints_actions_without_modifying_system() {
    local dir="$1"
    setup_sandbox "${dir}"

    local out
    out="$(run_in_sandbox "${dir}" --dry-run)"

    assert_contains "${out}" "[dry-run]" "dry-run prefix"
    assert_contains "${out}" "OwO Mux.app" "mentions app bundle"
    assert_contains "${out}" "dev.constdecimalserrno.owo-mux.tmux-aqua" "mentions LaunchAgent"
    assert_contains "${out}" "control.sock" "mentions control.sock"
    assert_contains "${out}" "owo-ssh" "mentions owo-ssh"
    assert_not_contains "${out}" "security delete-generic-password" "tier-1 skips keychain"
    assert_not_contains "${out}" "mux.toml" "tier-1 skips mux.toml"
    assert_not_contains "${out}" "tccutil reset All" "tier-1 skips tccutil"

    # Nothing modified on disk and no mutating commands executed
    assert_exists "${dir}/Applications/OwO Mux.app"
    assert_exists "${dir}/homebrew-bin/owo-mux"
    assert_exists "${dir}/home/Library/Application Support/owo/mux/control.sock"
    assert_exists "${dir}/darwin-tmp/owo-ssh/s-demo.sock"
    assert_exists "${dir}/home/Library/Application Support/owo/mux/settings.json"
    assert_exists "${dir}/home/.config/owo/mux.toml"
    assert_eq "$(cat "${dir}/calls.log")" "" "dry-run executes zero system commands"
}

test_dry_run_tier2_prints_crypto_shred_order_without_modifying_system() {
    local dir="$1"
    setup_sandbox "${dir}"

    local out
    out="$(run_in_sandbox "${dir}" --purge-data --dry-run)"

    assert_contains "${out}" "security delete-generic-password" "tier-2 includes keychain shred"
    assert_contains "${out}" "Library/Application Support/owo/mux" "tier-2 includes data dir"
    assert_contains "${out}" ".config/owo/mux.toml" "tier-2 includes mux.toml"
    assert_contains "${out}" "tccutil reset All dev.constdecimalserrno.owo-mux" "tier-2 includes tccutil"

    # Verify Keychain crypto-shred is listed BEFORE data dir removal
    local kc_line data_line tcc_line
    kc_line="$(printf '%s\n' "${out}" | awk '/security delete-generic-password/ { print NR; exit }')"
    data_line="$(printf '%s\n' "${out}" | awk '/remove directory: .*\/Library\/Application Support\/owo\/mux$/ { print NR; exit }')"
    tcc_line="$(printf '%s\n' "${out}" | awk '/tccutil reset All dev\.constdecimalserrno\.owo-mux/ { print NR; exit }')"
    if [[ -z "${kc_line}" || -z "${data_line}" || -z "${tcc_line}" ]]; then
        printf '  missing expected tier-2 ordering lines (kc=%q data=%q tcc=%q)\n' "${kc_line}" "${data_line}" "${tcc_line}" >&2
        return 1
    fi
    if [[ "${kc_line}" -ge "${data_line}" || "${data_line}" -ge "${tcc_line}" ]]; then
        printf '  expected keychain (%s) < data (%s) < tccutil (%s)\n' "${kc_line}" "${data_line}" "${tcc_line}" >&2
        return 1
    fi

    # Nothing modified on disk
    assert_exists "${dir}/Applications/OwO Mux.app"
    assert_exists "${dir}/home/Library/Application Support/owo/mux/settings.json"
    assert_exists "${dir}/home/.config/owo/mux.toml"
    assert_eq "$(cat "${dir}/calls.log")" "" "dry-run executes zero system commands"
}

test_tier1_yes_removes_runtime_and_preserves_user_data() {
    local dir="$1"
    setup_sandbox "${dir}"

    MOCK_PGREP_RUNNING=1 run_in_sandbox "${dir}" --yes >/dev/null

    # Tier-1 items removed
    assert_not_exists "${dir}/Applications/OwO Mux.app"
    assert_not_exists "${dir}/homebrew-bin/owo-mux"
    assert_not_exists "${dir}/home/.local/bin/owo-mux"
    assert_not_exists "${dir}/home/.cargo/bin/owo-mux"
    assert_not_exists "${dir}/home/Library/LaunchAgents/dev.constdecimalserrno.owo-mux.tmux-aqua.plist"
    assert_not_exists "${dir}/home/Library/Application Support/owo/mux/control.sock"
    assert_not_exists "${dir}/home/Library/Application Support/owo-mux/control.sock"
    assert_not_exists "${dir}/home/Library/Application Support/owo/mux/lid-sleep-disabled.marker"
    assert_not_exists "${dir}/darwin-tmp/owo-ssh"

    # Sibling OwO products and shared config MUST remain untouched
    assert_exists "${dir}/home/Library/Application Support/owo/speak/vault.owoe"
    assert_exists "${dir}/home/.config/owo/owo.toml"
    assert_exists "${dir}/home/.config/owo/mcp-policy.toml"
    assert_not_exists "${dir}/home/Library/Caches/owo-mux"
    assert_not_exists "${dir}/home/Library/Caches/dev.constdecimalserrno.owo-mux"

    # Tier-2 user data & config preserved
    assert_exists "${dir}/home/Library/Application Support/owo/mux/settings.json"
    assert_exists "${dir}/home/Library/Application Support/owo-mux/sessions.json"
    assert_exists "${dir}/home/.config/owo/mux.toml"
    assert_exists "${dir}/home/Library/Preferences/dev.constdecimalserrno.owo-mux.plist"
    assert_exists "${dir}/home/Library/Saved Application State/dev.constdecimalserrno.owo-mux.savedState"

    local calls
    calls="$(cat "${dir}/calls.log")"
    assert_contains "${calls}" "launchctl bootout" "unloaded LaunchAgent"
    assert_not_contains "${calls}" "security delete-generic-password" "tier-1 did not touch Keychain"
    assert_not_contains "${calls}" "tccutil" "tier-1 did not reset TCC"
}

test_tier2_purge_data_yes_crypto_shreds_and_removes_all_data() {
    local dir="$1"
    setup_sandbox "${dir}"
    printf '2\n' > "${dir}/keychain-count"

    run_in_sandbox "${dir}" --purge-data --yes >/dev/null

    # Tier-1 + Tier-2 items all removed
    assert_not_exists "${dir}/Applications/OwO Mux.app"
    assert_not_exists "${dir}/home/Library/Application Support/owo/mux"
    assert_not_exists "${dir}/home/Library/Application Support/owo-mux"
    assert_not_exists "${dir}/home/.config/owo/mux.toml"
    assert_not_exists "${dir}/home/Library/Preferences/dev.constdecimalserrno.owo-mux.plist"
    assert_not_exists "${dir}/home/Library/Saved Application State/dev.constdecimalserrno.owo-mux.savedState"
    assert_not_exists "${dir}/darwin-tmp/owo-ssh"

    # Sibling OwO products and shared config MUST remain untouched
    assert_exists "${dir}/home/Library/Application Support/owo/speak/vault.owoe"
    assert_exists "${dir}/home/.config/owo/owo.toml"
    assert_exists "${dir}/home/.config/owo/mcp-policy.toml"

    local calls
    calls="$(cat "${dir}/calls.log")"
    assert_contains "${calls}" "security delete-generic-password -s dev.constdecimalserrno.owo-mux" "shredded Keychain"
    assert_contains "${calls}" "tccutil reset All dev.constdecimalserrno.owo-mux" "reset TCC grants"
    assert_eq "$(cat "${dir}/keychain-count")" "0" "drained all matching Keychain items"
}

test_non_interactive_without_yes_fails_closed() {
    local dir="$1"
    setup_sandbox "${dir}"

    local status=0
    local err_file="${dir}/err.txt"
    run_in_sandbox "${dir}" </dev/null >/dev/null 2>"${err_file}" || status=$?
    assert_eq "${status}" "1" "non-interactive without --yes exit code"
    assert_contains "$(cat "${err_file}")" "--yes" "prompts user to pass --yes"
    assert_exists "${dir}/Applications/OwO Mux.app"
}

test_symlink_and_path_traversal_safety() {
    local dir="$1"
    setup_sandbox "${dir}"

    # Case 1: Symlink planted at ~/Library/Application Support/owo/mux pointing to victim dir
    local victim_dir="${dir}/victim-dir"
    mkdir -p "${victim_dir}"
    printf 'precious' > "${victim_dir}/keep.txt"
    printf 'precious-sock' > "${victim_dir}/control.sock"
    rm -rf -- "${dir}/home/Library/Application Support/owo/mux"
    ln -s "${victim_dir}" "${dir}/home/Library/Application Support/owo/mux"

    # Case 2: Symlink planted at ~/.config/owo/mux.toml pointing to victim file
    local victim_file="${dir}/victim.txt"
    printf 'precious-config' > "${victim_file}"
    rm -f -- "${dir}/home/.config/owo/mux.toml"
    ln -s "${victim_file}" "${dir}/home/.config/owo/mux.toml"

    # Case 3: Symlink planted at $DARWIN_USER_TEMP_DIR/owo-ssh pointing to victim ssh dir
    local victim_ssh="${dir}/victim-ssh"
    mkdir -p "${victim_ssh}"
    printf 'precious-ssh' > "${victim_ssh}/key"
    rm -rf -- "${dir}/darwin-tmp/owo-ssh"
    ln -s "${victim_ssh}" "${dir}/darwin-tmp/owo-ssh"

    local status=0
    local err_file="${dir}/symlink.err"
    run_in_sandbox "${dir}" --purge-data --yes >/dev/null 2>"${err_file}" || status=$?
    assert_eq "${status}" "1" "symlink trap fails closed"
    assert_contains "$(cat "${err_file}")" "refusing" "logs symlink refusal"

    # Victim targets MUST remain untouched
    assert_exists "${victim_dir}/keep.txt"
    assert_exists "${victim_dir}/control.sock"
    assert_exists "${victim_file}"
    assert_exists "${victim_ssh}/key"

    # Case 4: Reject /tmp as DARWIN_USER_TEMP_DIR and reject .. path traversal in HOME
    setup_sandbox "${dir}/bad-env"
    status=0
    env \
        HOME="${dir}/bad-env/home" \
        DARWIN_USER_TEMP_DIR="/tmp" \
        OWO_MUX_APPLICATIONS_DIR="${dir}/bad-env/Applications" \
        OWO_MUX_BREW_BIN_DIR="${dir}/bad-env/homebrew-bin" \
        OWO_MUX_USR_LOCAL_BIN_DIR="${dir}/bad-env/usr-local-bin" \
        PATH="${dir}/bad-env/mock-bin:/usr/bin:/bin" \
        /bin/bash "${UNINSTALL_SCRIPT}" --dry-run >/dev/null 2>"${dir}/tmp-err.txt" || status=$?
    assert_eq "${status}" "1" "rejects /tmp DARWIN_USER_TEMP_DIR"

    status=0
    env \
        HOME="${dir}/bad-env/home/../home" \
        DARWIN_USER_TEMP_DIR="${dir}/bad-env/darwin-tmp" \
        OWO_MUX_APPLICATIONS_DIR="${dir}/bad-env/Applications" \
        OWO_MUX_BREW_BIN_DIR="${dir}/bad-env/homebrew-bin" \
        OWO_MUX_USR_LOCAL_BIN_DIR="${dir}/bad-env/usr-local-bin" \
        PATH="${dir}/bad-env/mock-bin:/usr/bin:/bin" \
        /bin/bash "${UNINSTALL_SCRIPT}" --dry-run >/dev/null 2>"${dir}/trav-err.txt" || status=$?
    assert_eq "${status}" "1" "rejects .. traversal in HOME"

    # Case 5: Unknown CLI flag exits 2
    status=0
    run_in_sandbox "${dir}/bad-env" --bogus-flag >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "unknown flag exit code"
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="$2"
    workdir="$3"
    "${test_name}" "${workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/owo-mux-uninstall-tests.XXXXXX")"
cleanup() {
    rm -rf -- "${TEST_ROOT}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_test test_syntax_and_security_hygiene
run_test test_dry_run_tier1_prints_actions_without_modifying_system
run_test test_dry_run_tier2_prints_crypto_shred_order_without_modifying_system
run_test test_tier1_yes_removes_runtime_and_preserves_user_data
run_test test_tier2_purge_data_yes_crypto_shreds_and_removes_all_data
run_test test_non_interactive_without_yes_fails_closed
run_test test_symlink_and_path_traversal_safety

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
    exit 1
fi
