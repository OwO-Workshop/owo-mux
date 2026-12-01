#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP_BASE="${CODE_BUDDY_TEST_TMP_ROOT:-/Volumes/Tabletop/.tmp}"
if [[ ! -d "${TMP_BASE}" ]]; then
    echo "error: required temp root does not exist: ${TMP_BASE}" >&2
    exit 1
fi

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

test_gitignore_ignores_play_kit() {
    git -C "${REPO_ROOT}" check-ignore -q play-kit/code-buddy
    git -C "${REPO_ROOT}" check-ignore -q play-kit/VERSION
}

test_bash_syntax_all_scripts() {
    bash -n "${REPO_ROOT}/scripts/ship.sh"
    bash -n "${REPO_ROOT}/scripts/restore-sessions.sh"
    bash -n "${REPO_ROOT}/scripts/update-mbp.sh"
    bash -n "${REPO_ROOT}/scripts/test-ship-and-update.sh"
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "${REPO_ROOT}/scripts/ship.sh" \
            "${REPO_ROOT}/scripts/restore-sessions.sh" \
            "${REPO_ROOT}/scripts/update-mbp.sh"
    fi
}

test_ship_resolves_target_directory_and_publishes_atomically() {
    local dir="$1"
    local fake_target="${dir}/shared-cargo-target"
    local fake_play_kit="${dir}/play-kit"
    local fake_install="${dir}/cargo-bin/code-buddy"
    local fake_bin_dir="${dir}/bin"
    local cargo_log="${dir}/cargo.log"
    mkdir -p "${fake_target}/release" "${fake_bin_dir}"

    cat > "${fake_bin_dir}/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "\$*" >> "${cargo_log}"
if [[ "\${1:-}" == "build" ]]; then
    cat > "${fake_target}/release/code-buddy" <<'BIN'
#!/usr/bin/env bash
echo "code-buddy-v1"
BIN
    chmod +x "${fake_target}/release/code-buddy"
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

    TMPDIR="${dir}/tmp" \
    CODE_BUDDY_REPO_ROOT="${REPO_ROOT}" \
    CODE_BUDDY_CARGO_BIN="${fake_bin_dir}/cargo" \
    CODE_BUDDY_PLAY_KIT_DIR="${fake_play_kit}" \
    CODE_BUDDY_INSTALL_BIN="${fake_install}" \
        "${REPO_ROOT}/scripts/ship.sh" >/dev/null

    assert_file_exists "${fake_play_kit}/code-buddy"
    assert_file_exists "${fake_play_kit}/VERSION"
    assert_file_exists "${fake_install}"
    assert_eq "$("${fake_play_kit}/code-buddy")" "code-buddy-v1" "play-kit binary output"
    assert_eq "$("${fake_install}")" "code-buddy-v1" "installed binary output"
    grep -q '^build --release --bin code-buddy$' "${cargo_log}"
    grep -q '^metadata --no-deps --format-version 1$' "${cargo_log}"
    grep -Eq '^sha=[0-9a-f]{40}$' "${fake_play_kit}/VERSION"
    grep -Eq '^short_sha=[0-9a-f]{7,}$' "${fake_play_kit}/VERSION"
    grep -Eq '^built_at=[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$' "${fake_play_kit}/VERSION"

    local old_inode new_inode
    old_inode="$(stat -f '%i' "${fake_install}")"
    cat > "${fake_target}/release/code-buddy" <<'BIN'
#!/usr/bin/env bash
echo "code-buddy-v2"
BIN
    chmod +x "${fake_target}/release/code-buddy"

    TMPDIR="${dir}/tmp" \
    CODE_BUDDY_REPO_ROOT="${REPO_ROOT}" \
    CODE_BUDDY_CARGO_BIN="${fake_bin_dir}/cargo" \
    CODE_BUDDY_PLAY_KIT_DIR="${fake_play_kit}" \
    CODE_BUDDY_INSTALL_BIN="${fake_install}" \
        "${REPO_ROOT}/scripts/ship.sh" --no-build >/dev/null

    new_inode="$(stat -f '%i' "${fake_install}")"
    assert_eq "$("${fake_install}")" "code-buddy-v2" "updated installed binary output"
    if [[ "${old_inode}" == "${new_inode}" ]]; then
        echo "  expected atomic inode replacement on install binary, got same inode ${old_inode}" >&2
        return 1
    fi
}

