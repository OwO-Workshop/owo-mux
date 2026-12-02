#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -n "${CODE_BUDDY_TEST_TMP_ROOT:-}" ]]; then
    TMP_BASE="${CODE_BUDDY_TEST_TMP_ROOT}"
elif [[ -d "/Volumes/Tabletop" ]]; then
    TMP_BASE="/Volumes/Tabletop/.tmp"
elif [[ -n "${RUNNER_TEMP:-}" ]]; then
    TMP_BASE="${RUNNER_TEMP}"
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

assert_not_contains() {
    local haystack="$1"
    local needle="$2"
    local context="${3:-not_contains}"
    if [[ "${haystack}" == *"${needle}"* ]]; then
        printf '  %s: did not expect output to contain %q\n' "${context}" "${needle}" >&2
        return 1
    fi
}

test_release_workflow_yaml_and_contract() {
    local dir="$1"
    local wf="${REPO_ROOT}/.github/workflows/release-dmg.yml"
    assert_file_exists "${wf}"

    local json_file="${dir}/workflow.json"
    ruby -ryaml -rjson -e '
        data = YAML.safe_load(File.read(ARGV[0]), aliases: true)
        File.write(ARGV[1], JSON.generate(data))
    ' "${wf}" "${json_file}"

    python3 - "${json_file}" "${wf}" <<'PY'
import json
import pathlib
import re
import sys

wf_json = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
wf_raw = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")

# Ruby YAML 1.1 parses unquoted `on:` as boolean key `true`.
on_block = wf_json.get("on") or wf_json.get("true")
assert isinstance(on_block, dict), f"missing top-level 'on' mapping: keys={list(wf_json.keys())}"

push_tags = ((on_block.get("push") or {}).get("tags")) or []
assert "v*" in push_tags, f"expected push.tags to contain 'v*', got {push_tags}"

dispatch = on_block.get("workflow_dispatch") or {}
inputs = dispatch.get("inputs") or {}
assert "version" in inputs, f"missing workflow_dispatch input 'version': {inputs}"
assert "allow_adhoc" in inputs, f"missing workflow_dispatch input 'allow_adhoc': {inputs}"
assert inputs["allow_adhoc"].get("type") == "boolean", f"allow_adhoc must be boolean: {inputs['allow_adhoc']}"
assert inputs["allow_adhoc"].get("default") is False, f"allow_adhoc default must be false: {inputs['allow_adhoc']}"

jobs = wf_json.get("jobs") or {}
assert jobs, "workflow must define at least one job"

top_perms = wf_json.get("permissions") or {}
release_job = None
for job_id, job in jobs.items():
    if job.get("runs-on") == "macos-15":
        release_job = job
        break
assert release_job is not None, f"expected a job running on macos-15; jobs={list(jobs.keys())}"

job_perms = release_job.get("permissions") or top_perms
assert job_perms.get("contents") == "write", f"expected permissions.contents == write, got {job_perms}"

steps = release_job.get("steps") or []
assert len(steps) >= 6, f"expected at least 6 steps, got {len(steps)}"

# Pin every third-party action to a 40-char commit SHA (PROG-030).
sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
uses_list = [s["uses"] for s in steps if "uses" in s]
assert any(u.startswith("actions/checkout@") for u in uses_list), f"missing actions/checkout: {uses_list}"
for u in uses_list:
    assert sha_re.match(u), f"action must be pinned to a full 40-hex commit SHA (PROG-030): {u}"

# Guard against GitHub Actions script injection: never interpolate inputs.* directly in run:.
for step in steps:
    run_src = step.get("run") or ""
    assert not re.search(r"\$\{\{\s*(github\.event\.)?inputs\.", run_src), (
        f"step {step.get('name')!r} interpolates inputs.* directly in run: (use env: instead)"
    )

all_runs = "\n".join(s.get("run") or "" for s in steps)

# Verify CI and script test gates.
assert "./scripts/ci.sh check" in all_runs, "missing ./scripts/ci.sh check step"
assert "./scripts/test-ship-and-update.sh" in all_runs, "missing ./scripts/test-ship-and-update.sh"
assert "./scripts/test-package-dmg.sh" in all_runs, "missing ./scripts/test-package-dmg.sh"
assert "./scripts/test-release-workflow-and-wizard.sh" in all_runs, "missing ./scripts/test-release-workflow-and-wizard.sh"
assert "CODE_BUDDY_TEST_TMP_ROOT" in all_runs or "CODE_BUDDY_TEST_TMP_ROOT" in wf_raw, (
    "workflow must set CODE_BUDDY_TEST_TMP_ROOT for test-ship-and-update.sh on macos-15"
)

# Verify all 6 required signing/notarization secrets are referenced.
expected_secrets = {
    "MACOS_SIGNING_CERT_P12_BASE64",
    "MACOS_SIGNING_CERT_PASSWORD",
    "MACOS_SIGN_IDENTITY",
    "APPLE_NOTARY_KEY_P8_BASE64",
    "APPLE_NOTARY_KEY_ID",
    "APPLE_NOTARY_ISSUER_ID",
}
found_secrets = set(re.findall(r"secrets\.([A-Z0-9_]+)", wf_raw))
assert expected_secrets.issubset(found_secrets), (
    f"missing secrets in workflow: {sorted(expected_secrets - found_secrets)}"
)

# Verify ephemeral keychain & 0600 notary key handling.
for required_cmd in (
    "security create-keychain",
    "security unlock-keychain",
    "security import",
    "security set-key-partition-list -S apple-tool:,apple:,codesign:",
    "chmod 0600",
    "./scripts/package-dmg.sh",
    "--require-signing",
    "CODE_BUDDY_SIGN_IDENTITY",
    "APPLE_NOTARY_KEY_PATH",
    "APPLE_NOTARY_KEY_ID",
    "APPLE_NOTARY_ISSUER_ID",
    "CODE_BUDDY_SKIP_FINDER_LAYOUT",
):
    assert required_cmd in wf_raw, f"workflow missing required token: {required_cmd}"

# Verify if: always() cleanup step removes keychain, .p12, and .p8 material.
cleanup_steps = [s for s in steps if "always()" in str(s.get("if") or "")]
assert cleanup_steps, "workflow must have an if: always() cleanup step for ephemeral signing material"
cleanup_runs = "\n".join(s.get("run") or "" for s in cleanup_steps)
assert "security delete-keychain" in cleanup_runs, "cleanup step must delete ephemeral keychain"
assert ".p12" in cleanup_runs or "SIGNING_DIR" in cleanup_runs, "cleanup step must remove .p12 material"
assert ".p8" in cleanup_runs or "SIGNING_DIR" in cleanup_runs, "cleanup step must remove .p8 material"

# Verify GitHub Release creation/upload attaches DMG + SHA256SUMS.txt and skips ad-hoc runs.
release_steps = [s for s in steps if "gh release " in (s.get("run") or "")]
assert release_steps, "workflow must include a gh release publish step"
rel_step = release_steps[0]
rel_if = str(rel_step.get("if") or "")
assert "signed_mode == 'true'" in rel_if, f"release step must guard on signed_mode == 'true': {rel_if}"
assert "refs/tags/v" in rel_if or "ref_type == 'tag'" in rel_if, (
    f"release step must only publish on tagged releases: {rel_if}"
)
rel_run = rel_step.get("run") or ""
assert "gh release create" in rel_run, "release step must use gh release create"
assert "gh release upload" in rel_run and "--clobber" in rel_run, "release step must support idempotent gh release upload --clobber"
assert "CodeBuddy-" in rel_run and "-arm64.dmg" in rel_run, "release step must attach CodeBuddy-<ver>-arm64.dmg"
assert "SHA256SUMS.txt" in rel_run, "release step must attach SHA256SUMS.txt"
assert "Code Buddy.app" in rel_run and "Applications" in rel_run, "release notes must include drag-to-Applications install note"
assert "shasum" in rel_run, "release notes must include checksum verification instructions"
PY
}

