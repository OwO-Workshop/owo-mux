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

write_mock_ctl_create_helper() {
    local helper_path="$1"
    cat > "${helper_path}" <<'PY'
import json, sys

state_path, log_path, *args = sys.argv[1:]
if args[:3] == ["ctl", "sessions", "list"]:
    print(open(state_path, encoding="utf-8").read())
    sys.exit(0)
if args[:3] == ["ctl", "sessions", "create"]:
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write("ctl-create:" + " ".join(args) + "\n")
    host = title = cwd = None
    i = 3
    while i < len(args):
        if args[i] == "--host":
            host = args[i + 1]; i += 2
        elif args[i] == "--title":
            title = args[i + 1]; i += 2
        elif args[i] == "--cwd":
            cwd = args[i + 1]; i += 2
        elif args[i] == "--socket":
            i += 2
        else:
            sys.exit(2)
    state = json.loads(open(state_path, encoding="utf-8").read())
    next_id = max((s["session_id"] for s in state["sessions"]), default=0) + 1
    created = {
        "session_id": next_id,
        "host_id": host,
        "title": title,
        "working_directory": cwd,
    }
    state["sessions"].append(created)
    with open(state_path, "w", encoding="utf-8") as fh:
        json.dump(state, fh)
    print(json.dumps(created))
    sys.exit(0)
sys.exit(2)
PY
}

test_gitignore_ignores_play_kit() {
    git -C "${REPO_ROOT}" check-ignore -q play-kit/owo-mux
    git -C "${REPO_ROOT}" check-ignore -q play-kit/VERSION
}

test_bash_syntax_all_scripts() {
    bash -n "${REPO_ROOT}/scripts/ship.sh"
    bash -n "${REPO_ROOT}/scripts/restore-sessions.sh"
    bash -n "${REPO_ROOT}/scripts/update-from-remote.sh"
    bash -n "${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh"
    bash -n "${REPO_ROOT}/scripts/bench-runtime-macos.sh"
    bash -n "${REPO_ROOT}/scripts/bench.sh"
    bash -n "${REPO_ROOT}/scripts/test-ship-and-update.sh"
    bash -n "${REPO_ROOT}/scripts/package-dmg.sh"
    bash -n "${REPO_ROOT}/scripts/test-package-dmg.sh"
    bash -n "${REPO_ROOT}/scripts/setup-signing-wizard.sh"
    bash -n "${REPO_ROOT}/scripts/test-release-workflow-and-wizard.sh"
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "${REPO_ROOT}/scripts/ship.sh" \
            "${REPO_ROOT}/scripts/restore-sessions.sh" \
            "${REPO_ROOT}/scripts/update-from-remote.sh" \
            "${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh" \
            "${REPO_ROOT}/scripts/bench-runtime-macos.sh" \
            "${REPO_ROOT}/scripts/bench.sh" \
            "${REPO_ROOT}/scripts/test-ship-and-update.sh" \
            "${REPO_ROOT}/scripts/package-dmg.sh" \
            "${REPO_ROOT}/scripts/test-package-dmg.sh" \
            "${REPO_ROOT}/scripts/setup-signing-wizard.sh" \
            "${REPO_ROOT}/scripts/test-release-workflow-and-wizard.sh"
    fi
}

test_ship_resolves_target_directory_symlink_and_tmpdir() {
    local dir="$1"
    local fake_target="${dir}/shared-cargo-target"
    local fake_play_kit="${dir}/play-kit"
    local fake_install="${dir}/cargo-bin/owo-mux"
    local fake_bin_dir="${dir}/bin"
    local cargo_log="${dir}/cargo.log"
    local symlink_bin="${dir}/local-bin/owo-mux-ship"
    mkdir -p "${fake_target}/release" "${fake_bin_dir}" "${dir}/local-bin"
    ln -s "${REPO_ROOT}/scripts/ship.sh" "${symlink_bin}"

    cat > "${fake_bin_dir}/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf '%s|TMPDIR=%s|RUSTFLAGS=%s|JOBS=%s|PRI=%s\n' "\$*" "\${TMPDIR:-}" "\${RUSTFLAGS:-}" "\${CARGO_BUILD_JOBS:-}" "\$(ps -o pri= -p \$\$ | tr -d ' ')" >> "${cargo_log}"
if [[ "\${1:-}" == "build" ]]; then
    cat > "${fake_target}/release/owo-mux" <<'BIN'
#!/usr/bin/env bash
echo "owo-mux-v1"
BIN
    chmod +x "${fake_target}/release/owo-mux"
    exit 0
fi
if [[ "\${1:-}" == "metadata" ]]; then
    printf '{"target_directory":"%s"}\n' "${fake_target}"
    exit 0
fi
echo "unexpected cargo invocation: \$*" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/cargo"

    cat > "${fake_bin_dir}/xcrun-missing" <<'EOF'
#!/usr/bin/env bash
echo "error: cannot execute tool 'metal' due to missing Metal Toolchain" >&2
exit 72
EOF
    chmod +x "${fake_bin_dir}/xcrun-missing"

    # Simulate macOS launchd internal TMPDIR while invoking through documented symlink.
    local fake_home="${dir}/fake-home"
    mkdir -p "${fake_home}"
    env -u RUSTFLAGS -u CARGO_BUILD_JOBS \
    HOME="${fake_home}" \
    TMPDIR="/var/folders/fake/internal" \
    OWO_MUX_TMPDIR="${dir}/custom-tmp" \
    OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
    OWO_MUX_XCRUN_BIN="${fake_bin_dir}/xcrun-missing" \
    OWO_MUX_PLAY_KIT_DIR="${fake_play_kit}" \
        "${symlink_bin}" >/dev/null 2>&1

    assert_file_exists "${fake_play_kit}/owo-mux"
    assert_file_exists "${fake_play_kit}/VERSION"
    if [[ -e "${fake_home}/.cargo/bin/owo-mux" || -L "${fake_home}/.cargo/bin/owo-mux" ]]; then
        echo "  expected ship.sh not to create ~/.cargo/bin/owo-mux (One-CLI)" >&2
        return 1
    fi
    assert_eq "$(stat -f '%Lp' "${fake_play_kit}/VERSION")" "644" "VERSION file permissions"
    assert_eq "$("${fake_play_kit}/owo-mux")" "owo-mux-v1" "play-kit binary output"
    grep -Fq "build --release --bin owo-mux|TMPDIR=${dir}/custom-tmp|RUSTFLAGS=-C target-cpu=apple-m1" "${cargo_log}"
    grep -Fq "metadata --no-deps --format-version 1|TMPDIR=${dir}/custom-tmp|RUSTFLAGS=-C target-cpu=apple-m1" "${cargo_log}"
    # The release build runs under the utility QoS clamp with a job cap; the bench gate keeps this shell's priority.
    local utility_pri shell_pri
    utility_pri="$(taskpolicy -c utility sh -c 'ps -o pri= -p $$' | tr -d ' ')"
    shell_pri="$(sh -c 'ps -o pri= -p $$' | tr -d ' ')"
    grep -Fq "build --release --bin owo-mux|TMPDIR=${dir}/custom-tmp|RUSTFLAGS=-C target-cpu=apple-m1|JOBS=4|PRI=${utility_pri}" "${cargo_log}"
    grep -Eq "^bench -p owo-mux-app .*\|JOBS=\|PRI=${shell_pri}$" "${cargo_log}"
    grep -Eq '^sha=[0-9a-f]{40}$' "${fake_play_kit}/VERSION"
    grep -Eq '^short_sha=[0-9a-f]{7,}$' "${fake_play_kit}/VERSION"
    grep -Eq '^built_at=[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$' "${fake_play_kit}/VERSION"

    local old_inode new_inode
    old_inode="$(stat -f '%i' "${fake_play_kit}/owo-mux")"
    cat > "${fake_target}/release/owo-mux" <<'BIN'
#!/usr/bin/env bash
echo "owo-mux-v2"
BIN
    chmod +x "${fake_target}/release/owo-mux"

    HOME="${fake_home}" \
    OWO_MUX_TMPDIR="${dir}/custom-tmp" \
    OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
    OWO_MUX_PLAY_KIT_DIR="${fake_play_kit}" \
        "${symlink_bin}" --no-build >/dev/null

    new_inode="$(stat -f '%i' "${fake_play_kit}/owo-mux")"
    assert_eq "$("${fake_play_kit}/owo-mux")" "owo-mux-v2" "updated play-kit binary output"
    if [[ "${old_inode}" == "${new_inode}" ]]; then
        echo "  expected atomic inode replacement on play-kit binary, got same inode ${old_inode}" >&2
        return 1
    fi
}

