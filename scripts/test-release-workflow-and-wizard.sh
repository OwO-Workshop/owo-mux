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
    local steps_dir="${dir}/workflow-steps"
    mkdir -p "${steps_dir}"
    ruby -ryaml -rjson -e '
        data = YAML.safe_load(File.read(ARGV[0]), aliases: true)
        File.write(ARGV[1], JSON.generate(data))
    ' "${wf}" "${json_file}"

    python3 - "${json_file}" "${wf}" "${steps_dir}" <<'PY'
import json
import pathlib
import re
import sys

wf_json = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
wf_raw = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")
steps_dir = pathlib.Path(sys.argv[3])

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
assert top_perms.get("contents") == "read", f"expected top-level permissions.contents == read, got {top_perms}"

# Verify reusable verify-version-sync job.
sync_job = jobs.get("verify-version-sync")
assert isinstance(sync_job, dict), f"missing verify-version-sync job; jobs={list(jobs.keys())}"
assert sync_job.get("uses") == "OwO-Workshop/.github/.github/workflows/verify-version-sync.yml@main", (
    f"unexpected verify-version-sync uses: {sync_job.get('uses')}"
)
sync_with = sync_job.get("with") or {}
assert sync_with.get("cargo_toml") == "Cargo.toml", f"expected cargo_toml=Cargo.toml, got {sync_with}"
assert sync_with.get("info_plist") == "packaging/Info.plist", f"expected info_plist=packaging/Info.plist, got {sync_with}"
assert "expected_tag" in sync_with, f"missing expected_tag in verify-version-sync: {sync_with}"

release_job = jobs.get("release")
assert isinstance(release_job, dict) and release_job.get("runs-on") == "macos-15", (
    f"expected release job running on macos-15; jobs={list(jobs.keys())}"
)
rel_needs = release_job.get("needs")
if isinstance(rel_needs, str):
    rel_needs = [rel_needs]
assert "verify-version-sync" in (rel_needs or []), f"release job must need verify-version-sync: {rel_needs}"

steps = release_job.get("steps") or []
assert len(steps) >= 6, f"expected at least 6 steps, got {len(steps)}"

# Pin every third-party action across all jobs to a 40-char commit SHA (PROG-030).
sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
uses_list = [s["uses"] for s in steps if "uses" in s]
assert any(u.startswith("actions/checkout@") for u in uses_list), f"missing actions/checkout: {uses_list}"
for job_id, job in jobs.items():
    for idx, step in enumerate(job.get("steps") or []):
        if "uses" in step:
            assert sha_re.match(step["uses"]), f"{job_id} action must be pinned to 40-hex SHA (PROG-030): {step['uses']}"
        run_src = step.get("run") or ""
        if run_src:
            assert "${{" not in run_src, (
                f"{job_id} step {step.get('name')!r} interpolates GitHub expression directly in run: (use env: instead)"
            )
            step_id = step.get("id") or f"step-{idx}"
            (steps_dir / f"{job_id}-{idx:02d}-{step_id}.sh").write_text(run_src, encoding="utf-8")

all_runs = "\n".join(s.get("run") or "" for s in steps)

# Verify CI and script test gates.
assert "cargo clippy --workspace --all-targets --locked -- -D warnings" in all_runs, "missing locked clippy step"
assert "cargo test --workspace --locked" in all_runs, "missing locked cargo test step"
assert "./scripts/test-ship-and-update.sh" in all_runs, "missing ./scripts/test-ship-and-update.sh"
assert "./scripts/test-package-dmg.sh" in all_runs, "missing ./scripts/test-package-dmg.sh"
assert "./scripts/test-release-workflow-and-wizard.sh" in all_runs, "missing ./scripts/test-release-workflow-and-wizard.sh"
assert "OWO_MUX_TEST_TMP_ROOT" in all_runs or "OWO_MUX_TEST_TMP_ROOT" in wf_raw, (
    "workflow must set OWO_MUX_TEST_TMP_ROOT for test-ship-and-update.sh on macos-15"
)
assert "--lint-entitlements" in all_runs, "release job must run zero-network entitlements lint"
assert "OwO-Mux-" in wf_raw and "OwOMux-" not in wf_raw, "workflow must use hyphenated OwO-Mux-<X.Y.Z>-arm64.dmg naming"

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