test_wizard_script_syntax_executable_and_secret_parity() {
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local wf="${REPO_ROOT}/.github/workflows/release-dmg.yml"
    assert_file_exists "${wizard}"
    if [[ ! -x "${wizard}" ]]; then
        echo "  expected scripts/setup-signing-wizard.sh to be executable" >&2
        return 1
    fi

    bash -n "${wizard}"
    bash -n "${REPO_ROOT}/scripts/test-release-workflow-and-wizard.sh"
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "${wizard}" "${REPO_ROOT}/scripts/test-release-workflow-and-wizard.sh"
    fi

    python3 - "${wf}" "${wizard}" <<'PY'
import pathlib
import re
import sys

wf_raw = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
wiz_raw = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")

wf_secrets = sorted(set(re.findall(r"secrets\.([A-Z0-9_]+)", wf_raw)))
expected = sorted([
    "MACOS_SIGNING_CERT_P12_BASE64",
    "MACOS_SIGNING_CERT_PASSWORD",
    "MACOS_SIGN_IDENTITY",
    "APPLE_NOTARY_KEY_P8_BASE64",
    "APPLE_NOTARY_KEY_ID",
    "APPLE_NOTARY_ISSUER_ID",
])
assert wf_secrets == expected, f"workflow secrets mismatch: {wf_secrets} != {expected}"

for secret_name in expected:
    assert secret_name in wiz_raw, f"wizard missing secret name {secret_name}"

assert "# STAGES:" in wiz_raw, "wizard must retain the /wizard template STAGES marker"

# Wizard stages must never persist signing secrets into local .env files.
stages_body = wiz_raw.split("# STAGES:", 1)[1]
assert "write_env " not in stages_body, "signing wizard must never call write_env to write signing secrets to .env"
PY
}