test_ship_no_build_and_error_paths() {
    local dir="$1"
    local fake_play_kit="${dir}/play-kit"
    local fake_install="${dir}/cargo-bin/owo-mux"
    local custom_bin="${dir}/custom-owo-mux"
    cat > "${custom_bin}" <<'BIN'
#!/usr/bin/env bash
echo "custom-override-bin"
BIN
    chmod +x "${custom_bin}"

    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
    OWO_MUX_BIN="${custom_bin}" \
    OWO_MUX_PLAY_KIT_DIR="${fake_play_kit}" \
    OWO_MUX_INSTALL_BIN="${fake_install}" \
        "${REPO_ROOT}/scripts/ship.sh" --no-build >/dev/null

    assert_eq "$("${fake_play_kit}/owo-mux")" "custom-override-bin" "OWO_MUX_BIN override"

    local status=0 err_msg=""
    err_msg="$(
        OWO_MUX_TMPDIR="${dir}/untouched-tmp" \
        OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
        OWO_MUX_BIN="${dir}/missing-binary" \
        OWO_MUX_PLAY_KIT_DIR="${dir}/untouched-play-kit" \
        OWO_MUX_INSTALL_BIN="${dir}/untouched-install/owo-mux" \
            "${REPO_ROOT}/scripts/ship.sh" --no-build 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "missing binary exit code"
    grep -Fq "not found or not executable" <<<"${err_msg}"
    if [[ -e "${dir}/untouched-play-kit" || -e "${dir}/untouched-tmp" ]]; then
        echo "  expected failed preflight check to leave play-kit and tmp untouched" >&2
        return 1
    fi

    status=0
    err_msg="$("${REPO_ROOT}/scripts/ship.sh" --unknown-flag 2>&1)" || status=$?
    assert_eq "${status}" "2" "unknown flag exit code"
    grep -Fq "unknown argument: --unknown-flag" <<<"${err_msg}"
}

test_ship_apple_m1_rustflags_and_precompiled_metal_probe() {
    local dir="$1"
    local fake_target="${dir}/target"
    local fake_bin_dir="${dir}/bin"
    local cargo_log="${dir}/cargo.log"
    mkdir -p "${fake_target}/release" "${fake_bin_dir}"

    cat > "${fake_bin_dir}/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf '%s|RUSTFLAGS=%s\n' "\$*" "\${RUSTFLAGS:-}" >> "${cargo_log}"
if [[ "\${1:-}" == "build" ]]; then
    cat > "${fake_target}/release/owo-mux" <<'BIN'
#!/usr/bin/env bash
echo "owo-mux-metal"
BIN
    chmod +x "${fake_target}/release/owo-mux"
    exit 0
fi
if [[ "\${1:-}" == "metadata" ]]; then
    printf '{"target_directory":"%s"}\n' "${fake_target}"
    exit 0
fi
exit 1
EOF
    chmod +x "${fake_bin_dir}/cargo"

    cat > "${fake_bin_dir}/xcrun-ok" <<'EOF'
#!/usr/bin/env bash
if [[ "$*" == "-sdk macosx metal --version" ]]; then
    echo "Apple metal version 32023.850"
    exit 0
fi
if [[ "$*" == "-sdk macosx -f metallib" ]]; then
    echo "/Applications/Xcode.app/Contents/Developer/Toolchains/Metal.xctoolchain/usr/bin/metallib"
    exit 0
fi
exit 1
EOF
    chmod +x "${fake_bin_dir}/xcrun-ok"

    cat > "${fake_bin_dir}/xcrun-missing" <<'EOF'
#!/usr/bin/env bash
echo "error: cannot execute tool 'metal' due to missing Metal Toolchain" >&2
exit 72
EOF
    chmod +x "${fake_bin_dir}/xcrun-missing"

    # 1. With functional Metal Toolchain and unset RUSTFLAGS: uses apple-m1 + scoped --no-default-features.
    env -u RUSTFLAGS \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
    OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
    OWO_MUX_XCRUN_BIN="${fake_bin_dir}/xcrun-ok" \
    OWO_MUX_PLAY_KIT_DIR="${dir}/play-kit-1" \
    OWO_MUX_INSTALL_BIN="${dir}/install-1/owo-mux" \
        "${REPO_ROOT}/scripts/ship.sh" >/dev/null

    grep -Fq "build --release -p owo-mux-app --no-default-features --bin owo-mux|RUSTFLAGS=-C target-cpu=apple-m1" "${cargo_log}"

    # 2. Caller RUSTFLAGS override is preserved and missing Metal Toolchain warns & falls back cleanly.
    local warn_out=""
    warn_out="$(
        RUSTFLAGS="-C target-cpu=apple-m2" \
        OWO_MUX_TMPDIR="${dir}/tmp" \
        OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
        OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
        OWO_MUX_XCRUN_BIN="${fake_bin_dir}/xcrun-missing" \
        OWO_MUX_PLAY_KIT_DIR="${dir}/play-kit-2" \
        OWO_MUX_INSTALL_BIN="${dir}/install-2/owo-mux" \
            "${REPO_ROOT}/scripts/ship.sh" 2>&1 >/dev/null
    )"
    grep -Fq "MetalToolchain" <<<"${warn_out}"
    grep -Fq "build --release --bin owo-mux|RUSTFLAGS=-C target-cpu=apple-m2" "${cargo_log}"

    # 3. Explicit OWO_MUX_PRECOMPILED_SHADERS=0 forces runtime-shaders even when Metal Toolchain works.
    env -u RUSTFLAGS \
    OWO_MUX_TMPDIR="${dir}/tmp" \
    OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
    OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
    OWO_MUX_XCRUN_BIN="${fake_bin_dir}/xcrun-ok" \
    OWO_MUX_PRECOMPILED_SHADERS=0 \
    OWO_MUX_PLAY_KIT_DIR="${dir}/play-kit-3" \
    OWO_MUX_INSTALL_BIN="${dir}/install-3/owo-mux" \
        "${REPO_ROOT}/scripts/ship.sh" >/dev/null

    grep -Fq "build --release --bin owo-mux|RUSTFLAGS=-C target-cpu=apple-m1" "${cargo_log}"

    # 4. Invalid OWO_MUX_PRECOMPILED_SHADERS exits 2 without side effects.
    local status=0 err_out=""
    err_out="$(
        OWO_MUX_TMPDIR="${dir}/invalid-tmp" \
        OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
        OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
        OWO_MUX_PRECOMPILED_SHADERS=bogus \
        OWO_MUX_PLAY_KIT_DIR="${dir}/invalid-play-kit" \
        OWO_MUX_INSTALL_BIN="${dir}/invalid-install/owo-mux" \
            "${REPO_ROOT}/scripts/ship.sh" 2>&1
    )" || status=$?
    assert_eq "${status}" "2" "invalid precompiled shader mode exit code"
    grep -Fq "invalid OWO_MUX_PRECOMPILED_SHADERS=bogus" <<<"${err_out}"

    # 5. Strict OWO_MUX_PRECOMPILED_SHADERS=1 fails preflight when Metal Toolchain is absent.
    status=0
    err_out="$(
        OWO_MUX_TMPDIR="${dir}/strict-tmp" \
        OWO_MUX_REPO_ROOT="${REPO_ROOT}" \
        OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo" \
        OWO_MUX_XCRUN_BIN="${fake_bin_dir}/xcrun-missing" \
        OWO_MUX_PRECOMPILED_SHADERS=1 \
        OWO_MUX_PLAY_KIT_DIR="${dir}/strict-play-kit" \
        OWO_MUX_INSTALL_BIN="${dir}/strict-install/owo-mux" \
            "${REPO_ROOT}/scripts/ship.sh" 2>&1
    )" || status=$?
    assert_eq "${status}" "1" "strict precompiled shader missing toolchain exit code"
    grep -Fq "MetalToolchain" <<<"${err_out}"
    if [[ -e "${dir}/strict-play-kit" || -e "${dir}/strict-tmp" ]]; then
        echo "  expected failed strict precompiled shader check to leave dirs untouched" >&2
        return 1
    fi
}

test_bench_runtime_macos_behavioral() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local real_home="${dir}/real-home"
    local bench_tmp="${dir}/bench-tmp"
    local quit_log="${dir}/quit.log"
    mkdir -p "${fake_bin_dir}" "${real_home}" "${bench_tmp}"

    # 1. guide prints pgrep -nx owo-mux and succeeds without requiring temp dirs.
    local guide_out
    guide_out="$("${REPO_ROOT}/scripts/bench-runtime-macos.sh" guide --bin "/tmp/mock/owo-mux")"
    grep -Fq "pgrep -nx owo-mux" <<<"${guide_out}"

    # 2. Missing option values and invalid labels exit 2 cleanly.
    local status=0 err_out=""
    err_out="$("${REPO_ROOT}/scripts/bench-runtime-macos.sh" idle --pid 2>&1)" || status=$?
    assert_eq "${status}" "2" "missing --pid value exit code"
    grep -Fq -- "--pid requires a value" <<<"${err_out}"

    status=0
    err_out="$("${REPO_ROOT}/scripts/bench-runtime-macos.sh" idle --pid "$$" --label bogus 2>&1)" || status=$?
    assert_eq "${status}" "2" "invalid --label exit code"
    grep -Fq -- "--label must be visible or occluded" <<<"${err_out}"

    # 3. startup isolates HOME (never writes real HOME), emits valid JSON, sends ctl quit, and cleans up.
    cat > "${fake_bin_dir}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--socket" ]]; then
    sock="\${2}"
    printf '%s\n' "\${HOME}" > "\${sock}.home"
    touch "\${sock}.ready"
    while [[ -e "\${sock}.ready" ]]; do
        sleep 0.02
    done
    exit 0
fi
if [[ "\${1:-}" == "health" && "\${2:-}" == "--socket" ]]; then
    sock="\${3}"
    if [[ -e "\${sock}.ready" ]]; then
        echo '{"status":"ok"}'
        exit 0
    fi
    exit 1
fi
if [[ "\${1:-}" == "ctl" && "\${2:-}" == "--socket" && "\${4:-}" == "quit" ]]; then
    sock="\${3}"
    cp "\${sock}.home" "${quit_log}"
    rm -f "\${sock}.ready"
    exit 0