test_ship_no_build_and_error_paths() {
    local dir="$1"
    local fake_play_kit="${dir}/play-kit"
    local fake_install="${dir}/cargo-bin/code-buddy"
    local custom_bin="${dir}/custom-code-buddy"
    cat > "${custom_bin}" <<'BIN'
#!/usr/bin/env bash
echo "custom-override-bin"
BIN
    chmod +x "${custom_bin}"

    TMPDIR="${dir}/tmp" \
    CODE_BUDDY_REPO_ROOT="${REPO_ROOT}" \
    CODE_BUDDY_BIN="${custom_bin}" \
    CODE_BUDDY_PLAY_KIT_DIR="${fake_play_kit}" \
    CODE_BUDDY_INSTALL_BIN="${fake_install}" \
        "${REPO_ROOT}/scripts/ship.sh" --no-build >/dev/null

    assert_eq "$("${fake_play_kit}/code-buddy")" "custom-override-bin" "CODE_BUDDY_BIN override"

    local status=0
    TMPDIR="${dir}/tmp" \
    CODE_BUDDY_REPO_ROOT="${REPO_ROOT}" \
    CODE_BUDDY_BIN="${dir}/missing-binary" \
    CODE_BUDDY_PLAY_KIT_DIR="${dir}/untouched-play-kit" \
    CODE_BUDDY_INSTALL_BIN="${dir}/untouched-install/code-buddy" \
        "${REPO_ROOT}/scripts/ship.sh" --no-build >/dev/null 2>&1 || status=$?
    if [[ "${status}" -eq 0 ]]; then
        echo "  expected missing CODE_BUDDY_BIN to fail nonzero" >&2
        return 1
    fi
    if [[ -e "${dir}/untouched-play-kit" ]]; then
        echo "  expected failed preflight check to leave play-kit untouched" >&2
        return 1
    fi

    status=0
    "${REPO_ROOT}/scripts/ship.sh" --unknown-flag >/dev/null 2>&1 || status=$?
    assert_eq "${status}" "2" "unknown flag exit code"
}

test_restore_sessions_snapshot_merges_and_deduplicates() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local sessions_file="${dir}/sessions.json"
    local out_file="${dir}/out/snapshot.json"
    mkdir -p "${fake_bin_dir}"

    cat > "${fake_bin_dir}/code-buddy" <<'EOF'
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
      "host_id": "mbp",
      "working_directory": "/Volumes/Tabletop/Office/code-buddy",
      "tmux_pane_id": "%1",
      "active": true
    },
    {
      "session_id": 2,
      "title": "Mini Build",
      "host_id": "mini",
      "working_directory": "/Volumes/Tabletop/Office",
      "tmux_pane_id": "%7",
      "active": false
    }
  ]
}
JSON
    exit 0
fi
exit 2
EOF
    chmod +x "${fake_bin_dir}/code-buddy"

    cat > "${sessions_file}" <<'JSON'
{
  "sessions": [
    {
      "session_id": 1,
      "title": "Old Title Should Lose To Ctl",
      "host_id": "mbp",
      "working_directory": "/Volumes/Tabletop/Office/code-buddy",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 9,
      "title": "Persisted Notes",
      "host_id": "mbp",
      "working_directory": "/Users/test/notes"
    }
  ]
}
JSON

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "-L" && "${2:-}" == "code-buddy-local" ]]; then
    printf '%%1\tzsh-window\t/Volumes/Tabletop/Office/code-buddy\tclaude\n'
    printf '%%2\tscratch-pane\t/Volumes/Tabletop/Office/blog\tagy\n'
    exit 0
fi
printf '%%7\tmini-shell\t/Volumes/Tabletop/Office\tzsh\n'
EOF
    chmod +x "${fake_bin_dir}/tmux"

    local stdout_json
    stdout_json="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --out "${out_file}" \
        --sessions-file "${sessions_file}" \
        --code-buddy "${fake_bin_dir}/code-buddy" \
        --tmux "${fake_bin_dir}/tmux")"

    assert_file_exists "${out_file}"
    assert_eq "$(stat -f '%Lp' "${out_file}")" "600" "snapshot permissions"

    python3 -I - "${out_file}" "${stdout_json}" <<'PY'
import json, sys

