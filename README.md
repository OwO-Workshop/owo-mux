<p align="center"><img src="docs/logo.png" width="160" alt="OwO Mux logo: a black Big Sur squircle with a dark-gray terminal monitor, neutral-gray UwU screen face, and a prompt chevron on the chin"></p>

# OwO Mux

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)

Native macOS Rust desktop cockpit for organizing parallel AI coding agents (`agy`, `claude`, `codex`, etc.) across local and remote SSH Hosts — built as a zero-bloat, zero-prompt-injection, zero-telemetry alternative to Herdr.

## Workspace Layout

- `crates/owo-mux-core` — pure-Rust domain model (`GLOSSARY.md` types), `CockpitController`, `CockpitRuntime`, MCP JSON-RPC 2.0 protocol handler (`ControlServer`), VT key/paste encoders, and port traits (`TerminalBackend`, `SessionBackend`, `TicketSource`, `ControlServer`, `PowerAssertion`) with compile-time gated sim adapters.
- `crates/owo-mux-app` — native macOS GPUI desktop shell (`owo-mux`) with full-height Terminal Canvas backed by `libghostty-vt 1.0` (`ghostty-vt`), native local PTYs (`portable-pty`), remote `tmux -C` over SSH, docked `wry` Artifact & WASM Panels, inline GPUI Metal Fitness Frenzy Buddies on Left Sidebar Session rows, and the opt-in `owo-mux mcp` stdio server over a user-only `0o600` Unix socket.

## Development

```bash
./scripts/ci.sh check
cargo run -p owo-mux-app
```

## Local Ship & Remote Pull Update

Build a local release into gitignored `play-kit/` (and `~/.cargo/bin/owo-mux`), or pull an existing build from a remote build host into `~/.local/share/owo-mux`:

- **Build and publish locally:**

```bash
./scripts/ship.sh
```

- **Pull update from a remote build host and cleanly restart:**

```bash
./scripts/update-from-remote.sh --source <ssh-host>:<path/to/play-kit/>
```

- **Snapshot live sessions** (JSON to stdout, optional `--out <path>`):

```bash
./scripts/restore-sessions.sh snapshot
```

- **Restore any missing sessions from a snapshot** (idempotent via `owo-mux ctl`):

```bash
./scripts/restore-sessions.sh restore
```

- **Run the ship/update/restore mock-fixture test suite:**

```bash
./scripts/test-ship-and-update.sh
```

`./scripts/ship.sh` builds with `RUSTFLAGS="-C target-cpu=apple-m1"` by default (preserving any caller `RUSTFLAGS`) so release builds run safely across all Apple Silicon Macs (M1–M4). When Xcode's Metal Toolchain is installed (`xcodebuild -downloadComponent MetalToolchain`), `ship.sh` automatically passes `-p owo-mux-app --no-default-features` to precompile and embed GPUI's `.metallib` shaders; otherwise it warns and falls back to `runtime-shaders` (set `OWO_MUX_PRECOMPILED_SHADERS=1` to require precompiled shaders).

## Download & Releases