fi
exit 2
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    local startup_json
    startup_json="$(
        HOME="${real_home}" \
        OWO_MUX_TMPDIR="${bench_tmp}" \
            "${REPO_ROOT}/scripts/bench-runtime-macos.sh" startup --bin "${fake_bin_dir}/owo-mux" --timeout-secs 5
    )"
    python3 -I - "${startup_json}" "${fake_bin_dir}/owo-mux" "${real_home}" "${quit_log}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert data["mode"] == "startup", data
assert data["binary"] == sys.argv[2], data
assert isinstance(data["startup_to_health_ok_ms"], (int, float)) and data["startup_to_health_ok_ms"] >= 0, data
isolated_home = open(sys.argv[4], encoding="utf-8").read().strip()
assert isolated_home != sys.argv[3] and isolated_home.endswith("/home"), isolated_home
PY
    if [[ -n "$(ls -A "${bench_tmp}")" ]]; then
        echo "  expected startup temp dir to be cleaned up, found leftovers in ${bench_tmp}" >&2
        return 1
    fi

    # 4. idle computes per-second IDLEW deltas from cumulative top snapshots (supporting K units and - suffix).
    cat > "${fake_bin_dir}/top" <<'EOF'
#!/usr/bin/env bash
pid=""
while [[ $# -gt 0 ]]; do
    if [[ "$1" == "-pid" ]]; then
        pid="$2"
        shift 2
    else
        shift
    fi
done
cat <<OUT
PID   %CPU IDLEW  POWER MEM
${pid}  1.2  1000+  0.5  42M
${pid}* 0.4  1005-  0.2  42M
${pid}  0.6  1.01K  0.3  43M
OUT
EOF
    chmod +x "${fake_bin_dir}/top"

    local idle_json
    idle_json="$(
        OWO_MUX_TOP_BIN="${fake_bin_dir}/top" \
            "${REPO_ROOT}/scripts/bench-runtime-macos.sh" idle --pid "$$" --label occluded --samples 2
    )"
    python3 -I - "${idle_json}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert data["mode"] == "idle-occluded", data
assert data["samples"] == 2, data
# Cumulative IDLEW: 1000 -> 1005 (+5) -> 1010 (+5)
assert data["idle_wakeups_per_sec"]["median"] == 5.0, data
assert data["idle_wakeups_per_sec"]["max"] == 5, data
assert data["mem_last"] == "43M", data
PY
}

test_restore_sessions_snapshot_ctl_authoritative_ignores_stale_and_default_tmux() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local sessions_file="${dir}/sessions.json"
    local out_file="${dir}/out/snapshot.json"
    local tmux_log="${dir}/tmux.log"
    mkdir -p "${fake_bin_dir}"

    cat > "${fake_bin_dir}/owo-mux" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "ctl" && "${2:-}" == "sessions" && "${3:-}" == "list" ]]; then
    cat <<'JSON'
{
  "active_session_id": 1,
  "sessions": [
    {
      "session_id": 1,
      "title": "Agent Alpha",
      "host_id": "local",
      "working_directory": "/workspace/owo-mux",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 2,
      "title": "DevBox Build",
      "host_id": "devbox",
      "working_directory": "/workspace",
      "tmux_pane_id": "%7"
    }
  ]
}
JSON
    exit 0
fi
exit 2
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    cat > "${sessions_file}" <<'JSON'
{
  "sessions": [
    {
      "session_id": 1,
      "title": "Old Title Should Lose To Ctl",
      "host_id": "local",
      "working_directory": "/workspace/owo-mux",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 9,
      "title": "Stale Pre-Quit Session Must Be Ignored",
      "host_id": "local",
      "working_directory": "/home/user/stale"
    }
  ]
}
JSON

    cat > "${fake_bin_dir}/tmux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "\$*" >> "${tmux_log}"
if [[ "\${1:-}" == "-u" && "\${2:-}" == "-L" && "\${3:-}" == "owo-mux-local" ]]; then
    printf '%%1\tzsh-window\t/workspace/owo-mux\tclaude\t0\n'
    printf '%%2\tExtra Local Pane\t/workspace/owo-mux\tagy\t0\n'
    exit 0
fi
printf '%%99\tpersonal-default-server\t/home/user\tzsh\t0\n'
EOF
    chmod +x "${fake_bin_dir}/tmux"

    local stdout_json
    stdout_json="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --out "${out_file}" \
        --sessions-file "${sessions_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux" \
        --tmux "${fake_bin_dir}/tmux")"

    assert_file_exists "${out_file}"
    assert_eq "$(stat -f '%Lp' "${out_file}")" "600" "snapshot permissions"

    python3 -I - "${out_file}" "${stdout_json}" "${tmux_log}" <<'PY'
import json, os, sys

file_data = json.loads(open(sys.argv[1], encoding="utf-8").read())
stdout_data = json.loads(sys.argv[2])
assert file_data == stdout_data, "stdout and --out JSON must match"
assert file_data["schema_version"] == 1
assert file_data["sources"] == ["ctl"], f"expected authoritative ctl source only, got {file_data['sources']}"
sessions = file_data["sessions"]
assert len(sessions) == 2, f"expected 2 authoritative ctl sessions, got {len(sessions)}: {sessions}"
assert not any(s["title"] == "Stale Pre-Quit Session Must Be Ignored" for s in sessions), sessions
assert not any(s["tmux_pane_id"] == "%99" for s in sessions), sessions
assert not os.path.exists(sys.argv[3]), "tmux should not be queried when ctl sessions list succeeds"

by_pane = {s["tmux_pane_id"]: s for s in sessions if s["tmux_pane_id"]}
assert by_pane["%1"]["host_id"] == "local"
assert by_pane["%1"]["title"] == "Agent Alpha"
assert by_pane["%7"]["host_id"] == "devbox"
assert by_pane["%7"]["title"] == "DevBox Build"
PY
}

test_restore_sessions_snapshot_fallback_reads_config_local_id_and_filters_dead_panes() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local xdg_dir="${dir}/xdg"
    local tmux_log="${dir}/tmux.log"
    mkdir -p "${fake_bin_dir}" "${xdg_dir}/owo"

    cat > "${xdg_dir}/owo/mux.toml" <<'TOML'
[local]
id = "studio-box"
label = "Mac Studio"
tmux_socket = "custom-local-sock"
tmux_session = "custom-local-sess"
TOML

    cat > "${fake_bin_dir}/owo-mux" <<'EOF'
#!/usr/bin/env bash
echo "error: OwO Mux control socket unavailable" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    cat > "${fake_bin_dir}/tmux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "\$*" >> "${tmux_log}"
if [[ "\${1:-}" == "-u" && "\${2:-}" == "-L" && "\${3:-}" == "custom-local-sock" ]]; then
    [[ "\${4:-}" == "list-panes" && "\${5:-}" == "-s" && "\${6:-}" == "-t" && "\${7:-}" == "=custom-local-sess" ]]
    printf '%%1\tlive-agent\t/workspace/owo-mux\tclaude\t0\n'
    printf '%%2\tlive-agent\t/workspace/owo-mux\tagy\t0\n'
    printf '%%3\tdead-shell\t/workspace/owo-mux\tzsh\t1\n'
    exit 0
fi
echo "unexpected default-server tmux query: \$*" >&2
exit 99
EOF
    chmod +x "${fake_bin_dir}/tmux"

    local out
    out="$(
        XDG_CONFIG_HOME="${xdg_dir}" \
        OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
            "${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
            --owo-mux "${fake_bin_dir}/owo-mux" \
            --tmux "${fake_bin_dir}/tmux"
    )"

    python3 -I - "${out}" "${tmux_log}" <<'PY'
import json, sys

data = json.loads(sys.argv[1])
sessions = data["sessions"]
assert len(sessions) == 2, f"expected 2 live panes (filtering dead pane %3), got {sessions}"
assert all(s["host_id"] == "studio-box" for s in sessions), f"expected [local].id studio-box, got {sessions}"
pane_ids = [s["tmux_pane_id"] for s in sessions]
assert pane_ids == ["%1", "%2"], f"expected live panes %1 and %2 only, got {pane_ids}"
tmux_calls = open(sys.argv[2], encoding="utf-8").read().splitlines()
assert len(tmux_calls) == 1, f"expected only isolated local tmux query (no default server), got {tmux_calls}"
assert "#{pane_dead}" in tmux_calls[0], tmux_calls[0]
PY
}

test_restore_sessions_snapshot_fallback_and_corrupt_error() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local sessions_file="${dir}/sessions.json"
    mkdir -p "${fake_bin_dir}"

    cat > "${fake_bin_dir}/owo-mux" <<'EOF'
#!/usr/bin/env bash
echo "error: unknown argument for owo-mux: ctl" >&2
exit 2
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
echo "no server running on /private/tmp/tmux-501/default" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    cat > "${sessions_file}" <<'JSON'
[{"host_id": "local", "title": "Fallback Session", "working_directory": "/workspace"}]
JSON

    local out
    out="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --sessions-file "${sessions_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux" \
        --tmux "${fake_bin_dir}/tmux")"

    python3 -I - "${out}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert len(data["sessions"]) == 1
assert data["sessions"][0]["title"] == "Fallback Session"
assert any("ctl unsupported" in w for w in data["warnings"]), data["warnings"]
PY

    printf '{not valid json' > "${sessions_file}"
    local status=0 err_out=""
    err_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --sessions-file "${sessions_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux" \
        --tmux "${fake_bin_dir}/tmux" 2>&1)" || status=$?
    assert_eq "${status}" "1" "corrupt sessions.json exit code"
    python3 -I - "${err_out}" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["code"] == "invalid_sessions_file", payload