file_data = json.loads(open(sys.argv[1], encoding="utf-8").read())
stdout_data = json.loads(sys.argv[2])
assert file_data == stdout_data, "stdout and --out JSON must match"
assert file_data["schema_version"] == 1
sessions = file_data["sessions"]
assert len(sessions) == 4, f"expected 4 deduplicated sessions, got {len(sessions)}: {sessions}"

by_title = {s["title"]: s for s in sessions}
assert by_title["Agent Alpha"]["tmux_pane_id"] == "%1"
assert by_title["Agent Alpha"]["pane_current_command"] == "claude"
assert by_title["Agent Alpha"]["host_id"] == "mbp"
assert by_title["Mini Build"]["tmux_pane_id"] == "%7"
assert by_title["Mini Build"]["pane_current_command"] == "zsh"
assert by_title["Persisted Notes"]["working_directory"] == "/Users/test/notes"
assert by_title["scratch-pane"]["tmux_pane_id"] == "%2"
assert by_title["scratch-pane"]["pane_current_command"] == "agy"
PY
}

test_restore_sessions_snapshot_fallback_and_corrupt_error() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local sessions_file="${dir}/sessions.json"
    mkdir -p "${fake_bin_dir}"

    cat > "${fake_bin_dir}/code-buddy" <<'EOF'
#!/usr/bin/env bash
echo "error: unknown argument for code-buddy: ctl" >&2
exit 2
EOF
    chmod +x "${fake_bin_dir}/code-buddy"

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
echo "no server running on /private/tmp/tmux-501/default" >&2
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    cat > "${sessions_file}" <<'JSON'
[{"host_id": "mbp", "title": "Fallback Session", "working_directory": "/Volumes/Tabletop"}]
JSON

    local out
    out="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --sessions-file "${sessions_file}" \
        --code-buddy "${fake_bin_dir}/code-buddy" \
        --tmux "${fake_bin_dir}/tmux")"

    python3 -I - "${out}" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
assert len(data["sessions"]) == 1
assert data["sessions"][0]["title"] == "Fallback Session"
assert any("ctl" in w for w in data["warnings"]), f"expected ctl warning: {data['warnings']}"
PY

    printf '{not valid json' > "${sessions_file}"
    local status=0
    local err_out
    err_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" snapshot \
        --sessions-file "${sessions_file}" \
        --code-buddy "${fake_bin_dir}/code-buddy" \
        --tmux "${fake_bin_dir}/tmux" 2>&1)" || status=$?
    if [[ "${status}" -eq 0 ]]; then
        echo "  expected corrupt sessions.json to fail nonzero" >&2
        return 1
    fi
    python3 -I - "${err_out}" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["code"] == "invalid_sessions_file", payload
PY
}