test_wizard_help_and_cli_validation() {
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local out err status

    out="$("${wizard}" --help 2>&1)"
    assert_contains "${out}" "--check" "help mentions --check"
    assert_contains "${out}" "--dry-run" "help mentions --dry-run"
    assert_contains "${out}" "--repo" "help mentions --repo"
    assert_contains "${out}" "MACOS_SIGNING_CERT_P12_BASE64" "help lists cert secret"
    assert_contains "${out}" "APPLE_NOTARY_KEY_P8_BASE64" "help lists notary secret"

    status=0
    err="$("${wizard}" --unknown-flag 2>&1)" || status=$?
    assert_eq "${status}" "2" "unknown flag exit code"
    assert_contains "${err}" "unknown" "unknown flag error message"

    status=0
    err="$("${wizard}" --repo 2>&1)" || status=$?
    assert_eq "${status}" "2" "missing --repo value exit code"
}

write_mock_cli_shims() {
    local mock_bin="$1"
    local gh_log="$2"
    local secret_store="$3"
    local open_log="$4"
    mkdir -p "${mock_bin}"

    cat > "${mock_bin}/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'gh %s\n' "\$*" >> "${gh_log}"
cmd="\${1:-}"
sub="\${2:-}"
case "\${cmd} \${sub}" in
    "auth status")
        if [[ "\${MOCK_GH_AUTH_FAIL:-0}" == "1" ]]; then
            echo "You are not logged into any GitHub hosts." >&2
            exit 1
        fi
        echo "Logged in to github.com account mockuser"
        exit 0
        ;;
    "repo view")
        if [[ "\${MOCK_GH_REPO_FAIL:-0}" == "1" ]]; then
            echo "GraphQL: Could not resolve to a Repository" >&2
            exit 1
        fi
        printf '{"nameWithOwner":"constdecimalserrno/code-buddy"}\n'
        exit 0
        ;;
    "secret list")
        if [[ -n "\${MOCK_GH_SECRETS:-}" ]]; then
            printf '%s\n' "\${MOCK_GH_SECRETS}" | tr ',' '\n' | sed '/^$/d'
        fi
        exit 0
        ;;
    "secret set")
        secret_name="\${3:-}"
        val="\$(cat)"
        printf '%s=%s\n' "\${secret_name}" "\${val}" >> "${secret_store}"
        exit 0
        ;;
    *)
        echo "unexpected mock gh call: \$*" >&2
        exit 1
        ;;
esac
EOF

    cat > "${mock_bin}/security" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "find-identity" ]]; then
    if [[ -n "${MOCK_SIGN_IDENTITY:-}" ]]; then
        printf '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "%s"\n     1 valid identities found\n' "${MOCK_SIGN_IDENTITY}"
    else
        printf '     0 valid identities found\n'
    fi
    exit 0