PY

    status=0
    err_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --sessions-file "${dir}/explicit-missing.json" \
        --owo-mux "${fake_bin_dir}/owo-mux" \
        --tmux "${fake_bin_dir}/tmux" 2>&1)" || status=$?
    assert_eq "${status}" "1" "explicit missing --sessions-file exit code"
    python3 -I - "${err_out}" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["code"] == "sessions_file_not_found", payload
PY
}

test_restore_sessions_restore_creates_missing_and_is_idempotent() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local state_file="${dir}/live.json"
    local create_log="${dir}/create.log"
    local snapshot_file="${dir}/snapshot.json"
    local helper_py="${dir}/mock_ctl.py"
    mkdir -p "${fake_bin_dir}"
    write_mock_ctl_create_helper "${helper_py}"

    cat > "${state_file}" <<'JSON'
{
  "sessions": [
    {
      "session_id": 10,
      "host_id": "local",
      "title": "Parallel Agent",
      "working_directory": "/workspace/a",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 11,
      "host_id": "devbox",
      "title": "Live By Tuple",
      "working_directory": "/workspace/b/"
    }
  ]
}
JSON

    cat > "${snapshot_file}" <<'JSON'
{
  "schema_version": 1,
  "sessions": [
    {
      "host_id": "local",
      "title": "Parallel Agent",
      "working_directory": "/workspace/a",
      "tmux_pane_id": "%1"
    },
    {
      "host_id": "local",
      "title": "Parallel Agent",
      "working_directory": "/workspace/a",
      "tmux_pane_id": "%2"
    },
    {
      "host_id": "devbox",
      "title": "Live By Tuple",
      "working_directory": "/workspace/b"
    },
    {
      "host_id": "local",
      "title": "Needs Restore",
      "working_directory": "/workspace/c"
    }
  ]
}
JSON

    cat > "${fake_bin_dir}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec python3 -I "${helper_py}" "${state_file}" "${create_log}" "\$@"
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    local first_out second_out
    first_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${snapshot_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux")"

    python3 -I - "${first_out}" "${create_log}" <<'PY'
import json, sys
res = json.loads(sys.argv[1])
assert len(res["discovered"]) == 4, res
assert len(res["already_running"]) == 2, res
# Both %2 (distinct pane in same repo) and "Needs Restore" must be created!
assert len(res["restored"]) == 2, res
titles = [r["title"] for r in res["restored"]]
assert titles == ["Parallel Agent", "Needs Restore"], titles
assert len(res["skipped"]) == 0, res
assert len(res["errors"]) == 0, res
lines = open(sys.argv[2], encoding="utf-8").read().strip().splitlines()
assert len(lines) == 2, lines
PY

    second_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${snapshot_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux")"

    python3 -I - "${second_out}" "${create_log}" <<'PY'
import json, sys
res = json.loads(sys.argv[1])
assert len(res["already_running"]) == 4, res
assert len(res["restored"]) == 0, res
lines = open(sys.argv[2], encoding="utf-8").read().strip().splitlines()
assert len(lines) == 2, f"expected idempotent restore with 0 new creates, got {lines}"
PY

    local status=0 err_out=""
    err_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${dir}/does-not-exist.json" \
        --owo-mux "${fake_bin_dir}/owo-mux" 2>&1)" || status=$?
    assert_eq "${status}" "1" "missing snapshot exit code"
    python3 -I - "${err_out}" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["code"] == "snapshot_not_found", payload
PY
}

test_restore_sessions_cross_restart_shifted_session_id_and_ephemeral_title_drift() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local state_file="${dir}/live.json"
    local create_log="${dir}/create.log"
    local snapshot_file="${dir}/snapshot.json"
    local helper_py="${dir}/mock_ctl.py"
    mkdir -p "${fake_bin_dir}"
    write_mock_ctl_create_helper "${helper_py}"

    # Post-restart live state: same tmux panes with shifted sequential session_ids,
    # plus 1 ephemeral PTY session whose OSC title drifted from "blog — claude" to "zsh".
    cat > "${state_file}" <<'JSON'
{
  "sessions": [
    {
      "session_id": 4,
      "host_id": "local",
      "title": "Renamed After Adopt",
      "working_directory": "/workspace/owo-mux",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 5,
      "host_id": "devbox",
      "title": "DevBox Build",
      "working_directory": "/workspace",
      "tmux_pane_id": "%7"
    },
    {
      "session_id": 6,
      "host_id": "local",
      "title": "zsh",
      "working_directory": "/workspace/docs"
    }
  ]
}
JSON

    cat > "${snapshot_file}" <<'JSON'
{
  "schema_version": 1,
  "sessions": [
    {
      "session_id": 1,
      "host_id": "local",
      "title": "Agent Alpha",
      "working_directory": "/workspace/owo-mux",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 2,
      "host_id": "devbox",
      "title": "DevBox Build",
      "working_directory": "/workspace",
      "tmux_pane_id": "%7"
    },
    {
      "session_id": 3,
      "host_id": "local",
      "title": "blog — claude",
      "working_directory": "/workspace/docs"
    }
  ]
}
JSON

    cat > "${fake_bin_dir}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec python3 -I "${helper_py}" "${state_file}" "${create_log}" "\$@"
EOF
    chmod +x "${fake_bin_dir}/owo-mux"

    local out
    out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${snapshot_file}" \
        --owo-mux "${fake_bin_dir}/owo-mux")"

    python3 -I - "${out}" "${create_log}" <<'PY'
import json, os, sys
res = json.loads(sys.argv[1])
assert len(res["discovered"]) == 3, res
assert len(res["already_running"]) == 3, f"expected all 3 matched without duplicates, got {res}"
assert len(res["restored"]) == 0, f"expected 0 duplicates created, got {res}"
assert not os.path.exists(sys.argv[2]), "ctl sessions create must not be called"
PY

    # Opposite boundary (PROG-020): when snapshot has 2 ephemeral sessions in the same (host, cwd)
    # and live has only 1 drifted session (count mismatch 1 < 2), relaxed fallback must not drop the missing session.
    local count_mismatch_state="${dir}/live-mismatch.json"
    local count_mismatch_snap="${dir}/snap-mismatch.json"
    local count_mismatch_log="${dir}/create-mismatch.log"
    cat > "${count_mismatch_state}" <<'JSON'
{
  "sessions": [
    {"session_id": 20, "host_id": "local", "title": "zsh", "working_directory": "/workspace/docs"}
  ]
}
JSON
    cat > "${count_mismatch_snap}" <<'JSON'
{
  "schema_version": 1,
  "sessions": [
    {"session_id": 1, "host_id": "local", "title": "blog — claude", "working_directory": "/workspace/docs"},
    {"session_id": 2, "host_id": "local", "title": "blog — codex", "working_directory": "/workspace/docs"}
  ]
}
JSON
    cat > "${fake_bin_dir}/owo-mux-mismatch" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec python3 -I "${helper_py}" "${count_mismatch_state}" "${count_mismatch_log}" "\$@"
EOF
    chmod +x "${fake_bin_dir}/owo-mux-mismatch"

    local mismatch_out
    mismatch_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${count_mismatch_snap}" \
        --owo-mux "${fake_bin_dir}/owo-mux-mismatch")"
    python3 -I - "${mismatch_out}" <<'PY'
import json, sys
res = json.loads(sys.argv[1])
assert len(res["restored"]) == 2, f"expected count mismatch to refuse relaxed matching, got {res}"
PY
}

test_update_from_remote_full_flow_and_auto_restore_without_flag() {
    local dir="$1"
    local play_kit="${dir}/remote-play-kit"
    local install_dir="${dir}/install-root/owo-mux"
    local local_bin="${dir}/local-bin/owo-mux"
    local cargo_bin="${dir}/cargo-bin/owo-mux"
    local snapshot_file="${dir}/app-support/last-update-sessions.json"
    local state_dir="${dir}/mock-state"
    local event_log="${dir}/events.log"
    local helper_py="${dir}/mock_ctl.py"
    local symlink_update="${dir}/local-bin/owo-mux-update"
    mkdir -p "${play_kit}" "${install_dir}" "${dir}/cargo-bin" "${dir}/local-bin" "${state_dir}"
    ln -s "${REPO_ROOT}/scripts/update-from-remote.sh" "${symlink_update}"
    write_mock_ctl_create_helper "${helper_py}"

    printf 'sha=1234567890abcdef1234567890abcdef12345678\nshort_sha=1234567\nbuilt_at=2026-12-01T19:00:00Z\n' > "${play_kit}/VERSION"
    printf 'running\n' > "${state_dir}/daemon-state"
    cat > "${state_dir}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 1, "host_id": "local", "title": "Main Agent", "working_directory": "/workspace/owo-mux", "tmux_pane_id": "%1"},
    {"session_id": 2, "host_id": "local", "title": "Docs Agent", "working_directory": "/workspace/docs"}
  ]
}
JSON

    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