test_restore_sessions_restore_creates_missing_and_is_idempotent() {
    local dir="$1"
    local fake_bin_dir="${dir}/bin"
    local state_file="${dir}/live.json"
    local create_log="${dir}/create.log"
    local snapshot_file="${dir}/snapshot.json"
    mkdir -p "${fake_bin_dir}"

    cat > "${state_file}" <<'JSON'
{
  "sessions": [
    {
      "session_id": 10,
      "host_id": "mbp",
      "title": "Live By Pane",
      "working_directory": "/Volumes/Tabletop/a",
      "tmux_pane_id": "%1"
    },
    {
      "session_id": 11,
      "host_id": "mini",
      "title": "Live By Tuple",
      "working_directory": "/Volumes/Tabletop/b/"
    }
  ]
}
JSON

    cat > "${snapshot_file}" <<'JSON'
{
  "schema_version": 1,
  "sessions": [
    {
      "host_id": "mbp",
      "title": "Renamed Earlier",
      "working_directory": "/Volumes/Tabletop/a",
      "tmux_pane_id": "%1"
    },
    {
      "host_id": "mini",
      "title": "Live By Tuple",
      "working_directory": "/Volumes/Tabletop/b"
    },
    {
      "host_id": "mbp",
      "title": "Needs Restore",
      "working_directory": "/Volumes/Tabletop/c"
    }
  ]
}
JSON

    cat > "${fake_bin_dir}/code-buddy" <<EOF
#!/usr/bin/env bash
set -euo pipefail
python3 -I - "${state_file}" "${create_log}" "\$@" <<'PY'
import json, sys

state_path, log_path, *args = sys.argv[1:]
if args[:3] == ["ctl", "sessions", "list"]:
    print(open(state_path, encoding="utf-8").read())
    sys.exit(0)
if args[:3] == ["ctl", "sessions", "create"]:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(" ".join(args) + "\n")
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
EOF
    chmod +x "${fake_bin_dir}/code-buddy"

    local first_out second_out
    first_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${snapshot_file}" \
        --code-buddy "${fake_bin_dir}/code-buddy")"

    python3 -I - "${first_out}" "${create_log}" <<'PY'
import json, sys
res = json.loads(sys.argv[1])
assert len(res["discovered"]) == 3, res
assert len(res["already_running"]) == 2, res
assert len(res["restored"]) == 1, res
assert res["restored"][0]["title"] == "Needs Restore", res
assert res["restored"][0]["session_id"] == 12, res
assert len(res["skipped"]) == 0, res
assert len(res["errors"]) == 0, res
lines = open(sys.argv[2], encoding="utf-8").read().strip().splitlines()
assert len(lines) == 1, lines
assert "--host mbp" in lines[0] and "--title Needs Restore" in lines[0] and "--cwd /Volumes/Tabletop/c" in lines[0]
PY

    second_out="$("${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${snapshot_file}" \
        --code-buddy "${fake_bin_dir}/code-buddy")"

    python3 -I - "${second_out}" "${create_log}" <<'PY'
import json, sys
res = json.loads(sys.argv[1])
assert len(res["already_running"]) == 3, res
assert len(res["restored"]) == 0, res
lines = open(sys.argv[2], encoding="utf-8").read().strip().splitlines()
assert len(lines) == 1, f"expected idempotent restore with 0 new creates, got {lines}"
PY

    local status=0
    "${REPO_ROOT}/scripts/restore-sessions.sh" restore \
        --from "${dir}/does-not-exist.json" \
        --code-buddy "${fake_bin_dir}/code-buddy" >/dev/null 2>&1 || status=$?
    if [[ "${status}" -eq 0 ]]; then
        echo "  expected missing snapshot file to fail nonzero" >&2
        return 1
    fi
}

test_update_mbp_full_flow() {
    local dir="$1"
    local play_kit="${dir}/mini-play-kit"
    local countertop="${dir}/Countertop/code-buddy"
    local local_bin="${dir}/local-bin/code-buddy"
    local cargo_bin="${dir}/cargo-bin/code-buddy"
    local snapshot_file="${dir}/app-support/last-update-sessions.json"
    local state_dir="${dir}/mock-state"
    local event_log="${dir}/events.log"
    mkdir -p "${play_kit}" "${countertop}" "${dir}/cargo-bin" "${state_dir}"

    printf 'sha=1234567890abcdef1234567890abcdef12345678\nshort_sha=1234567\nbuilt_at=2026-12-01T19:00:00Z\n' > "${play_kit}/VERSION"
    printf 'running\n' > "${state_dir}/daemon-state"
    cat > "${state_dir}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 1, "host_id": "mbp", "title": "Main Agent", "working_directory": "/Volumes/Tabletop/Office/code-buddy", "tmux_pane_id": "%1"},
    {"session_id": 2, "host_id": "mbp", "title": "Docs Agent", "working_directory": "/Volumes/Tabletop/Office/blog"}
  ]
}
JSON

    cat > "${play_kit}/code-buddy" <<EOF
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${state_dir}"
LOG="${event_log}"
cmd="\${1:-}"
if [[ -z "\${cmd}" ]]; then
    echo "launch-new-binary" >> "\${LOG}"
    printf 'running-new\n' > "\${STATE_DIR}/daemon-state"
    cat > "\${STATE_DIR}/live-sessions.json" <<'JSON'
{
  "sessions": [
    {"session_id": 1, "host_id": "mbp", "title": "Main Agent", "working_directory": "/Volumes/Tabletop/Office/code-buddy", "tmux_pane_id": "%1"}
  ]
}
JSON
    exit 0
fi
if [[ "\${cmd}" == "health" ]]; then
    st="\$(cat "\${STATE_DIR}/daemon-state" 2>/dev/null || echo stopped)"
    if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
        echo '{"status":"ok"}'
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
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" && "\${3:-}" == "list" ]]; then
    cat "\${STATE_DIR}/live-sessions.json"
    exit 0