# Verify ephemeral keychain, masking, narrowed ACL, and 0600 notary key handling.
for required_cmd in (
    "::add-mask::${KEYCHAIN_PASSWORD}",
    "security create-keychain",
    "security unlock-keychain",
    "security import",
    "-T /usr/bin/codesign",
    "security set-key-partition-list -S apple-tool:,apple:,codesign:",
    '${existing_keychains[@]+"${existing_keychains[@]}"}',
    "chmod 0600",
    "./scripts/package-dmg.sh",
    "--require-signing",
    "OWO_MUX_SIGN_IDENTITY",
    "APPLE_NOTARY_KEY_PATH",
    "APPLE_NOTARY_KEY_ID",
    "APPLE_NOTARY_ISSUER_ID",
    "OWO_MUX_SKIP_FINDER_LAYOUT",
):
    assert required_cmd in wf_raw, f"workflow missing required token: {required_cmd}"

# Verify if: always() cleanup step deletes keychain and removes .p12/.p8/signing dir.
cleanup_steps = [s for s in steps if "always()" in str(s.get("if") or "")]
assert cleanup_steps, "workflow must have an if: always() cleanup step for ephemeral signing material"
cleanup_runs = "\n".join(s.get("run") or "" for s in cleanup_steps)
assert "security delete-keychain" in cleanup_runs, "cleanup step must delete ephemeral keychain"
assert 'rm -f "${SIGNING_DIR}/"*.p12 "${SIGNING_DIR}/"*.p8' in cleanup_runs, "cleanup step must rm -f .p12 and .p8 files"
assert 'rm -rf "${SIGNING_DIR}"' in cleanup_runs, "cleanup step must remove SIGNING_DIR"

# Verify reusable attest-and-verify-release.yml job replaces inline gh release publish.
attest_job = jobs.get("attest-and-verify")
assert isinstance(attest_job, dict), f"missing attest-and-verify job; jobs={list(jobs.keys())}"
assert attest_job.get("uses") == "OwO-Workshop/.github/.github/workflows/attest-and-verify-release.yml@main", (
    f"unexpected attest-and-verify uses: {attest_job.get('uses')}"
)
attest_if = str(attest_job.get("if") or "")
assert "signed_mode == 'true'" in attest_if, f"attest job must guard on signed_mode == 'true': {attest_if}"
assert "refs/tags/v" in attest_if, f"attest job must only publish on v* tags: {attest_if}"
assert "release_version == github.ref_name" in attest_if, f"attest job must verify release_version matches tag: {attest_if}"
attest_perms = attest_job.get("permissions") or {}
assert attest_perms.get("contents") == "write", f"attest job needs contents: write: {attest_perms}"
assert attest_perms.get("id-token") == "write", f"attest job needs id-token: write: {attest_perms}"
assert attest_perms.get("attestations") == "write", f"attest job needs attestations: write: {attest_perms}"
attest_with = attest_job.get("with") or {}
assert attest_with.get("verify_macos") is True, f"attest job must enable verify_macos: {attest_with}"
assert attest_with.get("allow_network_entitlements") is False, f"attest job must enforce zero-network entitlements: {attest_with}"
assert attest_with.get("create_release") is True, f"attest job must create release: {attest_with}"

# Verify homebrew-owo cask bump dispatch runs after attest-and-verify.
tap_job = jobs.get("dispatch-homebrew-tap")
assert isinstance(tap_job, dict), f"missing dispatch-homebrew-tap job; jobs={list(jobs.keys())}"
tap_needs = tap_job.get("needs")
if isinstance(tap_needs, str):
    tap_needs = [tap_needs]
