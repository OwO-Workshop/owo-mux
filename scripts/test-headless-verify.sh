#!/usr/bin/env bash
# Offline deterministic test suite for scripts/headless-verify.sh (safe for macOS CI VMs).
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
TEST_INDEX=0

run_test() {
    local name="$1"
    TEST_INDEX=$((TEST_INDEX + 1))
    local workdir="${TEST_ROOT}/t${TEST_INDEX}"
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

assert_contains() {
    local haystack="$1"
    local needle="$2"
    local context="${3:-assert_contains}"
    if [[ "${haystack}" != *"${needle}"* ]]; then
        printf '  %s: expected output to contain %q\n  actual: %s\n' "${context}" "${needle}" "${haystack}" >&2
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

write_mock_owo_mux() {
    local bin_path="$1"
    local record_file="$2"
    cat > "${bin_path}" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
exec python3 -I - "__RECORD_FILE__" "$@" <<'PY'
import json, os, signal, socket, stat, struct, sys, zlib

record_file = sys.argv[1]
args = sys.argv[2:]

sock_path = os.environ.get("OWO_MUX_SOCKET_PATH", "")
i = 0
while i < len(args):
    if args[i] == "--socket" and i + 1 < len(args):
        sock_path = args[i + 1]
        i += 2
    else:
        i += 1

home = os.environ.get("HOME", "")
mux_toml_path = os.path.join(home, ".config", "owo", "mux.toml")
mux_toml_mode = oct(stat.S_IMODE(os.stat(mux_toml_path).st_mode)) if os.path.exists(mux_toml_path) else None
mux_toml_body = open(mux_toml_path, encoding="utf-8").read() if os.path.exists(mux_toml_path) else ""

meta = {
    "args": args,
    "home": home,
    "tmux_tmpdir": os.environ.get("TMUX_TMPDIR", ""),
    "disable_owod": os.environ.get("OWO_MUX_DISABLE_OWOD_CLIENT", ""),
    "headless_env": os.environ.get("OWO_MUX_HEADLESS", ""),
    "socket_env": os.environ.get("OWO_MUX_SOCKET_PATH", ""),
    "mux_toml_mode": mux_toml_mode,
    "mux_toml_body": mux_toml_body,
    "calls": [],
}

def flush_record():
    with open(record_file, "w", encoding="utf-8") as fh:
        json.dump(meta, fh)

flush_record()

if os.path.exists(sock_path):
    os.unlink(sock_path)

srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
os.chmod(sock_path, 0o600)
srv.listen(8)

running = True
def stop_handler(_sig, _frame):
    global running
    running = False

signal.signal(signal.SIGTERM, stop_handler)
signal.signal(signal.SIGINT, stop_handler)

def make_test_png(mode, frame_idx):
    width, height = 16, 4
    raw = bytearray()
    for y in range(height):
        raw.append(0)  # Filter None
        for x in range(width):
            if mode == "monochrome":
                r, g, b = 12, 12, 12
            elif mode == "frozen":
                r, g, b = (x * 16) & 0xFF, (y * 60) & 0xFF, ((x + y) * 11) & 0xFF
            else:
                r = ((x * 15) + (frame_idx * 23)) & 0xFF
                g = ((y * 55) + (frame_idx * 41)) & 0xFF
                b = (((x + y) * 13) + (frame_idx * 17)) & 0xFF
            raw.extend((r, g, b, 255))

    def chunk(ctype, body):
        crc = zlib.crc32(ctype + body) & 0xFFFFFFFF
        return struct.pack(">I", len(body)) + ctype + body + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw))) + chunk(b"IEND", b"")

mock_png_mode = os.environ.get("MOCK_PNG_MODE", "diverse_diff")
shot_counter = 0

sessions = [{"session_id": 1, "host_id": "local", "title": "zsh", "active": True}]
next_id = 2