fi
exit 0
EOF

    cat > "${mock_bin}/open" <<EOF
#!/usr/bin/env bash
printf 'open %s\n' "\$*" >> "${open_log}"
exit 0
EOF

    chmod 0755 "${mock_bin}/gh" "${mock_bin}/security" "${mock_bin}/open"
}

test_wizard_check_all_present_vs_missing_with_mock_gh() {
    local dir="$1"
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local mock_bin="${dir}/mock-bin"
    local gh_log="${dir}/gh.log"
    local secret_store="${dir}/secrets.store"
    local open_log="${dir}/open.log"
    write_mock_cli_shims "${mock_bin}" "${gh_log}" "${secret_store}" "${open_log}"

    local all_six="MACOS_SIGNING_CERT_P12_BASE64,MACOS_SIGNING_CERT_PASSWORD,MACOS_SIGN_IDENTITY,APPLE_NOTARY_KEY_P8_BASE64,APPLE_NOTARY_KEY_ID,APPLE_NOTARY_ISSUER_ID"

    # Case A: all 6 secrets configured -> exit 0, zero mutations
    : > "${gh_log}"
    local out_all
    out_all="$(
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${dir}/tmp-a" \
        MOCK_GH_SECRETS="${all_six}" \
        MOCK_SIGN_IDENTITY="Developer ID Application: Test (TEAM999)" \
            "${wizard}" --check 2>&1
    )"
    assert_contains "${out_all}" "6/6" "all secrets count"
    assert_contains "${out_all}" "MACOS_SIGNING_CERT_P12_BASE64" "lists cert secret"
    assert_contains "${out_all}" "APPLE_NOTARY_ISSUER_ID" "lists issuer secret"
    assert_contains "${out_all}" "git tag v0.1.0 && git push origin v0.1.0" "prints release trigger command"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "check mode must never mutate secrets"

    # Case B: only 2 of 6 configured -> exit 1, reports missing, zero mutations
    : > "${gh_log}"
    local out_partial status=0
    out_partial="$(
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${dir}/tmp-b" \
        MOCK_GH_SECRETS="MACOS_SIGN_IDENTITY,APPLE_NOTARY_KEY_ID" \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "partial secrets check exit code"
    assert_contains "${out_partial}" "2/6" "partial secrets count"
    assert_contains "${out_partial}" "MACOS_SIGNING_CERT_P12_BASE64" "mentions missing p12 secret"
    assert_contains "${out_partial}" "APPLE_NOTARY_KEY_P8_BASE64" "mentions missing p8 secret"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "partial check must never mutate secrets"

    # Case C: gh auth failure -> fails closed
    : > "${gh_log}"
    local out_auth
    status=0
    out_auth="$(
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${dir}/tmp-c" \
        MOCK_GH_AUTH_FAIL=1 \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "gh auth failure exit code"
    assert_contains "${out_auth}" "gh auth" "mentions gh auth prerequisite"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "auth failure never mutates"

    # Case D: gh repo access failure -> fails closed
    : > "${gh_log}"
    local out_repo
    status=0
    out_repo="$(
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${dir}/tmp-d" \
        MOCK_GH_REPO_FAIL=1 \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "repo access failure exit code"
    assert_contains "${out_repo}" "constdecimalserrno/code-buddy" "mentions repo name on access failure"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "repo failure never mutates"
}

generate_synthetic_signing_fixtures() {
    local dir="$1"
    local p12_pass="$2"
    local cert_cn="$3"
    local key_pem="${dir}/dev-id.key"
    local cert_pem="${dir}/dev-id.crt"
    local p12_out="${dir}/test-cert.p12"
    local p8_out="${dir}/AuthKey_AB12CD34EF.p8"

    openssl req -x509 -newkey rsa:2048 -nodes \
        -keyout "${key_pem}" \
        -out "${cert_pem}" \
        -days 1 \
        -subj "/CN=${cert_cn}" >/dev/null 2>&1
    CODE_BUDDY_FIXTURE_PASS="${p12_pass}" openssl pkcs12 -export \
        -out "${p12_out}" \
        -inkey "${key_pem}" \
        -in "${cert_pem}" \
        -passout env:CODE_BUDDY_FIXTURE_PASS >/dev/null 2>&1

    openssl ecparam -name prime256v1 -genkey -noout 2>/dev/null \
        | openssl pkcs8 -topk8 -nocrypt -out "${p8_out}" 2>/dev/null
    chmod 0600 "${p12_out}" "${p8_out}"
}