LOG="${event_log}"
cmd="\${1:-}"
if [[ -z "\${cmd}" || "\${cmd}" == "--allow-orchestrate" || "\${cmd}" == "--socket" ]]; then
    echo "launch-new-binary:\$*" >> "\${LOG}"
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    # Simulate 1 auto-reattached pane + 1 fresh default shell (same count=2, but Docs Agent is missing!).
    cat > "\${STATE_DIR}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 1, "host_id": "local", "title": "Main Agent", "working_directory": "/workspace/owo-mux", "tmux_pane_id": "%1"},
    {"session_id": 99, "host_id": "local", "title": "zsh", "working_directory": "/home/user"}
  ]
}
JSON
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
        echo '{"status":"ok","pid":888888,"allow_orchestrate":true}'
        exit 0
    fi
    echo '{"status":"not_running"}'
    exit 1
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "quit" ]]; then
    echo "ctl-quit" >> "\${LOG}"
    printf 'stopped\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "state" ]]; then
    echo '{"tmux_hosts_synced":true}'
    echo "diagnostic warning on stderr" >&2
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" ]]; then
    exec python3 -I "${helper_py}" "\${STATE_DIR}/live-sessions.json" "\${LOG}" "\$@"
fi
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"
    cp "${play_kit}/owo-mux" "${install_dir}/owo-mux"
    cp "${play_kit}/owo-mux" "${cargo_bin}"

    # Simulate a live `owo-mux mcp` process staying alive throughout quit/relaunch!
    local fake_bin_dir="${dir}/fake-sys-bin"
    mkdir -p "${fake_bin_dir}"
    cat > "${fake_bin_dir}/ps" <<EOF
#!/usr/bin/env bash
printf '777777 /home/user/.local/bin/owo-mux mcp\n'
st="\$(cat "${state_dir}/daemon-state" 2>/dev/null || echo stopped)"
if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
    printf '888888 %s/owo-mux --allow-orchestrate\n' "${install_dir}"
fi
EOF
    chmod +x "${fake_bin_dir}/ps"

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
echo "no server running" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    # Run WITHOUT --restore, invoked through symlink, verifying auto-restore catches missing Docs Agent
    # even when live_count == snapshot_count == 2, preserves --allow-orchestrate, ignores owo-mux mcp,
    # and does not create $PATH symlinks at ~/.local/bin/owo-mux or ~/.cargo/bin/owo-mux!
    local fake_home="${dir}/fake-home"
    mkdir -p "${fake_home}"
    HOME="${fake_home}" \
    OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
    OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
    OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
    OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
        "${symlink_update}" \
        --source "${play_kit}/" \
        --dest "${install_dir}" >/dev/null

    assert_file_exists "${snapshot_file}"
    if [[ -e "${fake_home}/.local/bin/owo-mux" || -L "${fake_home}/.local/bin/owo-mux" ]]; then
        echo "  expected update-from-remote.sh not to create ~/.local/bin/owo-mux (One-CLI)" >&2
        return 1
    fi
    if [[ -e "${fake_home}/.cargo/bin/owo-mux" || -L "${fake_home}/.cargo/bin/owo-mux" ]]; then
        echo "  expected update-from-remote.sh not to create ~/.cargo/bin/owo-mux (One-CLI)" >&2
        return 1
    fi

    python3 -I - "${snapshot_file}" "${event_log}" "${state_dir}/live-sessions.json" <<'PY'
import json, sys
snap = json.loads(open(sys.argv[1], encoding="utf-8").read())
assert len(snap["sessions"]) == 2, snap
events = open(sys.argv[2], encoding="utf-8").read().splitlines()
assert "ctl-quit" in events, events
assert any(e == "launch-new-binary:--allow-orchestrate" for e in events), events
assert events.index("ctl-quit") < next(i for i, e in enumerate(events) if e.startswith("launch-new-binary")), events
creates = [e for e in events if e.startswith("ctl-create:")]
assert len(creates) == 1 and "Docs Agent" in creates[0], creates
live = json.loads(open(sys.argv[3], encoding="utf-8").read())
assert len(live["sessions"]) == 3, live
PY
}

test_update_from_remote_no_restart_sigterm_and_snapshot_preservation() {
    local dir="$1"
    local play_kit="${dir}/remote-play-kit"
    local install_dir="${dir}/install-root/owo-mux"
    local local_bin="${dir}/local-bin/owo-mux"
    local snapshot_file="${dir}/app-support/last-update-sessions.json"
    local launched_flag="${dir}/launched"
    mkdir -p "${play_kit}" "${install_dir}" "$(dirname "${snapshot_file}")"

    # Pre-seed a non-empty snapshot so we can prove --no-restart leaves it untouched
    # while a 0-session restart overwrites it with an empty snapshot instead of resurrecting stale sessions.
    cat > "${snapshot_file}" <<'JSON'
{"schema_version": 1, "sessions": [{"host_id": "local", "title": "Saved Before Crash", "working_directory": "/workspace"}]}
JSON

    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "health" ]]; then
    if [[ -f "${launched_flag}" ]]; then
        echo '{"status":"ok"}'
        exit 0
    fi
    echo '{"status":"not_running"}'
    exit 1
fi
if [[ -z "\${1:-}" ]]; then
    touch "${launched_flag}"
    exit 0
fi
echo "error: unknown argument for owo-mux: ctl" >&2
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"

    local fake_bin_dir="${dir}/fake-sys-bin"
    mkdir -p "${fake_bin_dir}"
    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
echo "no server running" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    # 1. --no-restart pulls without creating $PATH symlinks, launching, or overwriting snapshot.
    local fake_home="${dir}/fake-home"
    mkdir -p "${fake_home}"
    HOME="${fake_home}" \
    OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
    OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
    OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
        "${REPO_ROOT}/scripts/update-from-remote.sh" \
        --no-restart \
        --source "${play_kit}/" \
        --dest "${install_dir}" >/dev/null

    assert_file_exists "${install_dir}/owo-mux"
    if [[ -e "${fake_home}/.local/bin/owo-mux" || -L "${fake_home}/.local/bin/owo-mux" ]]; then
        echo "  expected --no-restart not to create ~/.local/bin/owo-mux (One-CLI)" >&2
        return 1
    fi
    if [[ -f "${launched_flag}" ]]; then
        echo "  expected --no-restart not to launch owo-mux" >&2
        return 1
    fi
    grep -Fq "Saved Before Crash" "${snapshot_file}"

    # 2. Graceful SIGTERM fallback stops GUI dummy PID, leaves MCP dummy PID alive,
    # and overwrites stale snapshot with empty snapshot when 0 live sessions are open (never resurrecting old sessions).
    sleep 30 &
    local gui_pid=$!
    sleep 30 &
    local mcp_pid=$!
    # shellcheck disable=SC2064 # expand the pids now; they are locals
    trap "kill ${gui_pid} ${mcp_pid} 2>/dev/null || true" EXIT

    cat > "${fake_bin_dir}/ps" <<EOF
#!/usr/bin/env bash
if kill -0 "${gui_pid}" 2>/dev/null; then
    printf '%s /home/user/.local/share/owo-mux/owo-mux\n' "${gui_pid}"
fi
if kill -0 "${mcp_pid}" 2>/dev/null; then
    printf '%s /home/user/.local/bin/owo-mux mcp\n' "${mcp_pid}"
fi
EOF
    chmod +x "${fake_bin_dir}/ps"

    OWO_MUX_LOCAL_BIN="${local_bin}" \
    OWO_MUX_CARGO_BIN_LINK="${dir}/nonexistent-cargo/owo-mux" \
    OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
    OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
    OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
    OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
    OWO_MUX_QUIT_TIMEOUT_SECS=5 \
    OWO_MUX_HEALTH_TIMEOUT_SECS=5 \
        "${REPO_ROOT}/scripts/update-from-remote.sh" \
        --source "${play_kit}/" \
        --dest "${install_dir}" >/dev/null

    if kill -0 "${gui_pid}" 2>/dev/null; then
        echo "  expected GUI dummy process ${gui_pid} to be stopped via SIGTERM" >&2
        return 1
    fi
    if ! kill -0 "${mcp_pid}" 2>/dev/null; then
        echo "  expected MCP dummy process ${mcp_pid} to remain alive untouched" >&2
        return 1
    fi
    assert_file_exists "${launched_flag}"
    python3 -I - "${snapshot_file}" <<'PY'
import json, sys
snap = json.loads(open(sys.argv[1], encoding="utf-8").read())
assert snap["sessions"] == [], f"expected empty snapshot when 0 live sessions open, got {snap}"
PY
}

test_update_from_remote_waits_for_tmux_hosts_synced_before_restore() {
    local dir="$1"
    local play_kit="${dir}/remote-play-kit"
    local install_dir="${dir}/install-root/owo-mux"
    local local_bin="${dir}/local-bin/owo-mux"
    local snapshot_file="${dir}/app-support/last-update-sessions.json"
    local state_dir="${dir}/mock-state"
    local event_log="${dir}/events.log"
    local helper_py="${dir}/mock_ctl.py"
    mkdir -p "${play_kit}" "${install_dir}" "${dir}/local-bin" "${state_dir}"
    write_mock_ctl_create_helper "${helper_py}"

    printf 'sha=abcdefabcdefabcdefabcdefabcdefabcdefabcd\nshort_sha=abcdefa\nbuilt_at=2026-12-02T19:00:00Z\n' > "${play_kit}/VERSION"
    printf 'running\n' > "${state_dir}/daemon-state"
    printf '0\n' > "${state_dir}/state-polls"
    cat > "${state_dir}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 1, "host_id": "local", "title": "Local Agent", "working_directory": "/workspace/owo-mux", "tmux_pane_id": "%1"},
    {"session_id": 2, "host_id": "devbox", "title": "Remote Agent", "working_directory": "/workspace", "tmux_pane_id": "%7"}
  ]
}
JSON

    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