fi
if [[ "\${cmd}" == "ctl" && "\${2:-}" == "sessions" && "\${3:-}" == "create" ]]; then
    echo "ctl-create:\$*" >> "\${LOG}"
    python3 -I - "\${STATE_DIR}/live-sessions.json" "\$@" <<'PY'
import json, sys
p, *args = sys.argv[1:]
data = json.loads(open(p, encoding="utf-8").read())
host = title = cwd = None
i = 3
while i < len(args):
    if args[i] == "--host": host = args[i+1]; i += 2
    elif args[i] == "--title": title = args[i+1]; i += 2
    elif args[i] == "--cwd": cwd = args[i+1]; i += 2
    elif args[i] == "--socket": i += 2
    else: i += 1
nxt = max((s["session_id"] for s in data["sessions"]), default=0) + 1
item = {"session_id": nxt, "host_id": host, "title": title, "working_directory": cwd}
data["sessions"].append(item)
open(p, "w", encoding="utf-8").write(json.dumps(data))
print(json.dumps(item))
PY
    exit 0
fi
exit 2
EOF
    chmod +x "${play_kit}/code-buddy"
    cp "${play_kit}/code-buddy" "${countertop}/code-buddy"
    cp "${play_kit}/code-buddy" "${cargo_bin}"

    local fake_bin_dir="${dir}/fake-sys-bin"
    mkdir -p "${fake_bin_dir}"
    cat > "${fake_bin_dir}/pgrep" <<EOF
#!/usr/bin/env bash
st="\$(cat "${state_dir}/daemon-state" 2>/dev/null || echo stopped)"
if [[ "\${st}" == "running" || "\${st}" == "running-new" ]]; then
    echo "999999"
    exit 0
fi
exit 1
EOF
    chmod +x "${fake_bin_dir}/pgrep"

    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    CODE_BUDDY_LOCAL_BIN="${local_bin}" \
    CODE_BUDDY_CARGO_BIN_LINK="${cargo_bin}" \
    CODE_BUDDY_SNAPSHOT_FILE="${snapshot_file}" \
    CODE_BUDDY_SESSIONS_FILE="${dir}/missing-sessions.json" \
    CODE_BUDDY_PGREP_BIN="${fake_bin_dir}/pgrep" \
    CODE_BUDDY_TMUX_BIN="${fake_bin_dir}/tmux" \
    CODE_BUDDY_LAUNCH_LOG="${dir}/launch.log" \
        "${REPO_ROOT}/scripts/update-mbp.sh" \
        --restore \
        --source "${play_kit}/" \
        --dest "${countertop}" >/dev/null

    assert_file_exists "${snapshot_file}"
    assert_eq "$(readlink "${local_bin}")" "${countertop}/code-buddy" "local bin symlink target"
    assert_eq "$(readlink "${cargo_bin}")" "${countertop}/code-buddy" "cargo bin symlink target"

    python3 -I - "${snapshot_file}" "${event_log}" "${state_dir}/live-sessions.json" <<'PY'
import json, sys
snap = json.loads(open(sys.argv[1], encoding="utf-8").read())
assert len(snap["sessions"]) == 2, snap
events = open(sys.argv[2], encoding="utf-8").read().splitlines()
assert "ctl-quit" in events, events
assert "launch-new-binary" in events, events
assert events.index("ctl-quit") < events.index("launch-new-binary"), events
creates = [e for e in events if e.startswith("ctl-create:")]
assert len(creates) == 1 and "Docs Agent" in creates[0], creates
live = json.loads(open(sys.argv[3], encoding="utf-8").read())
assert len(live["sessions"]) == 2, live
PY
}