test_wizard_dry_run_and_interactive_upload_with_synthetic_keys() {
    local dir="$1"
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local mock_bin="${dir}/mock-bin"
    local gh_log="${dir}/gh.log"
    local secret_store="${dir}/secrets.store"
    local open_log="${dir}/open.log"
    write_mock_cli_shims "${mock_bin}" "${gh_log}" "${secret_store}" "${open_log}"

    local p12_pass="synthetic-p12-pass-999"
    local cert_cn="Developer ID Application: Fixture Dev (TEAM999)"
    local key_id="AB12CD34EF"
    local issuer_id="11111111-2222-3333-4444-555555555555"
    generate_synthetic_signing_fixtures "${dir}" "${p12_pass}" "${cert_cn}"

    local p12_file="${dir}/test-cert.p12"
    local p8_file="${dir}/AuthKey_AB12CD34EF.p8"
    local expected_p12_b64 expected_p8_b64 p8_body_snippet
    expected_p12_b64="$(base64 < "${p12_file}" | tr -d '\r\n')"
    expected_p8_b64="$(base64 < "${p8_file}" | tr -d '\r\n')"
    p8_body_snippet="$(sed -n '2p' "${p8_file}")"

    # Interactive prompt responses:
    # 1. banner pause (Enter)
    # 2. stage 1 pause after checking local Keychain (Enter)
    # 3. stage 2: .p12 path, .p12 password (silent), signing identity (Enter accepts detected CN), confirm upload (y)
    # 4. stage 3: .p8 path, Key ID, Issuer ID, confirm upload (y)
    # 5. stage 4: verification stage (no extra prompt)
    local answers="${dir}/answers.txt"
    printf '\n\n%s\n%s\n%s\ny\n%s\n%s\n%s\ny\n' \
        "${p12_file}" \
        "${p12_pass}" \
        "" \
        "${p8_file}" \
        "${key_id}" \
        "${issuer_id}" > "${answers}"

    # Case A: --dry-run validates everything, mutates zero secrets, leaks zero secrets, cleans temp dir
    : > "${gh_log}"
    : > "${secret_store}"
    local tmp_dry="${dir}/tmp-dry"
    local run_cwd="${dir}/cwd-dry"
    mkdir -p "${tmp_dry}" "${run_cwd}"
    local dry_out
    dry_out="$(
        cd "${run_cwd}" && \
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${tmp_dry}" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" --dry-run < "${answers}" 2>&1
    )"
    assert_contains "${dry_out}" "dry-run" "dry-run banner/log"
    assert_contains "${dry_out}" "git tag v0.1.0 && git push origin v0.1.0" "prints release trigger command"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "dry-run must never invoke gh secret set"
    assert_not_contains "${dry_out}" "${p12_pass}" "dry-run must never echo p12 password"
    assert_not_contains "${dry_out}" "${p8_body_snippet}" "dry-run must never echo p8 private key"
    assert_not_contains "${dry_out}" "${expected_p12_b64:0:32}" "dry-run must never echo p12 base64"
    if [[ -e "${run_cwd}/.env" ]]; then
        echo "  wizard must not create .env file" >&2
        return 1
    fi
    if [[ -n "$(ls -A "${tmp_dry}")" ]]; then
        echo "  expected EXIT trap to clean temp dir ${tmp_dry}" >&2
        return 1
    fi

    # Case B: full interactive upload sets all 6 exact secrets via stdin and leaks nothing
    : > "${gh_log}"
    : > "${secret_store}"
    local tmp_real="${dir}/tmp-real"
    local run_cwd2="${dir}/cwd-real"
    mkdir -p "${tmp_real}" "${run_cwd2}"
    local real_out
    real_out="$(
        cd "${run_cwd2}" && \
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${tmp_real}" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${answers}" 2>&1
    )"
    assert_not_contains "${real_out}" "${p12_pass}" "interactive run must never echo p12 password"
    assert_not_contains "${real_out}" "${p8_body_snippet}" "interactive run must never echo p8 private key"
    assert_not_contains "${real_out}" "${expected_p12_b64:0:32}" "interactive run must never echo p12 base64"
    if [[ -e "${run_cwd2}/.env" ]]; then
        echo "  wizard must not write secrets to .env" >&2
        return 1
    fi
    if [[ -n "$(ls -A "${tmp_real}")" ]]; then
        echo "  expected EXIT trap to clean temp dir ${tmp_real}" >&2
        return 1
    fi

    python3 - "${secret_store}" "${expected_p12_b64}" "${p12_pass}" "${cert_cn}" "${expected_p8_b64}" "${key_id}" "${issuer_id}" <<'PY'