srv.settimeout(0.2)
while running:
    try:
        conn, _ = srv.accept()
    except socket.timeout:
        continue
    except OSError:
        break
    with conn:
        buf = b""
        while b"\n" not in buf:
            chunk = conn.recv(65536)
            if not chunk:
                break
            buf += chunk
        if not buf:
            continue
        req = json.loads(buf.decode("utf-8").splitlines()[0])
        req_id = req.get("id", 1)
        method = req.get("method")
        params = req.get("params") or {}
        if method == "health":
            resp = {"jsonrpc": "2.0", "id": req_id, "result": {"status": "ok", "pid": os.getpid(), "allow_orchestrate": True}}
        elif method == "tools/call":
            name = params.get("name")
            arguments = params.get("arguments") or {}
            meta["calls"].append({"name": name, "arguments": arguments})
            flush_record()
            if name == "get_state":
                payload = {"active_session_id": 1, "sessions": sessions}
            elif name == "create_session":
                sid = next_id
                next_id += 1
                s = {"session_id": sid, "host_id": arguments.get("host_id", "local"), "title": arguments.get("title", "shell"), "active": True}
                sessions.append(s)
                payload = s
            elif name == "list_sessions":
                payload = {"sessions": sessions}
            elif name == "close_session":
                sid = arguments.get("session_id")
                sessions = [s for s in sessions if s["session_id"] != sid]
                payload = {"closed": sid}
            elif name == "capture_screenshot":
                out_path = arguments["output"]
                os.makedirs(os.path.dirname(out_path), exist_ok=True)
                png_bytes = make_test_png(mock_png_mode, shot_counter)
                shot_counter += 1
                with open(out_path, "wb") as fh:
                    fh.write(png_bytes)
                payload = {"window": "main", "path": out_path, "bytes": len(png_bytes), "width": 16, "height": 4, "backend": "metal"}
            elif name == "toggle_panel":
                assert set(arguments.keys()) == {"slot"}, f"toggle_panel bad args: {arguments}"
                payload = {"ok": True}
            elif name == "send_toast":
                assert set(arguments.keys()) <= {"title", "body", "kind", "session_id", "action", "action_label"}, f"send_toast bad args: {arguments}"
                payload = {"ok": True}
            elif name == "dismiss_toasts":
                payload = {"ok": True}
            elif name == "quit":
                payload = {"quitting": True}
                running = False
            else:
                resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"unknown tool {name}"}}
                conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
                continue
            resp = {"jsonrpc": "2.0", "id": req_id, "result": {"content": [{"type": "text", "text": json.dumps(payload)}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"unknown method {method}"}}
        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))

srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
PY
SH
    python3 -I - "${bin_path}" "${record_file}" <<'PY'
import sys
path, rec = sys.argv[1], sys.argv[2]
data = open(path, encoding="utf-8").read().replace("__RECORD_FILE__", rec)
with open(path, "w", encoding="utf-8") as fh:
    fh.write(data)
PY
    chmod 0755 "${bin_path}"
}

test_help_and_arg_validation() {
    local dir="$1"
    local out rc
    out="$("${REPO_ROOT}/scripts/headless-verify.sh" --help 2>&1)"
    assert_contains "${out}" "--exec" "help mentions --exec"
    assert_contains "${out}" "--out-dir" "help mentions --out-dir"

    set +e
    out="$("${REPO_ROOT}/scripts/headless-verify.sh" --bogus 2>&1)"
    rc=$?
    set -e
    assert_eq "${rc}" "2" "unknown arg exits 2"
    assert_contains "${out}" "unknown argument" "unknown arg error message"

    set +e
    out="$("${REPO_ROOT}/scripts/headless-verify.sh" --profile invalid 2>&1)"
    rc=$?
    set -e
    assert_eq "${rc}" "2" "invalid profile exits 2"

    set +e
    out="$("${REPO_ROOT}/scripts/headless-verify.sh" --exec -- 2>&1)"
    rc=$?
    set -e
    assert_eq "${rc}" "2" "empty --exec exits 2"
}