test_update_mbp_no_restart_and_graceful_sigterm_fallback() {
    local dir="$1"
    local play_kit="${dir}/mini-play-kit"
    local countertop="${dir}/Countertop/code-buddy"
    local local_bin="${dir}/local-bin/code-buddy"
    local snapshot_file="${dir}/app-support/last-update-sessions.json"
    local launched_flag="${dir}/launched"
    mkdir -p "${play_kit}" "${countertop}"

    cat > "${play_kit}/code-buddy" <<EOF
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
echo "unknown argument" >&2
exit 2
EOF
    chmod +x "${play_kit}/code-buddy"

    local fake_bin_dir="${dir}/fake-sys-bin"
    mkdir -p "${fake_bin_dir}"
    cat > "${fake_bin_dir}/tmux" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    chmod +x "${fake_bin_dir}/tmux"

    # 1. --no-restart pulls and links without launching.
    CODE_BUDDY_LOCAL_BIN="${local_bin}" \
    CODE_BUDDY_CARGO_BIN_LINK="${dir}/nonexistent-cargo/code-buddy" \
    CODE_BUDDY_SNAPSHOT_FILE="${snapshot_file}" \
    CODE_BUDDY_SESSIONS_FILE="${dir}/missing-sessions.json" \
    CODE_BUDDY_TMUX_BIN="${fake_bin_dir}/tmux" \
    CODE_BUDDY_LAUNCH_LOG="${dir}/launch.log" \
        "${REPO_ROOT}/scripts/update-mbp.sh" \
        --no-restart \
        --source "${play_kit}/" \
        --dest "${countertop}" >/dev/null

    assert_eq "$(readlink "${local_bin}")" "${countertop}/code-buddy" "--no-restart symlink"
    if [[ -f "${launched_flag}" ]]; then
        echo "  expected --no-restart not to launch code-buddy" >&2
        return 1
    fi

    # 2. Graceful SIGTERM fallback when ctl quit is unsupported.
    sleep 30 &
    local dummy_pid=$!
    trap "kill ${dummy_pid} 2>/dev/null || true" RETURN

    cat > "${fake_bin_dir}/pgrep" <<EOF
#!/usr/bin/env bash
if kill -0 "${dummy_pid}" 2>/dev/null; then
    echo "${dummy_pid}"
    exit 0
fi
exit 1
EOF
    chmod +x "${fake_bin_dir}/pgrep"

    cat > "${fake_bin_dir}/osascript" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    chmod +x "${fake_bin_dir}/osascript"

    CODE_BUDDY_LOCAL_BIN="${local_bin}" \
    CODE_BUDDY_CARGO_BIN_LINK="${dir}/nonexistent-cargo/code-buddy" \
    CODE_BUDDY_SNAPSHOT_FILE="${snapshot_file}" \
    CODE_BUDDY_SESSIONS_FILE="${dir}/missing-sessions.json" \
    CODE_BUDDY_PGREP_BIN="${fake_bin_dir}/pgrep" \
    CODE_BUDDY_OSASCRIPT_BIN="${fake_bin_dir}/osascript" \
    CODE_BUDDY_TMUX_BIN="${fake_bin_dir}/tmux" \
    CODE_BUDDY_LAUNCH_LOG="${dir}/launch.log" \
    CODE_BUDDY_QUIT_TIMEOUT_SECS=5 \
    CODE_BUDDY_HEALTH_TIMEOUT_SECS=5 \
        "${REPO_ROOT}/scripts/update-mbp.sh" \
        --source "${play_kit}/" \
        --dest "${countertop}" >/dev/null

    if kill -0 "${dummy_pid}" 2>/dev/null; then
        echo "  expected dummy process ${dummy_pid} to be stopped gracefully via SIGTERM" >&2
        return 1
    fi
    assert_file_exists "${launched_flag}"
}

test_readme_documents_one_line_commands() {
    grep -Fq './scripts/ship.sh' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/update-mbp.sh' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/restore-sessions.sh snapshot' "${REPO_ROOT}/README.md"
    grep -Fq './scripts/restore-sessions.sh restore' "${REPO_ROOT}/README.md"
}

if [[ "${1:-}" == "--run-single" ]]; then
    test_name="${2:?missing test name}"
    test_workdir="${3:?missing workdir}"
    "${test_name}" "${test_workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/code-buddy-ship-tests.XXXXXX")"
cleanup() {
    rm -rf "${TEST_ROOT}"
}
trap cleanup EXIT

run_test test_gitignore_ignores_play_kit
run_test test_bash_syntax_all_scripts
run_test test_ship_resolves_target_directory_and_publishes_atomically
run_test test_ship_no_build_and_error_paths
run_test test_restore_sessions_snapshot_merges_and_deduplicates
run_test test_restore_sessions_snapshot_fallback_and_corrupt_error
run_test test_restore_sessions_restore_creates_missing_and_is_idempotent
run_test test_update_mbp_full_flow
run_test test_update_mbp_no_restart_and_graceful_sigterm_fallback
run_test test_readme_documents_one_line_commands

printf 'Summary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
[[ "${FAIL_COUNT}" -eq 0 ]]