LOG="${event_log}"
cmd="\${1:-}"
if [[ -z "\${cmd}" || "\${cmd}" == "--allow-orchestrate" || "\${cmd}" == "--socket" ]]; then
    echo "launch-new" >> "\${LOG}"
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    printf '0\n' > "\${STATE_DIR}/state-polls"
    # Immediately after startup, async tmux workers have NOT yet adopted panes.
    cat > "\${STATE_DIR}/live-sessions.json" <<'JSON'
{"sessions": []}
JSON
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
        echo '{"status":"ok","pid":888888,"allow_orchestrate":false}'
        exit 0
    fi
    echo '{"status":"not_running"}'
    exit 1
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "quit" ]]; then
    echo "ctl-quit" >> "\${LOG}"
    printf 'stopped\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "state" ]]; then
    polls="\$(cat "\${STATE_DIR}/state-polls")"
    polls=\$((polls + 1))
    printf '%s\n' "\${polls}" > "\${STATE_DIR}/state-polls"
    echo "ctl-state:\${polls}" >> "\${LOG}"
    if (( polls < 3 )); then
        echo '{"tmux_hosts_synced":false}'
        exit 0
    fi
    # On poll 3, both local and remote tmux panes finish adoption with shifted session_ids.
    cat > "\${STATE_DIR}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 10, "host_id": "devbox", "title": "Remote Agent", "working_directory": "/workspace", "tmux_pane_id": "%7"},
    {"session_id": 11, "host_id": "local", "title": "Local Agent", "working_directory": "/workspace/owo-mux", "tmux_pane_id": "%1"}
  ]
}
JSON
    echo '{"tmux_hosts_synced":true}'
    echo "diagnostic warning on stderr" >&2
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" ]]; then
    echo "ctl-sessions:\${3:-}" >> "\${LOG}"
    exec python3 -I "${helper_py}" "\${STATE_DIR}/live-sessions.json" "\${LOG}" "\$@"
fi
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"
    cp "${play_kit}/owo-mux" "${install_dir}/owo-mux"

    local fake_bin_dir="${dir}/fake-sys-bin"
    mkdir -p "${fake_bin_dir}"
    cat > "${fake_bin_dir}/ps" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
    chmod +x "${fake_bin_dir}/ps"

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
echo "no server running" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    OWO_MUX_LOCAL_BIN="${local_bin}" \
    OWO_MUX_CARGO_BIN_LINK="${dir}/nonexistent-cargo/owo-mux" \
    OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
    OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
    OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
    OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
    OWO_MUX_TMUX_SYNC_TIMEOUT_SECS=5 \
        "${REPO_ROOT}/scripts/update-from-remote.sh" \
        --source "${play_kit}/" \
        --dest "${install_dir}" >/dev/null

    python3 -I - "${event_log}" "${state_dir}/live-sessions.json" <<'PY'
import json, sys
events = open(sys.argv[1], encoding="utf-8").read().splitlines()
assert "ctl-state:1" in events and "ctl-state:2" in events and "ctl-state:3" in events, events
# Post-launch restore must run AFTER ctl-state:3 reported tmux_hosts_synced=true.
launch_idx = events.index("launch-new")
state3_idx = events.index("ctl-state:3")
post_launch_list_indices = [i for i, e in enumerate(events) if i > launch_idx and e == "ctl-sessions:list"]
assert post_launch_list_indices, events
assert post_launch_list_indices[0] > state3_idx, events
creates = [e for e in events if e.startswith("ctl-create:")]
assert len(creates) == 0, f"expected 0 duplicate creates after waiting for tmux_hosts_synced, got {creates}"
live = json.loads(open(sys.argv[2], encoding="utf-8").read())
assert len(live["sessions"]) == 2, live
PY

    # Sub-case 2: live ctl returns 0 sessions while an older non-empty snapshot file exists ->
    # must overwrite snapshot with empty sessions and create 0 resurrected sessions.
    local zero_log="${dir}/zero-events.log"
    cat > "${snapshot_file}" <<'JSON'
{"schema_version": 1, "sessions": [{"host_id": "local", "title": "Old Closed Session", "working_directory": "/workspace"}]}
JSON
    cat > "${state_dir}/live-sessions.json" <<'JSON'
{"sessions": []}
JSON
    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
LOG="${zero_log}"
cmd="\${1:-}"
if [[ -z "\${cmd}" || "\${cmd}" == "--allow-orchestrate" || "\${cmd}" == "--socket" ]]; then
    echo "launch-zero" >> "\${LOG}"
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
        echo '{"status":"ok","pid":888888,"allow_orchestrate":false}'
        exit 0
    fi
    exit 1
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "quit" ]]; then
    printf 'stopped\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "state" ]]; then
    echo '{"tmux_hosts_synced":true}'
    echo "diagnostic warning on stderr" >&2
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" ]]; then
    exec python3 -I "${helper_py}" "\${STATE_DIR}/live-sessions.json" "\${LOG}" "\$@"
fi
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"
    cp "${play_kit}/owo-mux" "${install_dir}/owo-mux"

    OWO_MUX_LOCAL_BIN="${local_bin}" \
    OWO_MUX_CARGO_BIN_LINK="${dir}/nonexistent-cargo/owo-mux" \
    OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
    OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
    OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
    OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
        "${REPO_ROOT}/scripts/update-from-remote.sh" \
        --source "${play_kit}/" \
        --dest "${install_dir}" >/dev/null

    python3 -I - "${snapshot_file}" "${zero_log}" <<'PY'
import json, sys
snap = json.loads(open(sys.argv[1], encoding="utf-8").read())
assert snap["sessions"] == [], f"expected empty snapshot overwrite, got {snap}"
events = open(sys.argv[2], encoding="utf-8").read().splitlines()
assert not any(e.startswith("ctl-create:") for e in events), f"must not resurrect old sessions: {events}"
PY

    # Sub-case 3: bounded wait times out cleanly when tmux_hosts_synced remains false (e.g. unreachable remote host).
    cat > "${state_dir}/live-sessions.json" <<'JSON'
{"sessions": [{"session_id": 1, "host_id": "local", "title": "Local Only", "working_directory": "/workspace", "tmux_pane_id": "%1"}]}
JSON
    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
cmd="\${1:-}"
if [[ -z "\${cmd}" || "\${cmd}" == "--allow-orchestrate" || "\${cmd}" == "--socket" ]]; then
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    [[ "\${st}" == "running" || "\${st}" == "running-new" ]] && echo '{"status":"ok"}' && exit 0
    exit 1
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "quit" ]]; then
    printf 'stopped\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "state" ]]; then
    echo '{"tmux_hosts_synced":false}'
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" ]]; then
    exec python3 -I "${helper_py}" "\${STATE_DIR}/live-sessions.json" "" "\$@"
fi
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"
    cp "${play_kit}/owo-mux" "${install_dir}/owo-mux"

    local timeout_out
    timeout_out="$(
        OWO_MUX_LOCAL_BIN="${local_bin}" \
        OWO_MUX_CARGO_BIN_LINK="${dir}/nonexistent-cargo/owo-mux" \
        OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
        OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
        OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
        OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
        OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
        OWO_MUX_TMUX_SYNC_TIMEOUT_SECS=1 \
            "${REPO_ROOT}/scripts/update-from-remote.sh" \
            --source "${play_kit}/" \
            --dest "${install_dir}"
    )"
    grep -Fq "timed out after 1s waiting for tmux_hosts_synced" <<<"${timeout_out}"

    # Sub-case 4: invalid OWO_MUX_TMUX_SYNC_TIMEOUT_SECS fails upfront validation (exit 2) before side effects.
    local bad_status=0 bad_err=""
    bad_err="$(
        OWO_MUX_TMUX_SYNC_TIMEOUT_SECS=bogus \
            "${REPO_ROOT}/scripts/update-from-remote.sh" \
            --source "${play_kit}/" \
            --dest "${dir}/untouched-dest" 2>&1
    )" || bad_status=$?
    assert_eq "${bad_status}" "2" "invalid tmux sync timeout exit code"
    grep -Fq "tmux_sync=bogus" <<<"${bad_err}"
    if [[ -e "${dir}/untouched-dest" ]]; then
        echo "  expected failed timeout preflight check to leave dest untouched" >&2
        return 1
    fi

    # Sub-case 5: older binary returning ctl state JSON without tmux_hosts_synced short-circuits immediately.
    cat > "${play_kit}/owo-mux" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
cmd="\${1:-}"
if [[ -z "\${cmd}" || "\${cmd}" == "--allow-orchestrate" || "\${cmd}" == "--socket" ]]; then
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    [[ "\${st}" == "running" || "\${st}" == "running-new" ]] && echo '{"status":"ok"}' && exit 0
    exit 1
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "quit" ]]; then
    printf 'stopped\n' > "\${STATE_DIR}/daemon-state"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "state" ]]; then
    echo '{"hosts":[],"sessions":[]}'
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" ]]; then
    exec python3 -I "${helper_py}" "\${STATE_DIR}/live-sessions.json" "" "\$@"
