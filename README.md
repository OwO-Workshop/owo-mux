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

- **`customize` + `read` (default):** `list_panels`, `open_artifact`, `register_wasm_panel`, `reload_panel`, `set_layout`, `set_theme`, `set_buddy_species`, `set_buddy_sprite`, `set_buddy_note`, `list_sessions`, `get_session_status`, `focus_session`, `activate`, `list_tickets`.
- **`orchestrate` (disabled fail-closed by default):** `create_session`, `dispatch_ticket`, `send_keys`.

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