test_builtin_flow_isolation_and_cleanup() {
    local dir="$1"
    local mock_bin="${dir}/mock-owo-mux"
    local record="${dir}/record.json"
    local out_dir="${dir}/out"
    local tmp_dir="${dir}/tmp"
    mkdir -p "${tmp_dir}"

    write_mock_owo_mux "${mock_bin}" "${record}"

    local stdout_json
    stdout_json="$("${REPO_ROOT}/scripts/headless-verify.sh" \
        --bin "${mock_bin}" \
        --tmp-root "${tmp_dir}" \
        --out-dir "${out_dir}" \
        --timeout 10)"

    assert_file_exists "${out_dir}/report.json"
    assert_file_exists "${out_dir}/01-initial.png"
    assert_file_exists "${out_dir}/02-session-created.png"
    assert_file_exists "${out_dir}/03-panel-toggled.png"
    assert_file_exists "${out_dir}/04-toast.png"

    python3 -I - "${record}" "${out_dir}/report.json" "${stdout_json}" "${tmp_dir}" <<'PY'
import json, os, sys

rec = json.load(open(sys.argv[1], encoding="utf-8"))
report = json.load(open(sys.argv[2], encoding="utf-8"))
stdout_obj = json.loads(sys.argv[3])
tmp_dir = sys.argv[4]

assert "--headless" in rec["args"], rec["args"]
assert "--allow-orchestrate" in rec["args"], rec["args"]
assert "--socket" in rec["args"], rec["args"]
assert rec["disable_owod"] == "1", rec
assert rec["headless_env"] == "1", rec
assert rec["mux_toml_mode"] == "0o600", rec["mux_toml_mode"]
assert "allow_orchestrate = true" in rec["mux_toml_body"], rec["mux_toml_body"]
assert "tmux_socket = \"owo-hv-" in rec["mux_toml_body"], rec["mux_toml_body"]
assert len(rec["socket_env"].encode("utf-8")) <= 103, rec["socket_env"]

call_names = [c["name"] for c in rec["calls"]]
for expected in ["get_state", "capture_screenshot", "create_session", "list_sessions", "toggle_panel", "send_toast", "dismiss_toasts", "close_session", "quit"]:
    assert expected in call_names, f"missing tool call {expected} in {call_names}"

assert report["status"] == "ok", report
assert stdout_obj["status"] == "ok", stdout_obj
assert len(report["screenshots"]) == 4, report["screenshots"]
for shot in report["screenshots"]:
    assert shot["backend"] == "metal", shot
    assert shot["width"] == 16 and shot["height"] == 4, shot
    assert shot["distinct_rgb_colors"] >= 16, shot

assert len(report["frame_diffs"]) == 3, report["frame_diffs"]
for diff in report["frame_diffs"]:
    assert diff["diff_pixels"] > 0, diff
    assert diff["diff_ratio"] > 0.0, diff

leftovers = os.listdir(tmp_dir)
assert leftovers == [], f"expected scratch dir cleaned up, found: {leftovers}"
PY
}

test_exec_mode_and_cleanup_on_failure() {
    local dir="$1"
    local mock_bin="${dir}/mock-owo-mux"
    local record="${dir}/record.json"
    local tmp_dir="${dir}/tmp"
    local probe_out="${dir}/probe.txt"
    mkdir -p "${tmp_dir}"

    write_mock_owo_mux "${mock_bin}" "${record}"

    set +e
    "${REPO_ROOT}/scripts/headless-verify.sh" \
        --bin "${mock_bin}" \
        --tmp-root "${tmp_dir}" \
        --timeout 10 \
        --exec -- bash -c "printf '%s|%s\n' \"\${OWO_MUX_SOCKET_PATH}\" \"\${OWO_MUX_HEADLESS_HOME}\" > \"${probe_out}\"; exit 42"
    local rc=$?
    set -e

    assert_eq "${rc}" "42" "--exec propagates child exit code"
    assert_file_exists "${probe_out}"

    python3 -I - "${record}" "${probe_out}" "${tmp_dir}" <<'PY'
import json, os, sys

rec = json.load(open(sys.argv[1], encoding="utf-8"))
probe = open(sys.argv[2], encoding="utf-8").read().strip()
tmp_dir = sys.argv[3]

sock_path, iso_home = probe.split("|", 1)
assert sock_path == rec["socket_env"], (sock_path, rec["socket_env"])
assert iso_home == rec["home"], (iso_home, rec["home"])
assert any(c["name"] == "quit" for c in rec["calls"]), f"cleanup must send quit: {rec['calls']}"
assert os.listdir(tmp_dir) == [], f"cleanup must delete scratch dir even on --exec failure: {os.listdir(tmp_dir)}"
PY
}

