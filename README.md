# Code Buddy

Native macOS Rust desktop cockpit for organizing parallel AI coding agents (`agy`, `claude`, `codex`, etc.) across local and remote (`ssh mini`) Hosts — built as a zero-bloat, zero-prompt-injection, zero-telemetry alternative to Herdr.

## Workspace Layout

- `crates/code-buddy-core` — pure-Rust domain model (`GLOSSARY.md` types), `CockpitController`, `CockpitRuntime`, MCP JSON-RPC 2.0 protocol handler (`ControlServer`), VT key/paste encoders, and port traits (`TerminalBackend`, `SessionBackend`, `TicketSource`, `ControlServer`, `PowerAssertion`) with compile-time gated sim adapters.
- `crates/code-buddy-app` — native macOS GPUI desktop shell (`code-buddy`) with full-height Terminal Canvas backed by `libghostty-vt 1.0` (`ghostty-vt`), native local PTYs (`portable-pty`), remote `tmux -C` over SSH, docked `wry` Artifact & WASM Panels, inline GPUI Metal Fitness Frenzy Buddies on Left Sidebar Session rows, and the opt-in `code-buddy mcp` stdio server over a user-only `0o600` Unix socket.

## Development

```bash
./scripts/ci.sh check
cargo run -p code-buddy-app
```

## Pull-Only Ship (`mini`) & Update (`mbp`)

Code Buddy follows the pull-only workflow (`mini` builds and publishes into gitignored `play-kit/`; `mbp` pulls into `~/Documents/Countertop/code-buddy/`):

- **Build and publish on `mini`** (optional symlink at `~/.local/bin/code-buddy-ship`):

```bash
./scripts/ship.sh
```

- **Pull update and cleanly restart on `mbp`** (optional alias `code-buddy-update`):

```bash
./scripts/update-mbp.sh
```

- **Snapshot live sessions** (JSON to stdout, optional `--out <path>`):

```bash
./scripts/restore-sessions.sh snapshot
```

- **Restore any missing sessions from a snapshot** (idempotent via `code-buddy ctl`):

```bash
./scripts/restore-sessions.sh restore
```

- **Run the ship/update/restore mock-fixture test suite:**

```bash
./scripts/test-ship-and-update.sh
```

`./scripts/ship.sh` builds with `RUSTFLAGS="-C target-cpu=apple-m1"` by default (preserving any caller `RUSTFLAGS`) so `mini` M4 release builds run safely across all Apple Silicon Macs (`mbp` M1–M4). When Xcode's Metal Toolchain is installed (`xcodebuild -downloadComponent MetalToolchain`), `ship.sh` automatically passes `-p code-buddy-app --no-default-features` to precompile and embed GPUI's `.metallib` shaders; otherwise it warns and falls back to `runtime-shaders` (set `CODE_BUDDY_PRECOMPILED_SHADERS=1` to require precompiled shaders).

## Benchmarks & Runtime Telemetry

- **Run all 4 Cargo microbenchmarks** (`vt_pipeline`, `snapshot_bench`, `multi_session_scaling`, `buddy_sprites_bench`):

```bash
cargo bench
```

- **Capture live macOS runtime telemetry** (startup-to-health ms, visible/occluded idle wakeups/sec, 10-session flood CPU/energy):

```bash
./scripts/bench-runtime-macos.sh guide
```

## Opt-In MCP Customization Server

Code Buddy never edits your agent configs or injects system prompts automatically. While running, the desktop app listens on a user-only `0o600` Unix domain socket (`~/Library/Application Support/code-buddy/control.sock`).

To let an agent customize Panels, open URL or local HTML/WASM Artifacts, tweak themes, update Buddies, or inspect/focus Sessions and Tickets, add `code-buddy mcp` to that agent's MCP config:

**Antigravity (`agy`)** — `~/.gemini/antigravity/mcp_config.json`:
```json
{ "mcpServers": { "code-buddy": { "command": "code-buddy", "args": ["mcp"] } } }
```

**Claude Code (`claude`)** — CLI or `~/.claude.json`:
```bash
claude mcp add code-buddy -- code-buddy mcp
```

**Codex (`codex`)** — `~/.codex/config.toml`:
```toml
[mcp_servers.code-buddy]
command = "code-buddy"
args = ["mcp"]
```

### Capability Tiers (Fail-Closed by Default)

- **`customize` + `read` (default, 16 tools):** `list_panels`, `open_artifact`, `register_wasm_panel`, `reload_panel`, `set_layout`, `set_theme`, `set_buddy_species`, `set_buddy_sprite`, `set_buddy_note`, `list_sessions`, `get_session_status`, `focus_session`, `cycle_session`, `focus_next_attention`, `activate`, `list_tickets`.
- **`orchestrate` (disabled fail-closed by default, 6 tools):** `create_session`, `close_session`, `dispatch_ticket`, `send_keys`, `read_terminal`, `quit`.

### Native Control CLI (`code-buddy ctl`)

```bash
code-buddy ctl [--socket <path>] activate | quit
code-buddy ctl sessions list [--host <id>] [--status <status>]
code-buddy ctl sessions focus (<id> | --index <1..N>) [--no-activate]
code-buddy ctl sessions cycle (next | prev) [--no-activate]
code-buddy ctl sessions next-attention [--no-activate]
code-buddy ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]
code-buddy ctl sessions close [<id>]
code-buddy ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...
code-buddy ctl read [--session <id>]
```

Outputs a single JSON object on stdout and returns nonzero exit + typed error JSON (`{"error":{"code":"...","message":"..."}}`) on failure. Uses the dedicated `ctl/call` channel over the user-only `0o600` socket (restricted to the 10-command CLI allowlist) so `3-key Claude` and local shell automation work without weakening `code-buddy mcp`'s fail-closed `McpPolicy`.

### Health Probe CLI

```bash
code-buddy health [--socket <path>]
```

Probes the running desktop app's non-blocking UI heartbeat over `control.sock` with a tight timeout and prints a single JSON object (`ok`, `ui_stalled`, `not_running`, `disabled`, or `error`) with exit code `0` for `ok` and nonzero otherwise.

To opt into cross-session `orchestrate` tools, either set it in `~/.config/code-buddy/config.toml`:

```toml
[mcp]
allow_orchestrate = true
```

or pass `--allow-orchestrate` to both the desktop app (`code-buddy --allow-orchestrate`) and the specific agent's MCP entry (`code-buddy mcp --allow-orchestrate`).

## Planning & Architecture

Architecture and product decisions are tracked as a **Wayfinder** map in [GitHub Issues](https://github.com/constdecimalserrno/code-buddy/issues) and documented in `GLOSSARY.md` and `docs/adr/`.
