#!/usr/bin/env bash
# Offline deterministic test suite for scripts/check-override-ratchet.py.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${REPO_ROOT}/scripts/check-override-ratchet.py"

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
TEST_INDEX=0

assert_eq() {
    local actual="$1"
    local expected="$2"
    local context="${3:-assertion}"
    if [[ "${actual}" != "${expected}" ]]; then
        printf '  %s: expected %q, got %q\n' "${context}" "${expected}" "${actual}" >&2
        return 1
    fi
}

assert_contains() {
    local haystack="$1"
    local needle="$2"
    local context="${3:-assert_contains}"
    if [[ "${haystack}" != *"${needle}"* ]]; then
        printf '  %s: expected output to contain %q\n  actual:\n%s\n' "${context}" "${needle}" "${haystack}" >&2
        return 1
    fi
}

make_fixture() {
    local root="$1"
    mkdir -p \
        "${root}/scripts" \
        "${root}/crates/owo-mux-app/src/panels" \
        "${root}/crates/owo-mux-app/tests"

    cat > "${root}/scripts/override-ceiling.json" <<'JSON'
{
  "max_objc_swizzle_calls": 2,
  "objc_swizzle_allowlist": [
    "crates/owo-mux-app/src/macos_capture.rs",
    "crates/owo-mux-app/src/macos_window.rs"
  ],
  "ghostty_backend_path": "crates/owo-mux-app/src/ghostty_backend.rs",
  "max_ghostty_backend_unsafe": 1,
  "cockpit_shell_paths": [
    "crates/owo-mux-app/src/cockpit_shell.rs",
    "crates/owo-mux-app/src/cockpit_shell/mod.rs"
  ],
  "max_cockpit_shell_total_loc": 10,
  "max_cockpit_shell_prod_loc": 4,
  "appkit_metal_hook_allowlist": [
    "crates/owo-mux-app/src/macos_capture.rs",
    "crates/owo-mux-app/src/macos_window.rs"
  ]
}
JSON

    cat > "${root}/crates/owo-mux-app/src/macos_capture.rs" <<'RS'
unsafe extern "C" {
    fn method_setImplementation(m: *mut u8, imp: *const u8) -> *const u8;
}
pub fn hook() {
    let _ = method_setImplementation(core::ptr::null_mut(), core::ptr::null());
    let _ = "RawWindowHandle::AppKit";
    let _ = objc_msgSend();
}
RS

    cat > "${root}/crates/owo-mux-app/src/macos_window.rs" <<'RS'
pub fn install() {
    let _ = class_addMethod(core::ptr::null_mut());
    let _: Option<&NSWindow> = None;
}
RS

    cat > "${root}/crates/owo-mux-app/src/ghostty_backend.rs" <<'RS'
pub fn read_row() {
    unsafe {
        let _ = 1;
    }
}
RS

    cat > "${root}/crates/owo-mux-app/src/cockpit_shell.rs" <<'RS'
pub fn a() {}
pub fn b() {}
pub fn c() {}
pub fn d() {}
#[cfg(test)]
mod tests {
    #[test]
    fn t() {}
}
RS
}

run_checker() {
    local root="$1"
    local out_file="$2"
    set +e
    python3 "${SCRIPT}" --repo-root "${root}" --config "${root}/scripts/override-ceiling.json" >"${out_file}" 2>&1
    local rc=$?
    set -e
    return "${rc}"
}

test_pass_baseline() {
    local workdir="$1"
    make_fixture "${workdir}"
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "0" "exit code"
    assert_contains "$(cat "${out_file}")" "override-ratchet ok:" "stdout"
}

test_pass_real_repo() {
    local workdir="$1"
    local out_file="${workdir}/out.txt"
    local rc=0
    set +e
    python3 "${SCRIPT}" >"${out_file}" 2>&1
    rc=$?
    set -e
    assert_eq "${rc}" "0" "real repo exit code"
    assert_contains "$(cat "${out_file}")" "override-ratchet ok:" "real repo stdout"
}

test_breach_swizzle_ceiling() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat >> "${workdir}/crates/owo-mux-app/src/macos_capture.rs" <<'RS'
pub fn extra_hook() {
    let _ = method_setImplementation(core::ptr::null_mut(), core::ptr::null());
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "objc-swizzle ceiling breach" "stderr"
}

test_breach_swizzle_allowlist() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/rogue.rs" <<'RS'
pub fn rogue() {
    let _ = class_replaceMethod(core::ptr::null_mut());
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "objc-swizzle allowlist breach: crates/owo-mux-app/src/rogue.rs:2" "stderr"
}

test_breach_ghostty_unsafe() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat >> "${workdir}/crates/owo-mux-app/src/ghostty_backend.rs" <<'RS'
pub fn second() {
    unsafe { let _ = 2; }
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "ghostty-unsafe ceiling breach" "stderr"
}

test_breach_cockpit_total_loc() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat >> "${workdir}/crates/owo-mux-app/src/cockpit_shell.rs" <<'RS'
// line 10
// line 11
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "cockpit-shell total LOC breach" "stderr"
}

test_breach_cockpit_prod_loc() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/cockpit_shell.rs" <<'RS'
pub fn a() {}
pub fn b() {}
pub fn c() {}
pub fn d() {}
pub fn e() {}
#[cfg(test)]
mod tests {
    #[test]
    fn t() {}
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "cockpit-shell prod LOC breach" "stderr"
}

test_breach_appkit_metal_allowlist() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/rogue_appkit.rs" <<'RS'
pub fn bad_hook() {
    let _: Option<&CAMetalLayer> = None;
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "appkit-metal allowlist breach: crates/owo-mux-app/src/rogue_appkit.rs:2 uses [CAMetalLayer]" "stderr"
}