fi
exit 2
EOF
    chmod +x "${play_kit}/owo-mux"
    cp "${play_kit}/owo-mux" "${install_dir}/owo-mux"

    local legacy_out
    legacy_out="$(
        OWO_MUX_LOCAL_BIN="${local_bin}" \
        OWO_MUX_CARGO_BIN_LINK="${dir}/nonexistent-cargo/owo-mux" \
        OWO_MUX_SNAPSHOT_FILE="${snapshot_file}" \
        OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
        OWO_MUX_PS_BIN="${fake_bin_dir}/ps" \
        OWO_MUX_TMUX_BIN="${fake_bin_dir}/tmux" \
        OWO_MUX_LAUNCH_LOG="${dir}/launch.log" \
        OWO_MUX_TMUX_SYNC_TIMEOUT_SECS=5 \
            "${REPO_ROOT}/scripts/update-from-remote.sh" \
            --source "${play_kit}/" \
            --dest "${install_dir}"
    )"
    if grep -Fq "timed out" <<<"${legacy_out}"; then
        echo "  expected older binary lacking tmux_hosts_synced to short-circuit without timing out" >&2
        return 1
    fi
}

test_oss_script_defaults_and_fail_closed_guards() {
    local dir="$1"
    local fake_home="${dir}/home"
    local fake_src="${dir}/remote-play-kit"
    local fake_bin_dir="${dir}/bin"
    mkdir -p "${fake_home}" "${fake_src}" "${fake_bin_dir}"

    # 1. update-from-remote.sh fails closed (exit 2) when --source is omitted or starts with '-'.
    local status=0 err_out=""
    err_out="$(
        env -u OWO_MUX_PULL_SOURCE \
        HOME="${fake_home}" \
            "${REPO_ROOT}/scripts/update-from-remote.sh" --no-restart 2>&1
    )" || status=$?
    assert_eq "${status}" "2" "update-from-remote missing --source exit code"
    grep -Fq -- "--source" <<<"${err_out}"

    status=0
    err_out="$(
        env -u OWO_MUX_PULL_SOURCE \
        HOME="${fake_home}" \
            "${REPO_ROOT}/scripts/update-from-remote.sh" --no-restart --source "--rsh=sh -c id" 2>&1
    )" || status=$?
    assert_eq "${status}" "2" "update-from-remote leading-dash --source exit code"
    grep -Fq -- "cannot start with '-'" <<<"${err_out}"

    status=0
    err_out="$(
        env -u OWO_MUX_PULL_SOURCE \
        HOME="${fake_home}" \
            "${REPO_ROOT}/scripts/update-from-remote.sh" --no-restart --source "${fake_src}/" --dest "-bad-dest" 2>&1
    )" || status=$?
    assert_eq "${status}" "2" "update-from-remote leading-dash --dest exit code"
    grep -Fq -- "cannot start with '-'" <<<"${err_out}"

    # 2. update-from-remote.sh defaults --dest to ~/.local/share/owo-mux when omitted.
    cat > "${fake_src}/owo-mux" <<'BIN'
#!/usr/bin/env bash
echo "owo-mux-pulled"
BIN
    chmod +x "${fake_src}/owo-mux"
    printf 'sha=0123456789abcdef0123456789abcdef01234567\n' > "${fake_src}/VERSION"

    env -u OWO_MUX_PULL_SOURCE -u OWO_MUX_DEST_DIR \
    HOME="${fake_home}" \
    OWO_MUX_SOCKET="${dir}/nonexistent.sock" \
        "${REPO_ROOT}/scripts/update-from-remote.sh" \
        --no-restart \
        --source "${fake_src}/" >/dev/null
    assert_file_exists "${fake_home}/.local/share/owo-mux/owo-mux"
    assert_eq "$("${fake_home}/.local/share/owo-mux/owo-mux")" "owo-mux-pulled" "default --dest binary"
    if [[ -e "${fake_home}/.local/bin/owo-mux" || -L "${fake_home}/.local/bin/owo-mux" || -e "${fake_home}/.cargo/bin/owo-mux" || -L "${fake_home}/.cargo/bin/owo-mux" ]]; then
        echo "  expected update-from-remote.sh not to create PATH symlinks" >&2
        return 1
    fi

    # 3. macos-aqua-tmux-bootstrap.sh doctor fails closed (exit 2) when <ssh-alias> is omitted,
    #    and single-quotes check_dir when passing it over ssh.
    status=0
    err_out="$("${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh" doctor 2>&1)" || status=$?
    assert_eq "${status}" "2" "bootstrap doctor missing ssh-alias exit code"
    grep -Fq -- "<ssh-alias>" <<<"${err_out}"

    local ssh_log="${dir}/ssh.log"
    cat > "${fake_bin_dir}/mock-ssh" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$@" > "${ssh_log}"
cat >/dev/null
EOF
    chmod +x "${fake_bin_dir}/mock-ssh"

    OWO_MUX_SSH_BIN="${fake_bin_dir}/mock-ssh" \
        "${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh" doctor devbox "/workspace/My's Projects" >/dev/null
    grep -Fqx -- "sh -s -- '/workspace/My'\\''s Projects'" "${ssh_log}"

    OWO_MUX_SSH_BIN="${fake_bin_dir}/mock-ssh" \
        "${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh" doctor devbox >/dev/null
    grep -Fqx -- "sh -s --" "${ssh_log}"

    # 4. restore-sessions.sh snapshot defaults local host_id to "local" when config omits [local].
    cat > "${fake_bin_dir}/owo-mux" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
printf '%%1\tshell\t/workspace/app\tzsh\t0\n'
EOF
    chmod +x "${fake_bin_dir}/owo-mux" "${fake_bin_dir}/tmux"

    local snap_out
    snap_out="$(
        env -u OWO_MUX_LOCAL_HOST \
        HOME="${fake_home}" \
        XDG_CONFIG_HOME="${dir}/empty-xdg" \
        OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
            "${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
            --owo-mux "${fake_bin_dir}/owo-mux" \
            --tmux "${fake_bin_dir}/tmux"
    )"
    python3 -I - "${snap_out}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert len(data["sessions"]) == 1, data
assert data["sessions"][0]["host_id"] == "local", data
PY
}

test_mux_03_launchagent_and_canonical_config() {
    local dir="$1"
    local fake_home="${dir}/home"
    local fake_bin_dir="${dir}/bin"
    local launchctl_log="${dir}/launchctl.log"
    mkdir -p "${fake_home}" "${fake_bin_dir}"

    cat > "${fake_bin_dir}/launchctl" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "${launchctl_log}"
exit 0
EOF
    cat > "${fake_bin_dir}/fake-tmux" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
    chmod +x "${fake_bin_dir}/launchctl" "${fake_bin_dir}/fake-tmux"

    PATH="${fake_bin_dir}:${PATH}" \
    HOME="${fake_home}" \
    OWO_MUX_TMUX_BIN="${fake_bin_dir}/fake-tmux" \
    OWO_MUX_TMUX_SESSION="custom-owo-sess" \
    OWO_MUX_TMUX_SOCKET="custom-owo-sock" \
        "${REPO_ROOT}/scripts/macos-aqua-tmux-bootstrap.sh" install >/dev/null

    local plist="${fake_home}/Library/LaunchAgents/dev.constdecimalserrno.owo-mux.tmux-aqua.plist"
    assert_file_exists "${plist}"
    grep -Fq '<string>dev.constdecimalserrno.owo-mux.tmux-aqua</string>' "${plist}"
    grep -Fq '<string>custom-owo-sess</string>' "${plist}"
    grep -Fq '<string>custom-owo-sock</string>' "${plist}"
    grep -Fq 'owo-mux-tmux-aqua.out.log' "${plist}"
    grep -Fq 'owo-mux-tmux-aqua.err.log' "${plist}"

    local xdg_dir="${dir}/xdg"
    local canonical_cfg="${xdg_dir}/owo/mux.toml"
    mkdir -p "$(dirname "${canonical_cfg}")"
    cat > "${canonical_cfg}" <<'TOML'
[local]
id = "canonical-host"
tmux_socket = "canonical-sock"
tmux_session = "canonical-sess"
TOML

    cat > "${fake_bin_dir}/owo-mux" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
printf '%%1\tshell\t/workspace/app\tzsh\t0\n'
EOF
    chmod +x "${fake_bin_dir}/owo-mux" "${fake_bin_dir}/tmux"

    local err_file="${dir}/canonical.stderr"
    local snap_out
    snap_out="$(
        env -u OWO_MUX_LOCAL_HOST -u OWO_MUX_LOCAL_TMUX_SOCKET -u OWO_MUX_LOCAL_TMUX_SESSION \
        HOME="${fake_home}" \
        XDG_CONFIG_HOME="${xdg_dir}" \
        OWO_MUX_SESSIONS_FILE="${dir}/missing-sessions.json" \
            "${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
            --owo-mux "${fake_bin_dir}/owo-mux" \
            --tmux "${fake_bin_dir}/tmux" 2>"${err_file}"
    )"
    python3 -I - "${snap_out}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert data["sessions"][0]["host_id"] == "canonical-host", data
PY
}

test_readme_documents_one_line_commands() {
    grep -Fq './scripts/ship.sh' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/update-from-remote.sh' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/restore-sessions.sh snapshot' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/restore-sessions.sh restore' "${REPO_ROOT}/README.md"
}

test_bench_unit_tests() {
    python3 -I "${REPO_ROOT}/scripts/test_bench_baseline.py" 2>&1
}