test_rejects_overlong_socket_path() {
    local dir="$1"
    local mock_bin="${dir}/mock-owo-mux"
    write_mock_owo_mux "${mock_bin}" "${dir}/record.json"

    local long_dir="${dir}/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    mkdir -p "${long_dir}"

    set +e
    local out
    out="$("${REPO_ROOT}/scripts/headless-verify.sh" --bin "${mock_bin}" --tmp-root "${long_dir}" 2>&1)"
    local rc=$?
    set -e
    assert_eq "${rc}" "1" "overlong socket path exits 1"
    assert_contains "${out}" "103-byte" "reports 103-byte sun_path limit"
}

test_rejects_monochrome_screenshot() {
    local dir="$1"
    local mock_bin="${dir}/mock-owo-mux"
    local out_dir="${dir}/out"
    local tmp_dir="${dir}/tmp"
    mkdir -p "${tmp_dir}"
    write_mock_owo_mux "${mock_bin}" "${dir}/record.json"

    set +e
    local out
    out="$(MOCK_PNG_MODE=monochrome "${REPO_ROOT}/scripts/headless-verify.sh" \
        --bin "${mock_bin}" --tmp-root "${tmp_dir}" --out-dir "${out_dir}" --timeout 10 2>&1)"
    local rc=$?
    set -e
    assert_eq "${rc}" "1" "monochrome screenshot must fail with exit 1"
    assert_contains "${out}" "color-diversity gate" "reports color-diversity failure"
}

test_rejects_frozen_identical_frames() {
    local dir="$1"
    local mock_bin="${dir}/mock-owo-mux"
    local out_dir="${dir}/out"
    local tmp_dir="${dir}/tmp"
    mkdir -p "${tmp_dir}"
    write_mock_owo_mux "${mock_bin}" "${dir}/record.json"

    set +e
    local out
    out="$(MOCK_PNG_MODE=frozen "${REPO_ROOT}/scripts/headless-verify.sh" \
        --bin "${mock_bin}" --tmp-root "${tmp_dir}" --out-dir "${out_dir}" --timeout 10 2>&1)"
    local rc=$?
    set -e
    assert_eq "${rc}" "1" "identical frames must fail with exit 1"
    assert_contains "${out}" "pixel-diff gate failed" "reports pixel-diff failure"
}

test_build_enables_test_capture_feature() {
    local dir="$1"
    local fake_cargo="${dir}/fake-cargo"
    local cargo_log="${dir}/cargo-args.log"
    local target_dir="${dir}/target"
    local out_dir="${dir}/out"
    local tmp_dir="${dir}/tmp"
    mkdir -p "${target_dir}/debug" "${tmp_dir}"

    write_mock_owo_mux "${target_dir}/debug/owo-mux" "${dir}/record.json"

    cat > "${fake_cargo}" <<SH
#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" ]]; then
    printf '{"target_directory":"%s"}\n' "${target_dir}"
    exit 0
fi
printf '%s\n' "\$*" >> "${cargo_log}"
SH
    chmod 0755 "${fake_cargo}"

    OWO_MUX_CARGO_BIN="${fake_cargo}" \
        "${REPO_ROOT}/scripts/headless-verify.sh" \
        --tmp-root "${tmp_dir}" \
        --out-dir "${out_dir}" \
        --timeout 10 >/dev/null

    assert_file_exists "${cargo_log}"
    local logged
    logged="$(cat "${cargo_log}")"
    assert_contains "${logged}" "--features test-capture" "headless-verify build enables test-capture"
}

if [[ "${1:-}" == "--run-single" ]]; then
    shift
    test_name="$1"
    workdir="$2"
    "${test_name}" "${workdir}"
    exit 0
fi

TEST_ROOT="$(mktemp -d "${TMP_BASE}/hvtest.XXXXXX")"
trap 'rm -rf "${TEST_ROOT}"' EXIT INT TERM

run_test test_help_and_arg_validation
run_test test_builtin_flow_isolation_and_cleanup
run_test test_exec_mode_and_cleanup_on_failure
run_test test_rejects_overlong_socket_path
run_test test_rejects_monochrome_screenshot
run_test test_rejects_frozen_identical_frames
run_test test_build_enables_test_capture_feature

printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
[[ "${FAIL_COUNT}" -eq 0 ]]