test_non_false_positive_comments_and_strings() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/control_socket.rs" <<'RS'
//! Module doc mentioning `NSWindow`, `NSView`, `CAMetalLayer`, and `method_setImplementation(`.

/// Doc comment: `RawWindowHandle::AppKit` and `objc_msgSend` and `unsafe`.
/* Block comment with /* nested */ NSWindow and method_exchangeImplementations( */
pub fn errors() -> &'static str {
    let _esc_sq = ['\'', '"'];
    let _esc_bsq = [b'\'', b'"'];
    let _quote = '"';
    let _bquote = b'"';
    let _raw = r#"NSWindow CAMetalLayer method_setImplementation( unsafe"#;
    let _cstr = c"CAMetalLayer";
    let _bstr = b"NSView";
    // Line comment: class_addMethod( MTLDevice
    "macos_capture: CAMetalLayer missing"
}
RS
    cat >> "${workdir}/crates/owo-mux-app/src/ghostty_backend.rs" <<'RS'
/// Doc comment mentioning `unsafe` should not count.
pub fn msg() -> &'static str { "unsafe block in string" }
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "0" "exit code"
    assert_contains "$(cat "${out_file}")" "override-ratchet ok:" "stdout"
}

test_escaped_quote_char_literal_does_not_mask_breach() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/escaped_char.rs" <<'RS'
pub fn f() {
    let _ = ['\'', '"'];
    let _: Option<&NSWindow> = None;
}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "appkit-metal allowlist breach: crates/owo-mux-app/src/escaped_char.rs:3 uses [NSWindow]" "stderr"
}

test_cockpit_shell_mod_rs_support() {
    local workdir="$1"
    make_fixture "${workdir}"
    mkdir -p "${workdir}/crates/owo-mux-app/src/cockpit_shell"
    mv "${workdir}/crates/owo-mux-app/src/cockpit_shell.rs" \
        "${workdir}/crates/owo-mux-app/src/cockpit_shell/mod.rs"
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "0" "exit code"
    assert_contains "$(cat "${out_file}")" "[crates/owo-mux-app/src/cockpit_shell/mod.rs]" "stdout"
}

test_cockpit_shell_mod_rs_external_tests_does_not_bypass_prod_loc() {
    local workdir="$1"
    make_fixture "${workdir}"
    rm "${workdir}/crates/owo-mux-app/src/cockpit_shell.rs"
    mkdir -p "${workdir}/crates/owo-mux-app/src/cockpit_shell"
    cat > "${workdir}/crates/owo-mux-app/src/cockpit_shell/mod.rs" <<'RS'
#![allow(dead_code)]
#[cfg(test)]
mod tests;
pub fn a() {}
pub fn b() {}
pub fn c() {}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "1" "exit code"
    assert_contains "$(cat "${out_file}")" "cockpit-shell prod LOC breach" "stderr"
}

test_ratchet_down_hints() {
    local workdir="$1"
    make_fixture "${workdir}"
    cat > "${workdir}/crates/owo-mux-app/src/macos_window.rs" <<'RS'
pub fn clean() {}
RS
    cat > "${workdir}/crates/owo-mux-app/src/ghostty_backend.rs" <<'RS'
pub fn safe_row() {}
RS
    local out_file="${workdir}/out.txt"
    local rc=0
    run_checker "${workdir}" "${out_file}" || rc=$?
    assert_eq "${rc}" "0" "exit code"
    local out
    out="$(cat "${out_file}")"
    assert_contains "${out}" "ratchet-down hint: lower max_objc_swizzle_calls from 2 to 1" "swizzle hint"
    assert_contains "${out}" "ratchet-down hint: remove \`crates/owo-mux-app/src/macos_window.rs\` from objc_swizzle_allowlist" "swizzle allowlist hint"
    assert_contains "${out}" "ratchet-down hint: lower max_ghostty_backend_unsafe from 1 to 0" "ghostty hint"
    assert_contains "${out}" "ratchet-down hint: remove \`crates/owo-mux-app/src/macos_window.rs\` from appkit_metal_hook_allowlist" "appkit allowlist hint"
}

run_test() {
    local name="$1"
    TEST_INDEX=$((TEST_INDEX + 1))
    local workdir="${TEST_ROOT}/t${TEST_INDEX}"
    mkdir -p "${workdir}"
    if "test_${name}" "${workdir}"; then
        printf 'PASS %s\n' "${name}"
        PASS_COUNT=$((PASS_COUNT + 1))
    else
        printf 'FAIL %s\n' "${name}" >&2
        FAIL_COUNT=$((FAIL_COUNT + 1))
    fi
}

TEST_ROOT="$(mktemp -d "${TMP_BASE}/test-override-ratchet.XXXXXX")"
trap 'rm -rf "${TEST_ROOT}"' EXIT

run_test pass_baseline
run_test pass_real_repo
run_test breach_swizzle_ceiling
run_test breach_swizzle_allowlist
run_test breach_ghostty_unsafe
run_test breach_cockpit_total_loc
run_test breach_cockpit_prod_loc
run_test breach_appkit_metal_allowlist
run_test non_false_positive_comments_and_strings
run_test escaped_quote_char_literal_does_not_mask_breach
run_test cockpit_shell_mod_rs_support
run_test cockpit_shell_mod_rs_external_tests_does_not_bypass_prod_loc
run_test ratchet_down_hints

printf '\noverride-ratchet tests: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
[[ "${FAIL_COUNT}" -eq 0 ]]