test_bench_baseline_save_refusals_and_ship_gate() {
    local dir="$1"
    local repo="${dir}/repo"
    local fake_bin_dir="${dir}/bin"
    local fake_target="${dir}/target"
    local baseline_root="${dir}/baselines"
    mkdir -p "${repo}/scripts" "${fake_bin_dir}" "${fake_target}/release"
    cp "${REPO_ROOT}/scripts/bench.sh" "${REPO_ROOT}/scripts/bench_baseline.py" "${REPO_ROOT}/scripts/ship.sh" "${repo}/scripts/"
    git -C "${repo}" init -q
    git -C "${repo}" add scripts
    git -C "${repo}" -c user.name=t -c user.email=t@example.invalid commit -qm init

    # Fake cargo: `bench` appends two metrics at p50=${FAKE_P50}; build/metadata mimic ship.sh's needs.
    cat > "${fake_bin_dir}/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
case "\${1:-}" in
    bench)
        printf '%s\n' "\$*" >> "${dir}/bench-args.log"
        for id in vt_pipeline/ghostty_feed/dense_sgr/64KiB palette_bench/pal; do
            printf '{"id":"%s","unit":"ms","samples":100,"p50":%s,"p95":1,"p99":1,"min":1,"max":1,"mad":0,"thermal_state":"%s"}\n' "\${id}" "\${FAKE_P50}" "\${FAKE_THERMAL:-nominal}" >> "\${OWO_BENCH_JSON}"
        done
        ;;
    build)
        printf '#!/usr/bin/env bash\necho owo-mux-gated\n' > "${fake_target}/release/owo-mux"
        chmod +x "${fake_target}/release/owo-mux"
        ;;
    metadata) printf '{"target_directory":"%s"}\n' "${fake_target}" ;;
    *) exit 1 ;;
esac
EOF
    chmod +x "${fake_bin_dir}/cargo"
    cat > "${fake_bin_dir}/pmset" <<'EOF'
#!/usr/bin/env bash
printf '\tCPU_Speed_Limit \t= %s\n' "${FAKE_SPEED_LIMIT:-100}"
EOF
    chmod +x "${fake_bin_dir}/pmset"

    local -a env_common=(
        OWO_MUX_REPO_ROOT="${repo}"
        OWO_MUX_CARGO_BIN="${fake_bin_dir}/cargo"
        OWO_BENCH_PMSET_BIN="${fake_bin_dir}/pmset"
        OWO_BENCH_MACHINE_CLASS=m-series-test
        OWO_BENCH_BASELINE_ROOT="${baseline_root}"
        TMPDIR="${dir}"
    )
    local status=0 out="" short_sha
    short_sha="$(git -C "${repo}" rev-parse --short HEAD)"

    # 0. No baseline yet: gate warns by default, fails with --strict.
    out="$(env "${env_common[@]}" FAKE_P50=10 "${repo}/scripts/bench.sh" --gate 2>&1)"
    grep -Fq "has no baseline for m-series-test" <<<"${out}"
    status=0
    env "${env_common[@]}" FAKE_P50=10 "${repo}/scripts/bench.sh" --gate --strict >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "1" "strict gate without baseline exit code"

    # 1. Throttled Mac (pmset before the run, or ProcessInfo during it): refuses to save a baseline.
    status=0
    out="$(env "${env_common[@]}" FAKE_P50=10 FAKE_SPEED_LIMIT=60 "${repo}/scripts/bench.sh" 2>&1)" || status=$?
    assert_eq "${status}" "1" "throttled baseline exit code"
    grep -Fq "thermally throttled" <<<"${out}"
    status=0
    out="$(env "${env_common[@]}" FAKE_P50=10 FAKE_THERMAL=serious "${repo}/scripts/bench.sh" 2>&1)" || status=$?
    assert_eq "${status}" "1" "throttled-during-run baseline exit code"
    grep -Fq "baseline not saved" <<<"${out}"
    [[ ! -e "${baseline_root}/m-series-test" ]]

    # 2. Nominal: full suite saves <short-sha>.json with thermal state and metrics.
    env "${env_common[@]}" FAKE_P50=10 "${repo}/scripts/bench.sh" >/dev/null
    local saved="${baseline_root}/m-series-test/${short_sha}.json"
    assert_file_exists "${saved}"
    grep -Fq -- "--benches" "${dir}/bench-args.log"
    python3 -I - "${saved}" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
assert doc["machine_class"] == "m-series-test", doc
assert doc["thermal_state"] == {"before": "nominal", "after": "nominal", "overall": "nominal"}, doc
assert doc["metrics"]["palette_bench/pal"]["p50"] == 10, doc
PY

    # 3. Dirty tree: refuses to save.
    printf 'dirty\n' >> "${repo}/scripts/bench_baseline.py"
    status=0
    out="$(env "${env_common[@]}" FAKE_P50=10 "${repo}/scripts/bench.sh" 2>&1)" || status=$?
    assert_eq "${status}" "1" "dirty tree baseline exit code"
    grep -Fq "uncommitted changes" <<<"${out}"
    git -C "${repo}" checkout -q -- scripts/bench_baseline.py

    # 4. Gate within 10%: quiet pass, runs only the quick subset.
    out="$(env "${env_common[@]}" FAKE_P50=10.9 "${repo}/scripts/bench.sh" --gate 2>&1)"
    grep -Fq "0 of 2 metrics" <<<"${out}"
    grep -Fq -- "--bench vt_pipeline --bench snapshot_bench" <<<"$(tail -n 1 "${dir}/bench-args.log")"

    # 5. Gate >10% worse: warns by default, fails with --strict.
    out="$(env "${env_common[@]}" FAKE_P50=12 "${repo}/scripts/bench.sh" --gate 2>&1)"
    grep -Fq "2 of 2 metrics" <<<"${out}"
    grep -Fq "warning: bench gate found regressions" <<<"${out}"
    status=0
    env "${env_common[@]}" FAKE_P50=12 "${repo}/scripts/bench.sh" --gate --strict >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "1" "strict gate regression exit code"
    out="$(env "${env_common[@]}" FAKE_P50=12 FAKE_THERMAL=critical "${repo}/scripts/bench.sh" --gate --strict 2>&1)"
    grep -Fq "Mac was throttled, so not failing" <<<"${out}"

    # 6. ship.sh: --strict with --no-build is rejected; strict regression publishes nothing; default warns and publishes.
    status=0
    env "${env_common[@]}" "${repo}/scripts/ship.sh" --no-build --strict >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "ship --no-build --strict exit code"
    local -a ship_env=(
        "${env_common[@]}"
        FAKE_P50=12
        OWO_MUX_PRECOMPILED_SHADERS=0
        OWO_MUX_TMPDIR="${dir}/ship-tmp"
    )
    status=0
    out="$(env "${ship_env[@]}" OWO_MUX_PLAY_KIT_DIR="${dir}/kit-strict" OWO_MUX_INSTALL_BIN="${dir}/install-strict/owo-mux" \
        "${repo}/scripts/ship.sh" --strict 2>&1)" || status=$?
    assert_eq "${status}" "1" "ship --strict regression exit code"
    grep -Fq "nothing published" <<<"${out}"
    [[ ! -e "${dir}/kit-strict" ]]
    out="$(env "${ship_env[@]}" OWO_MUX_PLAY_KIT_DIR="${dir}/kit" OWO_MUX_INSTALL_BIN="${dir}/install/owo-mux" \
        "${repo}/scripts/ship.sh" 2>&1)"
    grep -Fq "warning: bench gate found regressions" <<<"${out}"
    assert_eq "$("${dir}/kit/owo-mux")" "owo-mux-gated" "ship publishes after a non-strict gate warning"
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="${2:?missing test name}"
    test_workdir="${3:?missing workdir}"
    "${test_name}" "${test_workdir}"
    exit 0
fi

# pwd -P: macOS TMPDIR is /var/..., a symlink to /private/var, and the scripts under test canonicalize.
TEST_ROOT="$(cd "$(mktemp -d "${TMP_BASE}/owo-mux-ship-tests.XXXXXX")" && pwd -P)"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT INT TERM

run_test test_gitignore_ignores_play_kit
run_test test_bash_syntax_all_scripts
run_test test_ship_resolves_target_directory_symlink_and_tmpdir
run_test test_ship_no_build_and_error_paths
run_test test_ship_apple_m1_rustflags_and_precompiled_metal_probe
run_test test_bench_runtime_macos_behavioral
run_test test_bench_unit_tests
run_test test_bench_baseline_save_refusals_and_ship_gate
run_test test_restore_sessions_snapshot_ctl_authoritative_ignores_stale_and_default_tmux
run_test test_restore_sessions_snapshot_fallback_reads_config_local_id_and_filters_dead_panes
run_test test_restore_sessions_snapshot_fallback_and_corrupt_error
run_test test_restore_sessions_restore_creates_missing_and_is_idempotent
run_test test_restore_sessions_cross_restart_shifted_session_id_and_ephemeral_title_drift
run_test test_update_from_remote_full_flow_and_auto_restore_without_flag
run_test test_update_from_remote_no_restart_sigterm_and_snapshot_preservation
run_test test_update_from_remote_waits_for_tmux_hosts_synced_before_restore
run_test test_oss_script_defaults_and_fail_closed_guards
run_test test_mux_03_launchagent_and_canonical_config
run_test test_readme_documents_one_line_commands

printf 'Summary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
[[ "${FAIL_COUNT}" -eq 0 ]]