import pathlib
import sys

store_lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
uploaded = {}
for line in store_lines:
    k, v = line.split("=", 1)
    uploaded[k] = v

expected = {
    "MACOS_SIGNING_CERT_P12_BASE64": sys.argv[2],
    "MACOS_SIGNING_CERT_PASSWORD": sys.argv[3],
    "MACOS_SIGN_IDENTITY": sys.argv[4],
    "APPLE_NOTARY_KEY_P8_BASE64": sys.argv[5],
    "APPLE_NOTARY_KEY_ID": sys.argv[6],
    "APPLE_NOTARY_ISSUER_ID": sys.argv[7],
}
assert sorted(uploaded.keys()) == sorted(expected.keys()), f"uploaded keys mismatch: {sorted(uploaded.keys())}"
for k, exp_v in expected.items():
    assert uploaded[k] == exp_v, f"secret {k} payload mismatch (len {len(uploaded[k])} != {len(exp_v)})"
PY

    # Case C: bad .p12 password fails validation without mutating any secrets
    : > "${gh_log}"
    : > "${secret_store}"
    local bad_answers="${dir}/bad-answers.txt"
    printf '\n\n%s\nwrong-password\n' "${p12_file}" > "${bad_answers}"
    local bad_status=0 bad_out
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        CODE_BUDDY_TMPDIR="${dir}/tmp-bad" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${bad_answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "invalid p12 password exit code"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "failed p12 validation must never upload secrets"
    assert_not_contains "${bad_out}" "wrong-password" "failed run must never echo password"
}

test_adr_0005_and_readme_docs() {
    local adr="${REPO_ROOT}/docs/adr/0005-signed-dmg-releases.md"
    local readme="${REPO_ROOT}/README.md"
    assert_file_exists "${adr}"
    assert_file_exists "${readme}"

    local adr_text readme_text
    adr_text="$(cat "${adr}")"
    readme_text="$(cat "${readme}")"

    assert_contains "${adr_text}" "status: accepted" "ADR-0005 status frontmatter"
    assert_contains "${adr_text}" "Developer ID" "ADR-0005 covers Developer ID"
    assert_contains "${adr_text}" "macos-15" "ADR-0005 covers macos-15"
    assert_contains "${adr_text}" "ad-hoc" "ADR-0005 covers ad-hoc local fallback"
    assert_contains "${adr_text}" "ADR-0002" "ADR-0005 contrasts with 3kc ADR-0002"

    assert_contains "${readme_text}" "## Download & Releases" "README has Download & Releases section"
    assert_contains "${readme_text}" "./scripts/setup-signing-wizard.sh" "README documents setup-signing-wizard.sh"
    assert_contains "${readme_text}" "./scripts/package-dmg.sh" "README documents package-dmg.sh"
    assert_contains "${readme_text}" "git tag" "README documents tagging releases"
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="$2"
    workdir="$3"
    "${test_name}" "${workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/code-buddy-release-tests.XXXXXX")"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_test test_release_workflow_yaml_and_contract
run_test test_wizard_script_syntax_executable_and_secret_parity
run_test test_wizard_help_and_cli_validation
run_test test_wizard_check_all_present_vs_missing_with_mock_gh
run_test test_wizard_dry_run_and_interactive_upload_with_synthetic_keys
run_test test_adr_0005_and_readme_docs

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
    exit 1
fi