assert "attest-and-verify" in (tap_needs or []), f"dispatch-homebrew-tap must depend on attest-and-verify: {tap_needs}"
tap_runs = "\n".join(s.get("run") or "" for s in (tap_job.get("steps") or []))
assert "repos/OwO-Workshop/homebrew-owo/dispatches" in tap_runs, "missing homebrew-owo dispatch endpoint"
assert "event_type=bump-release" in tap_runs, "missing bump-release event_type"
assert "client_payload[kind]=cask" in tap_runs, "homebrew-owo dispatch must use kind=cask"
assert "client_payload[target]=owo-mux" in tap_runs, "homebrew-owo dispatch must target owo-mux"
PY

    # Syntax-check every extracted workflow run: block with macOS /bin/bash.
    local step_script
    for step_script in "${steps_dir}"/*.sh; do
        /bin/bash -n "${step_script}"
    done

    # Behavioral check of the extracted `config` step under /bin/bash 3.2.
    local config_script="${steps_dir}/release-01-config.sh"
    assert_file_exists "${config_script}"

    local gh_out="${dir}/github_output"
    local status=0 err_out=""

    # Bare tag "v" must fail preflight before Rust compilation.
    : > "${gh_out}"
    err_out="$(
        cd "${REPO_ROOT}" && \
        GITHUB_EVENT_NAME="push" \
        GITHUB_REF_TYPE="tag" \
        GITHUB_REF_NAME="v" \
        INPUT_VERSION="" \
        ALLOW_ADHOC="false" \
        SECRET_P12_B64="x" SECRET_P12_PASS="x" SECRET_SIGN_ID="x" \
        SECRET_NOTARY_P8_B64="x" SECRET_NOTARY_KEY_ID="x" SECRET_NOTARY_ISSUER_ID="x" \
        GITHUB_OUTPUT="${gh_out}" \
            /bin/bash "${config_script}" 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "bare tag 'v' fails preflight"
    assert_contains "${err_out}" "invalid release version" "bare tag error message"

    # workflow_dispatch on tag with conflicting version input fails closed.
    status=0
    : > "${gh_out}"
    err_out="$(
        cd "${REPO_ROOT}" && \
        GITHUB_EVENT_NAME="workflow_dispatch" \
        GITHUB_REF_TYPE="tag" \
        GITHUB_REF_NAME="v0.1.0" \
        INPUT_VERSION="v9.9.9" \
        ALLOW_ADHOC="false" \
        SECRET_P12_B64="x" SECRET_P12_PASS="x" SECRET_SIGN_ID="x" \
        SECRET_NOTARY_P8_B64="x" SECRET_NOTARY_KEY_ID="x" SECRET_NOTARY_ISSUER_ID="x" \
        GITHUB_OUTPUT="${gh_out}" \
            /bin/bash "${config_script}" 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "conflicting tag dispatch version fails preflight"
    assert_contains "${err_out}" "cannot override version" "conflicting tag error message"

    # Tag push with missing secret fails closed and names missing secret.
    status=0
    : > "${gh_out}"
    err_out="$(
        cd "${REPO_ROOT}" && \
        GITHUB_EVENT_NAME="push" \
        GITHUB_REF_TYPE="tag" \
        GITHUB_REF_NAME="v0.1.0" \
        INPUT_VERSION="" \
        ALLOW_ADHOC="true" \
        SECRET_P12_B64="x" SECRET_P12_PASS="x" SECRET_SIGN_ID="x" \
        SECRET_NOTARY_P8_B64="" SECRET_NOTARY_KEY_ID="x" SECRET_NOTARY_ISSUER_ID="x" \
        GITHUB_OUTPUT="${gh_out}" \
            /bin/bash "${config_script}" 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "tag push missing secret fails closed even if allow_adhoc set"
    assert_contains "${err_out}" "APPLE_NOTARY_KEY_P8_BASE64" "names missing secret"

    # workflow_dispatch with allow_adhoc=true resolves signed_mode=false and Cargo.toml version.
    : > "${gh_out}"
    (
        cd "${REPO_ROOT}" && \
        GITHUB_EVENT_NAME="workflow_dispatch" \
        GITHUB_REF_TYPE="branch" \
        GITHUB_REF_NAME="main" \
        INPUT_VERSION="" \
        ALLOW_ADHOC="true" \
        SECRET_P12_B64="" SECRET_P12_PASS="" SECRET_SIGN_ID="" \
        SECRET_NOTARY_P8_B64="" SECRET_NOTARY_KEY_ID="" SECRET_NOTARY_ISSUER_ID="" \
        GITHUB_OUTPUT="${gh_out}" \
            /bin/bash "${config_script}" >/dev/null
    )
    assert_contains "$(cat "${gh_out}")" "signed_mode=false" "dispatch allow_adhoc sets signed_mode=false"
    assert_contains "$(cat "${gh_out}")" "release_version=" "dispatch resolves default version"
    assert_contains "$(cat "${gh_out}")" "dmg_name=OwO-Mux-" "dispatch resolves hyphenated DMG name"

    # Tag push v0.1.0 resolves stripped semver_version and hyphenated OwO-Mux-0.1.0-arm64.dmg.
    : > "${gh_out}"
    (
        cd "${REPO_ROOT}" && \
        GITHUB_EVENT_NAME="push" \
        GITHUB_REF_TYPE="tag" \
        GITHUB_REF_NAME="v0.1.0" \
        INPUT_VERSION="" \
        ALLOW_ADHOC="false" \
        SECRET_P12_B64="x" SECRET_P12_PASS="x" SECRET_SIGN_ID="x" \
        SECRET_NOTARY_P8_B64="x" SECRET_NOTARY_KEY_ID="x" SECRET_NOTARY_ISSUER_ID="x" \
        GITHUB_OUTPUT="${gh_out}" \
            /bin/bash "${config_script}" >/dev/null
    )
    assert_contains "$(cat "${gh_out}")" "signed_mode=true" "tag push sets signed_mode=true"
    assert_contains "$(cat "${gh_out}")" "release_version=v0.1.0" "tag push preserves tag in release_version"
    assert_contains "$(cat "${gh_out}")" "dmg_name=OwO-Mux-0.1.0-arm64.dmg" "tag push emits canonical DMG filename"
    assert_contains "$(cat "${gh_out}")" "artifact_name=OwO-Mux-0.1.0-arm64" "tag push emits canonical artifact name"
}

test_ci_and_codeql_workflows_contract() {
    local dir="$1"
    local ci_wf="${REPO_ROOT}/.github/workflows/ci.yml"
    local codeql_wf="${REPO_ROOT}/.github/workflows/codeql.yml"
    assert_file_exists "${ci_wf}"
    assert_file_exists "${codeql_wf}"

    local ci_json="${dir}/ci.json"
    local codeql_json="${dir}/codeql.json"
    local steps_dir="${dir}/ci-steps"
    mkdir -p "${steps_dir}"

    ruby -ryaml -rjson -e '
        data = YAML.safe_load(File.read(ARGV[0]), aliases: true)
        File.write(ARGV[1], JSON.generate(data))
    ' "${ci_wf}" "${ci_json}"
    ruby -ryaml -rjson -e '
        data = YAML.safe_load(File.read(ARGV[0]), aliases: true)
        File.write(ARGV[1], JSON.generate(data))
    ' "${codeql_wf}" "${codeql_json}"

    python3 - "${ci_json}" "${codeql_json}" "${steps_dir}" <<'PY'
import json
import pathlib
import re
import sys

ci = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
codeql = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
steps_dir = pathlib.Path(sys.argv[3])
sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")

# Validate ci.yml
assert (ci.get("permissions") or {}).get("contents") == "read", "ci.yml must default permissions.contents to read"
ci_jobs = ci.get("jobs") or {}
sync = ci_jobs.get("verify-version-sync")
assert isinstance(sync, dict) and sync.get("uses") == "OwO-Workshop/.github/.github/workflows/verify-version-sync.yml@main", (
    f"ci.yml must call verify-version-sync.yml: {sync}"
)
sync_with = sync.get("with") or {}
assert sync_with.get("cargo_toml") == "Cargo.toml" and sync_with.get("info_plist") == "packaging/Info.plist"

ci_runs = []
for jid, job in ci_jobs.items():
    for idx, step in enumerate(job.get("steps") or []):
        if "uses" in step:
            assert sha_re.match(step["uses"]), f"ci.yml {jid} action must be 40-hex SHA pinned: {step['uses']}"
        run_src = step.get("run") or ""
        if run_src:
            assert "${{" not in run_src, f"ci.yml {jid} step {step.get('name')!r} interpolates in run:"
            ci_runs.append(run_src)
            (steps_dir / f"ci-{jid}-{idx:02d}.sh").write_text(run_src, encoding="utf-8")

all_ci_runs = "\n".join(ci_runs)
assert "cargo test --workspace --locked" in all_ci_runs, "ci.yml must run cargo test --workspace --locked"
assert "cargo clippy --workspace --all-targets --locked -- -D warnings" in all_ci_runs, "ci.yml must run clippy -D warnings"
assert "cargo audit" in all_ci_runs, "ci.yml must run cargo audit"
assert "ADR-0002" in all_ci_runs or "PRIVATE KEY" in all_ci_runs, "ci.yml must include ADR-0002 leak gate"

# Validate codeql.yml
assert (codeql.get("permissions") or {}).get("contents") == "read", "codeql.yml must default permissions.contents to read"
cq_jobs = codeql.get("jobs") or {}
langs = set()
for jid, job in cq_jobs.items():
    for step in job.get("steps") or []:
        if "uses" in step:
            assert sha_re.match(step["uses"]), f"codeql.yml {jid} action must be 40-hex SHA pinned: {step['uses']}"
            if step["uses"].startswith("github/codeql-action/init@"):
                langs.add((step.get("with") or {}).get("languages"))
assert {"actions", "rust"}.issubset(langs), f"codeql.yml must analyze actions and rust, got {langs}"
PY

    local step_script
    for step_script in "${steps_dir}"/*.sh; do
        /bin/bash -n "${step_script}"
    done

    # Execute the extracted ADR-0002 privacy leak gate directly against the repo to guard against self-matching.
    local leak_script="${steps_dir}/ci-privacy-leak-gate-01.sh"
    assert_file_exists "${leak_script}"
    (cd "${REPO_ROOT}" && /bin/bash "${leak_script}" >/dev/null)
}

test_wizard_script_syntax_executable_and_secret_parity() {
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local wf="${REPO_ROOT}/.github/workflows/release-dmg.yml"
    assert_file_exists "${wizard}"
    if [[ ! -x "${wizard}" ]]; then
        echo "  expected scripts/setup-signing-wizard.sh to be executable" >&2
        return 1
    fi

    /bin/bash -n "${wizard}"
    /bin/bash -n "${REPO_ROOT}/scripts/test-release-workflow-and-wizard.sh"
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
expected_signing = sorted([
    "MACOS_SIGNING_CERT_P12_BASE64",
    "MACOS_SIGNING_CERT_PASSWORD",
    "MACOS_SIGN_IDENTITY",
    "APPLE_NOTARY_KEY_P8_BASE64",
    "APPLE_NOTARY_KEY_ID",
    "APPLE_NOTARY_ISSUER_ID",
])
optional_workflow_secrets = {"HOMEBREW_TAP_DISPATCH_TOKEN"}
signing_wf_secrets = sorted(s for s in wf_secrets if s not in optional_workflow_secrets)
assert signing_wf_secrets == expected_signing, f"workflow signing secrets mismatch: {signing_wf_secrets} != {expected_signing}"

for secret_name in expected_signing:
    assert secret_name in wiz_raw, f"wizard missing secret name {secret_name}"

assert "# STAGES:" in wiz_raw, "wizard must retain the /wizard template STAGES marker"

# Wizard stages must never persist signing secrets into local .env files or wipe Stage 4 via finish().
stages_body = wiz_raw.split("# STAGES:", 1)[1]
assert "write_env " not in stages_body, "signing wizard must never call write_env to write signing secrets to .env"
assert '"~/"*' not in stages_body, "use \\~/* instead of quoted \"~/\"* to satisfy ShellCheck SC2088"
assert "\n  finish\n" not in stages_body, "do not call finish() after Stage 4 (it calls _clear and wipes verification output)"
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

    status=0
    err="$("${wizard}" --repo --web 2>&1)" || status=$?
    assert_eq "${status}" "2" "invalid --repo value exit code"
    assert_contains "${err}" "invalid --repo" "invalid --repo error message"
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
expected_repo="\${MOCK_EXPECTED_REPO:-OwO-Workshop/owo-mux}"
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
        if [[ "\${3:-}" != "\${expected_repo}" ]]; then
            echo "unexpected repo in repo view: \${3:-}" >&2
            exit 1
        fi
        if [[ "\${MOCK_GH_REPO_FAIL:-0}" == "1" ]]; then
            echo "GraphQL: Could not resolve to a Repository" >&2
            exit 1
        fi
        printf '{"nameWithOwner":"%s"}\n' "\${expected_repo}"
        exit 0
        ;;
    "secret list")
        if [[ "\$*" != *"--repo \${expected_repo}"* ]] || [[ "\$*" != *"--json name"* ]]; then
            echo "unexpected secret list flags: \$*" >&2
            exit 1
        fi
        if [[ "\${MOCK_GH_SECRET_LIST_FAIL:-0}" == "1" ]]; then
            echo "HTTP 403: Must have admin rights to Repository." >&2
            exit 1
        fi
        if [[ -n "\${MOCK_GH_SECRETS:-}" ]]; then
            printf '%s\n' "\${MOCK_GH_SECRETS}" | tr ',' '\n' | sed '/^$/d'
        fi
        exit 0
        ;;
    "secret set")
        secret_name="\${3:-}"
        if [[ "\$*" != *"--repo \${expected_repo}"* ]]; then
            echo "missing --repo on secret set: \$*" >&2
            exit 1
        fi
        if [[ "\${MOCK_GH_SECRET_SET_FAIL:-0}" == "1" ]]; then
            echo "HTTP 403: Resource not accessible by integration" >&2
            exit 1
        fi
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

test_wizard_check_all_present_vs_missing_and_errors_with_mock_gh() {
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
        OWO_MUX_TMPDIR="${dir}/tmp-a" \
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
        OWO_MUX_TMPDIR="${dir}/tmp-b" \
        MOCK_GH_SECRETS="MACOS_SIGN_IDENTITY,APPLE_NOTARY_KEY_ID" \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "partial secrets check exit code"
    assert_contains "${out_partial}" "2/6" "partial secrets count"
    assert_contains "${out_partial}" "MACOS_SIGNING_CERT_P12_BASE64" "mentions missing p12 secret"
    assert_contains "${out_partial}" "APPLE_NOTARY_KEY_P8_BASE64" "mentions missing p8 secret"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "partial check must never mutate secrets"

    # Case C: gh secret list HTTP 403 -> fails loudly (never reports 0/6 missing)
    : > "${gh_log}"
    local out_list_err
    status=0
    out_list_err="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-list-err" \
        MOCK_GH_SECRET_LIST_FAIL=1 \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "secret list failure exit code"
    assert_contains "${out_list_err}" "HTTP 403" "propagates gh secret list stderr"
    assert_not_contains "${out_list_err}" "0/6" "must not misreport API error as 0/6 missing"

    # Case D: gh auth failure -> fails closed
    : > "${gh_log}"
    local out_auth
    status=0
    out_auth="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-c" \
        MOCK_GH_AUTH_FAIL=1 \
            "${wizard}" --check 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "gh auth failure exit code"
    assert_contains "${out_auth}" "gh auth" "mentions gh auth prerequisite"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "auth failure never mutates"

    # Case E: gh repo access failure with custom --repo -> fails closed
    : > "${gh_log}"
    local out_repo
    status=0
    out_repo="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-d" \
        MOCK_EXPECTED_REPO="acme/custom-repo" \
        MOCK_GH_REPO_FAIL=1 \
            "${wizard}" --check --repo acme/custom-repo 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "repo access failure exit code"
    assert_contains "${out_repo}" "acme/custom-repo" "mentions custom repo name on access failure"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "repo failure never mutates"
}

generate_synthetic_signing_fixtures() {
    local dir="$1"
    local p12_pass="$2"
    local cert_cn="$3"
    local spaced_dir="${dir}/My Certs"
    mkdir -p "${spaced_dir}"
    local key_pem="${dir}/dev-id.key"
    local cert_pem="${dir}/dev-id.crt"
    local p12_out="${spaced_dir}/test cert.p12"
    local cert_only_p12="${dir}/cert-only.p12"
    local p8_out="${dir}/AuthKey_AB12CD34EF.p8"

    openssl req -x509 -newkey rsa:2048 -nodes \
        -keyout "${key_pem}" \
        -out "${cert_pem}" \
        -days 1 \
        -subj "/CN=${cert_cn}" >/dev/null 2>&1
    OWO_MUX_FIXTURE_PASS="${p12_pass}" openssl pkcs12 -export \
        -out "${p12_out}" \
        -inkey "${key_pem}" \
        -in "${cert_pem}" \
        -passout env:OWO_MUX_FIXTURE_PASS >/dev/null 2>&1
    OWO_MUX_FIXTURE_PASS="${p12_pass}" openssl pkcs12 -export -nokeys \
        -out "${cert_only_p12}" \
        -in "${cert_pem}" \
        -passout env:OWO_MUX_FIXTURE_PASS >/dev/null 2>&1

    # Emit CRLF-terminated .p8 to verify CRLF tolerance.
    openssl ecparam -name prime256v1 -genkey -noout 2>/dev/null \
        | openssl pkcs8 -topk8 -nocrypt 2>/dev/null \
        | awk '{printf "%s\r\n", $0}' > "${p8_out}"
    chmod 0600 "${p12_out}" "${cert_only_p12}" "${p8_out}"
}

test_wizard_dry_run_and_interactive_upload_with_synthetic_keys() {
    local dir="$1"
    local wizard="${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    local mock_bin="${dir}/mock-bin"
    local gh_log="${dir}/gh.log"
    local secret_store="${dir}/secrets.store"
    local open_log="${dir}/open.log"
    write_mock_cli_shims "${mock_bin}" "${gh_log}" "${secret_store}" "${open_log}"

    # Use a comma in the organization CN and Finder-style backslash-escaped spaces in the .p12 path.
    local p12_pass="synthetic-p12-pass-999"
    local cert_cn="Developer ID Application: Acme, Inc. (TEAM999)"
    local key_id="AB12CD34EF"
    local issuer_id="11111111-2222-3333-4444-555555555555"
    generate_synthetic_signing_fixtures "${dir}" "${p12_pass}" "${cert_cn}"

    local p12_file="${dir}/My Certs/test cert.p12"
    local p12_escaped="${dir}/My\\ Certs/test\\ cert.p12"
    local cert_only_p12="${dir}/cert-only.p12"
    local p8_file="${dir}/AuthKey_AB12CD34EF.p8"
    local expected_p12_b64 expected_p8_b64 p8_body_snippet
    expected_p12_b64="$(base64 < "${p12_file}" | tr -d '\r\n')"
    expected_p8_b64="$(base64 < "${p8_file}" | tr -d '\r\n')"
    p8_body_snippet="$(sed -n '2p' "${p8_file}" | tr -d '\r')"

    local answers="${dir}/answers.txt"
    printf '\n\n%s\n%s\n%s\ny\n%s\n%s\n%s\ny\n' \
        "${p12_escaped}" \
        "${p12_pass}" \
        "" \
        "${p8_file}" \
        "${key_id}" \
        "${issuer_id}" > "${answers}"

    # Case A: --dry-run validates everything, mutates zero secrets, opens zero browsers, leaks zero secrets, cleans temp dir
    : > "${gh_log}"
    : > "${secret_store}"
    : > "${open_log}"
    local tmp_dry="${dir}/tmp-dry"
    local run_cwd="${dir}/cwd-dry"
    mkdir -p "${tmp_dry}" "${run_cwd}"
    local dry_out
    dry_out="$(
        cd "${run_cwd}" && \
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${tmp_dry}" \
        MOCK_SIGN_IDENTITY="" \
            "${wizard}" --dry-run < "${answers}" 2>&1
    )"
    assert_contains "${dry_out}" "dry-run" "dry-run banner/log"
    assert_contains "${dry_out}" "Detected signing identity: ${cert_cn}" "comma CN detected intact"
    assert_contains "${dry_out}" "git tag v0.1.0 && git push origin v0.1.0" "prints release trigger command"
    assert_eq "$(cat "${open_log}")" "" "dry-run must never launch browser"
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

    # Case B: full interactive upload sets all 6 exact secrets via stdin (with intact comma CN) and leaks nothing
    : > "${gh_log}"
    : > "${secret_store}"
    local tmp_real="${dir}/tmp-real"
    local run_cwd2="${dir}/cwd-real"
    mkdir -p "${tmp_real}" "${run_cwd2}"
    local real_out
    real_out="$(
        cd "${run_cwd2}" && \
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${tmp_real}" \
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

    # Case C: existing secrets overwrite declined ('n' for both groups) -> zero mutations
    : > "${gh_log}"
    : > "${secret_store}"
    local all_six="MACOS_SIGNING_CERT_P12_BASE64,MACOS_SIGNING_CERT_PASSWORD,MACOS_SIGN_IDENTITY,APPLE_NOTARY_KEY_P8_BASE64,APPLE_NOTARY_KEY_ID,APPLE_NOTARY_ISSUER_ID"
    local decline_answers="${dir}/decline-answers.txt"
    printf '\n\nn\nn\n' > "${decline_answers}"
    local decline_out
    decline_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-decline" \
        MOCK_GH_SECRETS="${all_six}" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${decline_answers}" 2>&1
    )"
    assert_contains "${decline_out}" "Keeping existing Developer ID secrets" "kept cert secrets"
    assert_contains "${decline_out}" "Keeping existing notarization secrets" "kept notary secrets"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "declining overwrite must never upload secrets"

    # Case D: bad .p12 password fails validation without mutating any secrets or leaking password
    : > "${gh_log}"
    local tmp_bad="${dir}/tmp-bad"
    mkdir -p "${tmp_bad}"
    local bad_answers="${dir}/bad-answers.txt"
    printf '\n\n%s\nwrong-password\n' "${p12_file}" > "${bad_answers}"
    local bad_status=0 bad_out
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${tmp_bad}" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${bad_answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "invalid p12 password exit code"
    assert_contains "${bad_out}" "openssl pkcs12" "invalid p12 error mentions openssl pkcs12"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "failed p12 validation must never upload secrets"
    assert_not_contains "${bad_out}" "wrong-password" "failed run must never echo password"
    if [[ -n "$(ls -A "${tmp_bad}")" ]]; then
        echo "  expected EXIT trap to clean temp dir ${tmp_bad} after error" >&2
        return 1
    fi

    # Case E: cert-only .p12 (no private key) rejected before uploading
    : > "${gh_log}"
    local cert_only_answers="${dir}/cert-only-answers.txt"
    printf '\n\n%s\n%s\n' "${cert_only_p12}" "${p12_pass}" > "${cert_only_answers}"
    bad_status=0
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-cert-only" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${cert_only_answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "cert-only p12 exit code"
    assert_contains "${bad_out}" "contains no private key" "cert-only p12 error message"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "cert-only p12 must never upload secrets"

    # Case F: invalid .p8 file rejected before uploading
    : > "${gh_log}"
    local bad_p8="${dir}/not-a-key.p8"
    printf 'hello world\n' > "${bad_p8}"
    local bad_p8_answers="${dir}/bad-p8-answers.txt"
    printf '\n\nn\n%s\n' "${bad_p8}" > "${bad_p8_answers}"
    bad_status=0
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-bad-p8" \
        MOCK_GH_SECRETS="MACOS_SIGNING_CERT_P12_BASE64,MACOS_SIGNING_CERT_PASSWORD,MACOS_SIGN_IDENTITY" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${bad_p8_answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "invalid p8 exit code"
    assert_contains "${bad_out}" "PEM private key" "invalid p8 error message"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "invalid p8 must never upload secrets"

    # Case G: invalid Issuer ID UUID rejected before uploading
    : > "${gh_log}"
    local bad_issuer_answers="${dir}/bad-issuer-answers.txt"
    printf '\n\nn\n%s\n%s\nnot-a-uuid\n' "${p8_file}" "${key_id}" > "${bad_issuer_answers}"
    bad_status=0
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-bad-issuer" \
        MOCK_GH_SECRETS="MACOS_SIGNING_CERT_P12_BASE64,MACOS_SIGNING_CERT_PASSWORD,MACOS_SIGN_IDENTITY" \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${bad_issuer_answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "invalid issuer UUID exit code"
    assert_contains "${bad_out}" "APPLE_NOTARY_ISSUER_ID" "invalid issuer error message"
    assert_not_contains "$(cat "${gh_log}")" "secret set" "invalid issuer must never upload secrets"

    # Case H: gh secret set HTTP 403 surfaces actual gh stderr
    : > "${gh_log}"
    bad_status=0
    bad_out="$(
        PATH="${mock_bin}:${PATH}" \
        OWO_MUX_TMPDIR="${dir}/tmp-set-fail" \
        MOCK_GH_SECRET_SET_FAIL=1 \
        MOCK_SIGN_IDENTITY="${cert_cn}" \
            "${wizard}" < "${answers}" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "1" "gh secret set failure exit code"
    assert_contains "${bad_out}" "HTTP 403" "surfaces gh secret set stderr"
    assert_not_contains "${bad_out}" "${p12_pass}" "gh secret set failure never leaks password"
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
    assert_contains "${adr_text}" "Host's" "ADR-0005 uses GLOSSARY Host terminology"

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

TEST_ROOT="$(mktemp -d "${TMP_BASE}/owo-mux-release-tests.XXXXXX")"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_test test_release_workflow_yaml_and_contract
run_test test_ci_and_codeql_workflows_contract
run_test test_wizard_script_syntax_executable_and_secret_parity
run_test test_wizard_help_and_cli_validation
run_test test_wizard_check_all_present_vs_missing_and_errors_with_mock_gh
run_test test_wizard_dry_run_and_interactive_upload_with_synthetic_keys
run_test test_adr_0005_and_readme_docs

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
    exit 1
fi