Signed and Apple-notarized Apple Silicon (macOS 13+) installers are published on [GitHub Releases](https://github.com/OwO-Workshop/owo-mux/releases) for every `v*` tag (`OwOMux-<tag>-arm64.dmg` and `SHA256SUMS.txt`):

1. Download `OwOMux-<tag>-arm64.dmg` (and optionally `SHA256SUMS.txt`) from the latest release.
2. Open the `.dmg` and drag **OwO Mux.app** into **Applications**.
3. Verify integrity and Apple notarization if desired:

```bash
shasum -a 256 -c SHA256SUMS.txt
spctl --assess --type open --context context:primary-signature --verbose=2 OwOMux-<tag>-arm64.dmg
codesign --verify --deep --strict "/Applications/OwO Mux.app"
```

### Cutting a Signed Release (Maintainers)

1. Run the interactive local signing wizard once to validate your Developer ID `.p12` and App Store Connect `.p8` key and upload the 6 required GitHub Actions secrets (never printed or written to `.env`):

```bash
./scripts/setup-signing-wizard.sh --check   # inspect which secrets are already set (read-only)
./scripts/setup-signing-wizard.sh           # guided upload via gh secret set
```

2. Tag and push to trigger `.github/workflows/release-dmg.yml` on `macos-15` (which runs CI + packaging tests, signs with Developer ID, notarizes and staples the `.dmg`, and publishes the GitHub Release; tag pushes always fail closed with `--require-signing`):

```bash
git tag v0.1.0 && git push origin v0.1.0
```

For local ad-hoc development `.app` / `.dmg` packaging without Apple credentials, use `./scripts/package-dmg.sh` below.

## macOS App Bundle & `.dmg` Packaging

Package an Apple Silicon `OwO Mux.app` (`dev.constdecimalserrno.owo-mux`), compressed `OwOMux-<version>-arm64.dmg` (with Terminal Buddy vector `AppIcon.icns`, Retina `.background/background.tiff`, `/Applications` symlink, and volume icon), and `SHA256SUMS.txt` into gitignored `dist/`:

```bash
# Local ad-hoc signed .app + .dmg
./scripts/package-dmg.sh

# Package an already-built binary with an explicit version
./scripts/package-dmg.sh --no-build --bin play-kit/owo-mux --version 0.1.0 --out-dir dist

# Regenerate docs/logo.png and AppIcon.iconset + Retina DMG backgrounds
swift scripts/icon.swift --ad-hoc "${TMPDIR:-/tmp}/owo-mux-icon" docs/logo.png

# Run the icon + DMG packaging test suite
./scripts/test-package-dmg.sh
```

Set `OWO_MUX_SIGN_IDENTITY` together with either `APPLE_NOTARY_KEYCHAIN_PROFILE` or (`APPLE_NOTARY_KEY_PATH`, `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`) to sign with hardened runtime + timestamp, notarize via `xcrun notarytool submit --wait`, staple with `xcrun stapler staple`, and verify with `codesign` + `spctl`. Pass `--require-signing` in release CI to fail closed if signing credentials are missing.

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

OwO Mux never edits your agent configs or injects system prompts automatically. While running, the desktop app listens on a user-only `0o600` Unix domain socket (`~/Library/Application Support/owo-mux/control.sock`).

To let an agent customize Panels, open URL or local HTML/WASM Artifacts, tweak themes, update Buddies, or inspect/focus Sessions and Tickets, add `owo-mux mcp` to that agent's MCP config:

**Antigravity (`agy`)** — `~/.gemini/antigravity/mcp_config.json`:
```json
{ "mcpServers": { "owo-mux": { "command": "owo-mux", "args": ["mcp"] } } }
```

**Claude Code (`claude`)** — CLI or `~/.claude.json`:
```bash
claude mcp add owo-mux -- owo-mux mcp
```

**Codex (`codex`)** — `~/.codex/config.toml`:
```toml
[mcp_servers.owo-mux]
command = "owo-mux"
args = ["mcp"]
```

### Capability Tiers (Fail-Closed by Default)

- **`customize` + `read` (default, 25 tools):** `get_state`, `list_panels`, `toggle_panel`, `reset_layout`, `open_artifact`, `close_artifact`, `register_wasm_panel`, `reload_panel`, `set_layout`, `set_theme`, `get_keep_alive_status`, `toggle_keep_alive`, `set_keep_alive_popover`, `set_buddy_species`, `set_buddy_sprite`, `set_buddy_note`, `list_sessions`, `get_session_status`, `focus_session`, `cycle_session`, `focus_next_attention`, `activate`, `list_tickets`, `set_ticket_filter`, `focus_ticket`.
- **`orchestrate` (disabled fail-closed by default, 11 tools):** `create_session`, `close_session`, `dispatch_ticket`, `open_ticket_launcher`, `select_launcher_host`, `select_launcher_agent`, `confirm_ticket_launcher`, `cancel_ticket_launcher`, `send_keys`, `read_terminal`, `quit`.

### Native Control CLI (`owo-mux ctl`)

```bash
owo-mux ctl [--socket <path>] state | activate | quit
owo-mux ctl sessions list [--host <id>] [--status <status>]
owo-mux ctl sessions focus (<id> | --index <1..N>) [--no-activate]
owo-mux ctl sessions cycle (next | prev) [--no-activate]
owo-mux ctl sessions next-attention [--no-activate]
owo-mux ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]
owo-mux ctl sessions close [<id>]
owo-mux ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...
owo-mux ctl read [--session <id>]
owo-mux ctl panels list | toggle <slot> | set-layout [...] | reset-layout
owo-mux ctl theme set <owo-brass|midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light>
owo-mux ctl keep-alive status | toggle | popover (open | close | toggle)
owo-mux ctl artifact open (--url <url> | --path <path>) [--title <t>] | reload [--panel <id>] | close
owo-mux ctl wasm register --id <id> [--title <t>] --path <wasm_dir> [--no-open]
owo-mux ctl tickets list | filter (all|current-repo|frontier|active|blocked) | refresh | focus <ticket_id> | dispatch <ticket_id> [--host <id>] [--agent <agent>] | launcher (open|select-host|select-agent|confirm|cancel)
```

Outputs a single JSON object on stdout and returns nonzero exit + typed error JSON (`{"error":{"code":"...","message":"..."}}`) on failure. Uses the dedicated `ctl/call` channel over the user-only `0o600` socket (restricted to the 32-command CLI allowlist) so `3-key Claude`, local shell automation, and Tier 4 `/agent-fuzzing` work without weakening `owo-mux mcp`'s fail-closed `McpPolicy`. See [`docs/cli-control.md`](docs/cli-control.md) for the complete JSON schemas, exit codes, and `3-key Claude` Wooting UwU snippets for local and remote Hosts.

### Health Probe CLI

```bash
owo-mux health [--socket <path>]
```

Probes the running desktop app's non-blocking UI heartbeat over `control.sock` with a tight timeout and prints a single JSON object (`ok`, `ui_stalled`, `not_running`, `disabled`, or `error`) with exit code `0` for `ok` and nonzero otherwise.

To opt into cross-session `orchestrate` tools, either set it in `~/.config/owo/mux.toml`:

```toml
[mcp]
allow_orchestrate = true
```

or pass `--allow-orchestrate` to both the desktop app (`owo-mux --allow-orchestrate`) and the specific agent's MCP entry (`owo-mux mcp --allow-orchestrate`).

## Planning & Architecture

Architecture and product decisions are tracked as a **Wayfinder** map in [GitHub Issues](https://github.com/OwO-Workshop/owo-mux/issues) and documented in `GLOSSARY.md` and `docs/adr/`.

## License & Governance

Licensed under the [Apache License, Version 2.0](LICENSE) (`Apache-2.0`).

- **Contributing (No CLA):** See [CONTRIBUTING.md](CONTRIBUTING.md) - contributions follow **Inbound = Outbound** under `Apache-2.0` (no CLA required; optional DCO `Signed-off-by`).
- **Security:** Report vulnerabilities privately via GitHub Security Advisories as described in [SECURITY.md](SECURITY.md).
- **Trademarks & Non-Affiliation:** See [TRADEMARK.md](TRADEMARK.md). This project (part of **The OwO Line** by `constdecimalserrno`) is **not affiliated with, endorsed by, or sponsored by OWO / OWO Haptics (Boreal Technology S.L.)**.
