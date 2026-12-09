# Headless Temp-Build Verification & MCP Screenshot Gate

`scripts/headless-verify.sh` launches a temporary `owo-mux` build in full headless isolation on macOS (both `mini` and `mbp`) so agents and developers can verify features, bug fixes, and Tier 4 agentic fuzzing scenarios via live `control.sock` / MCP `tools/call` and in-process Metal `capture_screenshot` without touching a running user instance.

## Isolation Guarantees

Each run creates a private `0700` scratch directory under `--tmp-root` (defaulting to `$OWO_MUX_TMP_ROOT`, then `$TMPDIR`, then `/tmp`) and enforces:

- **No Dock icon or focus steal:** passes `--headless` (and `OWO_MUX_HEADLESS=1`), which sets `NSApplicationActivationPolicyProhibited`, uses `Application::headless()`, opens the GPUI window with `show: false, focus: false`, and skips `cx.activate(true)`.
- **Isolated `control.sock` (`<= 103` bytes, `0o600`):** binds `<run_dir>/c.sock` via `--socket` / `OWO_MUX_SOCKET_PATH` and fails fast if the resolved socket path exceeds macOS's 103-byte `sun_path` limit.
- **Isolated `HOME`, config, and `tmux` server:** creates a fresh `HOME` with `0700` `~/.config/owo/` and `0600` `mux.toml` (`schema_version = 1`, `allow_orchestrate = true`, unique `tmux_socket = "owo-hv-<pid>-<ts>"`) plus `TMUX_TMPDIR=<run_dir>/t`, so it never attaches to or kills panes on the user's live `owo-mux-local` tmux server.
- **No `owod.sock` collision:** sets `OWO_MUX_DISABLE_OWOD_CLIENT=1` so the temp instance stays 100% standalone and never hijacks the user's `owod` registration.
- **Guaranteed teardown:** an `EXIT`/`INT`/`TERM` trap sends graceful `tools/call` `quit`, terminates any straggler PID, kills the isolated `tmux -L <socket>` server, and removes the scratch directory (unless `--keep-tmp` is passed), even when a verification step or `--exec` command fails.

## Quick Start

### 1. Default Built-In Smoke + Metal Screenshot Gate

```bash
./scripts/headless-verify.sh --out-dir ./headless-shots
```

This builds `owo-mux` (or uses `--bin <path>` / `--no-build`), waits for JSON-RPC `"health"` to return `status: "ok"`, and runs:

1. `get_state` + `capture_screenshot` -> `01-initial.png`
2. `create_session` (`host_id: "local"`) + `list_sessions` + `capture_screenshot` -> `02-session-created.png`
3. `toggle_panel` (`slot: "artifact"`) + `capture_screenshot` -> `03-panel-toggled.png`
4. `send_toast` + `capture_screenshot` -> `04-toast.png` + `dismiss_toasts`
5. `close_session` + `quit`

Every PNG is validated for the 8-byte PNG signature and non-zero physical dimensions, and a machine-readable summary is written to `<out-dir>/report.json`.

### 2. Custom Feature Verification or Agentic Fuzzing (`--exec`)

Pass `--exec -- <cmd...>` to keep the isolated headless instance alive while an agent or test harness drives live flows (remote SSH sessions, Helper panel, Artifacts refresh, file drop/staging, fuzzing mutations, or `owo mcp --service mux`):

```bash
./scripts/headless-verify.sh \
  --out-dir ./feature-shots \
  --exec -- python3 ./my-feature-check.py
```

The child command receives:

- `OWO_MUX_SOCKET_PATH`: isolated `0o600` `control.sock` path (JSON-RPC `"health"`, `"tools/call"`, `"ctl/call"`)
- `OWO_MUX_HEADLESS_HOME`: isolated `HOME` containing `.config/owo/mux.toml`
- `OWO_MUX_HEADLESS_OUT_DIR`: directory for saving captured PNGs and logs
- `OWO_MUX_HEADLESS_PID`: PID of the running headless `owo-mux` process
- `OWO_MUX_HEADLESS_LOG`: stderr/stdout log file for the headless process

## CI & Offline Verification

GitHub Actions macOS VMs lack a hardware Metal display compositor, so CI runs `./scripts/test-headless-verify.sh` against a deterministic mock Unix socket server to verify CLI flags, `0600` config/socket isolation, 103-byte `sun_path` enforcement, JSON-RPC flow sequencing, and teardown-on-failure. Local macOS verification runs `./scripts/headless-verify.sh` against the real `owo-mux` binary to produce real Metal PNG screenshots before merge.
