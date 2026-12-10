<p align="center"><img src="docs/logo.png" width="160" alt="OwO Mux logo: a violet gradient squircle with an OwO face and 2x2 terminal grid"></p>

# OwO Mux

[![Apple Silicon M-Series](https://img.shields.io/badge/Apple_Silicon-M--Series_(arm64)-C8A86B?style=flat-square&labelColor=17191D)](.owo-spec/policies/apple-silicon-performance.md)
[![100% FOSS — Apache-2.0](https://img.shields.io/badge/100%25_FOSS-Apache--2.0-56D364?style=flat-square&labelColor=17191D)](LICENSE)
[![Zero-Network Core](https://img.shields.io/badge/Zero--Network-Core-39C5CF?style=flat-square&labelColor=17191D)](.owo-spec/CHARTER.md)
[![Security-to-a-Fault](https://img.shields.io/badge/Security-Fail_Closed-7C5CFF?style=flat-square&labelColor=17191D)](.owo-spec/policies/security.md)

Native Apple Silicon (`aarch64-apple-darwin`) Rust/GPUI Metal Agent Cockpit for running parallel coding agents across local PTYs and remote SSH (`tmux -CC`) hosts with clean-room 2-color **OwO Buddy** pixel companions - Layer 1 of **[The OwO Line](https://constdecimalserrno.dev/owo/)**.

> Works with any CLI or MCP coding agent - Claude Code, Codex, Antigravity, OpenCode, Goose, Cursor, Aider, or your own shell scripts. Free and open source forever, zero telemetry, zero prompt injection, zero vendor lock-in.

**Built exclusively for Apple Silicon M-series Macs (`M1`-`M4+`, macOS 13+):** `OwO Mux` renders natively on Metal via GPUI and `libghostty-vt 1.0`, keeps a **Zero-Network Core** (only user-launched agents, shells, `gh`, or SSH sessions running inside a PTY touch the network), and enforces an **Anti-Everything-App** boundary — it stays strictly the Agent Cockpit and leaves modular installers, local voice/ASR (`OwO Speak`), hardware firmware flashing, and standalone global MCP routing (`OwO Control` / `owo mcp`) outside `OwO Mux.app`.

## The OwO Line

Every tool in **[The OwO Line](https://constdecimalserrno.dev/owo/)** works standalone with zero lock-in and shares one visual language, charter, and security contract.

| Layer | Product(s) | Repository | What it does |
|---|---|---|---|
| **Common Hub** | **OwO Spec** | [`OwO-Workshop/owo-spec`](https://github.com/OwO-Workshop/owo-spec) | Master charter, security & Apple Silicon policies, product design docs, JSON Schemas (`schemas/v1/`), Brand Kit, tokens |
| **Layer 0** | **OwO Harness & OwO Monitor** | [`OwO-Workshop/owo-harness`](https://github.com/OwO-Workshop/owo-harness) | Agent-agnostic native plugin rules, skills, guides, status line, browser control panel, and native Apple Silicon Rust TUI keep-awake dashboard |
| **Layer 1 (Control)** | **OwO Control**, `owo` CLI, `owo ui` & `owo mcp` | [`OwO-Workshop/owo-control`](https://github.com/OwO-Workshop/owo-control) | Mandatory shared runtime core (`Formula/owo.rb`): `owo` CLI, zero-network `owo ui` local WebView server, `owo-config-core`, standalone `owo mcp` router, `owo-hw-broker`, and `owo-fetch` 3-zone verified installer |
| **Layer 1 (Cockpit)** | **OwO Mux & OwO Buddy** *(this repo)* | **[`OwO-Workshop/owo-mux`](https://github.com/OwO-Workshop/owo-mux)** | **Native Apple Silicon Rust/GPUI Metal Agent Cockpit for parallel local & remote SSH agent sessions with clean-room 2-color pixel companions** |
| **Layer 1 (Voice)** | **OwO Speak** | [`OwO-Workshop/owo-speak`](https://github.com/OwO-Workshop/owo-speak) | Native Apple Silicon zero-network local dictation and encrypted `.owoe` raw meeting transcription |
| **Layer 2 (Hardware)** | **OwO Terminal & OwO Pad** | [`OwO-Workshop/owo-hardware`](https://github.com/OwO-Workshop/owo-hardware) | 100% FOSS (`build123d` + `KiCad 10` + `Blender 5.2.1 LTS`) CNC aluminum/brass AMOLED/audio companion (`ESP32-S3`) and snap-on 3-key hot-swap keypad (`RP2040`/QMK), configured via `owo ui hardware` (+ static web fallback) |
| **Layer 2 (Dev)** | **OwO Macros** | [`OwO-Workshop/owo-macros`](https://github.com/OwO-Workshop/owo-macros) | Headless Apple Silicon global-hotkey & macro daemon (`OwO Macros.app`, `owo ui macros`, `owo_macros_*` MCP) |
| **Layer 2 (Maker)** | **OwO Maker** | [`OwO-Workshop/owo-maker`](https://github.com/OwO-Workshop/owo-maker) | Local-only `ADR-0014` CAD/ECAD/Blender/DFM toolchain (`build123d`, `KiCad 10`, `Blender`, offline PCBWay/DFM; `owo ui maker`, `owo_maker_*` MCP) |
| **Layer 2 (Maker)** | **OwO Print** | [`OwO-Workshop/owo-print`](https://github.com/OwO-Workshop/owo-print) | Lean standalone LAN-only 3D printer control & headless slicing (`owo-print`, `owo-printd`, `owo ui print`, `owo_print_*` MCP) |
| **Distribution** | **Homebrew Tap** | [`OwO-Workshop/homebrew-owo`](https://github.com/OwO-Workshop/homebrew-owo) | À-la-carte Apple Silicon (`aarch64-apple-darwin`) Homebrew casks & formulae (`brew tap OwO-Workshop/owo`) under the Mandatory Shared Runtime Core Rule (`depends_on "owo"`; zero forced sibling installs) + 3 Persona Suite meta-formulae (**OwO Dev**, **OwO Maker**, **OwO Hardware**) |

## Works with Any Agent

Agents run unmodified inside real native PTYs or remote SSH `tmux -CC` panes — zero wrapper shims, zero silent edits to `~/.claude`, `~/.codex`, or `~/.gemini`, and zero prompt injection. Live status (`Running`, `NeedsAttention`, `Stopped`, `Error`) is detected passively via OSC 7501/133/9, focus reporting, and process liveness; MCP configs below are strictly optional adapters.

| Agent | Native PTY / SSH Execution | Optional Adapter Integration |
|---|---|---|
| **Claude Code** (`claude`) | Built-in `[agents.claude]` profile, `CLAUDECODE` env scrub, auto-detected icon | Optional `owo mcp --service mux` adapter (`claude mcp add`) + `owo mux` |
| **Codex** (`codex`) | Built-in `[agents.codex]` profile, native PTY & remote `tmux -CC` | Optional `owo mcp --service mux` adapter (`~/.codex/config.toml` example) + `owo mux` |
| **Antigravity** (`agy`) | Built-in `[agents.agy]` profile, direct usage/transcript telemetry | Optional `owo mcp --service mux` adapter (`~/.gemini/antigravity/mcp_config.json` example) + `owo mux` |
| **OpenCode** (`opencode`) | Built-in `[agents.opencode]` profile, native PTY & remote `tmux -CC` | Optional stdio MCP adapter (`owo mcp --service mux`) + `owo mux` |
| **Goose** (`goose`) | Built-in `[agents.goose]` profile, native PTY & remote `tmux -CC` | Optional stdio MCP adapter (`owo mcp --service mux`) + `owo mux` |
| **Cursor** (`cursor` CLI) | Runs directly in local/remote PTY via custom `[agents.*]` profile | Optional stdio MCP adapter (`owo mcp --service mux`) + `owo mux` |
| **Aider** (`aider`) | Built-in `[agents.aider]` profile, native PTY & remote `tmux -CC` | Unified `owo mux` CLI & passive artifact stream discovery |
| **Any CLI / MCP / Shell** | Declarative `[agents.<id>]` profile in `~/.config/owo/mux.toml` or plain `zsh` | Dedicated `0o600` `AF_UNIX` JSON-RPC 2.0 socket (`owo mux` / `owo mcp --service mux`) |

## Workspace Layout

- `crates/owo-mux-core` — pure-Rust domain model (`GLOSSARY.md` types), `CockpitController`, `CockpitRuntime`, MCP JSON-RPC 2.0 protocol handler (`ControlServer`), VT key/paste encoders, benchmark-gated `aarch64` NEON scanners, and port traits (`TerminalBackend`, `SessionBackend`, `TicketSource`, `ControlServer`, `PowerAssertion`) with compile-time gated sim adapters.
- `crates/owo-mux-app` — native Apple Silicon macOS GPUI Metal desktop shell (`OwO Mux.app/Contents/MacOS/owo-mux`) with full-height Terminal Canvas backed by `libghostty-vt 1.0` (`ghostty-vt`), native local PTYs (`portable-pty`), remote `tmux -CC` over SSH, Sticky Sessions & Collapsible Folders, Tickets + 1-click worktree dispatch, passive Artifact discovery, quiet `+` opt-in sibling add-ons (`OwO Speak` Transcripts, `OwO Harness` usage), inline GPUI Metal **OwO Buddies** on Left Sidebar Session rows, and a user-only `0o600` Unix control socket consumed by the unified `owo` CLI (`owo mux`, `owo health --service mux`, `owo mcp --service mux`).
- `.owo-spec/` — read-only synced mirror of [`OwO-Workshop/owo-spec`](https://github.com/OwO-Workshop/owo-spec) verified in CI (`check-owo-spec.yml`). See [`.owo-spec/products/owo-mux.md`](.owo-spec/products/owo-mux.md) for the full product design doc.

## Development

```bash
./scripts/ci.sh check
cargo run -p owo-mux-app
```

## Local Ship & Remote Pull Update

Build a local release into gitignored `play-kit/`, or pull an existing build from a remote build host into `~/.local/share/owo-mux` (no `$PATH` `owo-mux` binary shim is installed; use `owo mux` on `$PATH`):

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

- **Restore any missing sessions from a snapshot** (idempotent):

```bash
./scripts/restore-sessions.sh restore
```

- **Run the ship/update/restore mock-fixture test suite:**

```bash
./scripts/test-ship-and-update.sh
```

`./scripts/ship.sh` builds with `RUSTFLAGS="-C target-cpu=apple-m1"` by default (preserving any caller `RUSTFLAGS`) so release builds run safely across all Apple Silicon Macs (M1–M4). When Xcode's Metal Toolchain is installed (`xcodebuild -downloadComponent MetalToolchain`), `ship.sh` automatically passes `-p owo-mux-app --no-default-features` to precompile and embed GPUI's `.metallib` shaders; otherwise it warns and falls back to `runtime-shaders` (set `OWO_MUX_PRECOMPILED_SHADERS=1` to require precompiled shaders).

## Download & Releases

Signed and Apple-notarized Apple Silicon (macOS 13+) installers are published on [GitHub Releases](https://github.com/OwO-Workshop/owo-mux/releases) for every `v*` tag (`OwO-Mux-<version>-arm64.dmg`, `SHA256SUMS.txt`, and offline `.sigstore.json` bundles):

1. Download `OwO-Mux-<version>-arm64.dmg` (and optionally `SHA256SUMS.txt`) from the latest release.
2. Open the `.dmg` and drag **OwO Mux.app** into **Applications**.
3. Verify integrity and Apple notarization if desired:

```bash
shasum -a 256 -c SHA256SUMS.txt
spctl --assess --type open --context context:primary-signature --verbose=2 OwO-Mux-<version>-arm64.dmg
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

Package an Apple Silicon `OwO Mux.app` (`dev.constdecimalserrno.owo-mux`), compressed `OwO-Mux-<version>-arm64.dmg` (with Figma-sourced `AppIcon.icns`, Retina `.background/background.tiff`, `/Applications` symlink, and volume icon), and `SHA256SUMS.txt` into gitignored `dist/`:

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

- **Run all 8 Cargo microbenchmarks** (`vt_pipeline`, `snapshot_bench`, `multi_session_scaling`, `buddy_sprites_bench`, `terminal_canvas_bench`, `palette_bench`, `ambient_bench`, `frame_e2e`); each takes at least 100 samples after a warmup at user-interactive QoS and prints p50/p95/p99 plus MAD:

```bash
cargo bench
```

- **Record a per-commit baseline** in `bench/baselines/<machine-class>/<short-sha>.json` (commit first; refuses while macOS reports thermal throttling):

```bash
./scripts/bench.sh
```

- **Regression gate:** `./scripts/ship.sh` runs `./scripts/bench.sh --gate`, a quick subset, and warns when a p50 is more than 10% worse than the newest baseline for this machine class. `./scripts/ship.sh --strict` fails instead.

- **Capture live macOS runtime telemetry** (startup-to-health ms, visible/occluded idle wakeups/sec, 10-session flood CPU/energy):

```bash
./scripts/bench-runtime-macos.sh guide
```

## Opt-In MCP Customization Server (`owo mcp --service mux`)

OwO Mux never edits your agent configs or injects system prompts automatically. While running, the desktop app listens on a user-only `0o600` Unix domain socket (`~/Library/Application Support/owo/mux/control.sock`) and registers its `AbilityManifest` with `owod` when available.

To let an agent customize Panels, open URL or local HTML/WASM Artifacts, tweak themes, update Buddies, or inspect/focus Sessions and Tickets, add `owo mcp --service mux` as an optional adapter in that agent's MCP config:

**Antigravity (`agy`)** — `~/.gemini/antigravity/mcp_config.json`:
```json
{ "mcpServers": { "owo-mux": { "command": "owo", "args": ["mcp", "--service", "mux"] } } }
```

**Claude Code (`claude`)** — CLI or `~/.claude.json`:
```bash
claude mcp add owo-mux -- owo mcp --service mux
```

**Codex (`codex`)** — `~/.codex/config.toml`:
```toml
[mcp_servers.owo-mux]
command = "owo"
args = ["mcp", "--service", "mux"]
```

### Capability Tiers (Fail-Closed by Default)

- **`customize` + `read` (default, 86 tools):** Full read/customize parity covering cockpit state, settings, folders, session history/tmux discovery, themes, palettes, ambients, buddies, panels, artifacts, tickets, Keep Alive, OwO Speak transcripts, and refresh triggers (see [docs/cli-control.md](docs/cli-control.md) for the complete catalog).
- **`orchestrate` (opt-in, 29 tools — disabled fail-closed by default):** `create_session`, `close_session`, `close_folder`, `attach_tmux_pane`, `reopen_closed_session`, `clear_all_sessions`, `clear_scrollback`, `copy_terminal_screen`, `share_artifact_gist`, `ensure_helper_session`, `restart_helper_session`, `insert_speak_transcript`, `nudge_daily_audit`, `dispatch_ticket`, `open_ticket_launcher`, `select_launcher_host`, `select_launcher_agent`, `confirm_ticket_launcher`, `cancel_ticket_launcher`, `send_keys`, `read_terminal`, `capture_screenshot`, `launch_configured_app`, `launch_preset`, `add_remote_host`, `remove_remote_host`, `manage_addon`, `request_orchestrate`, `quit`.

### Unified Control CLI (`owo mux`)

All OwO Mux actions are discovered dynamically via `abilities.get` -> `command.invoke` through the single `$PATH` `owo` CLI (run `owo mux --help` for the live schema-generated list):

```bash
owo mux --help
owo mux get-state
owo mux activate
owo mux quit
owo mux list-sessions [--host-id <id>] [--status <status>]
owo mux focus-session [--session-id <id> | --index <1..N>] [--activate <bool>]
owo mux cycle-session --direction <next|prev> [--activate <bool>]
owo mux focus-next-attention [--activate <bool>]
owo mux create-session [--host-id <id>] [--title <t>] [--working-directory <dir>] [--program <p>]
owo mux close-session [--session-id <id>]
owo mux send-keys [--session-id <id>] [--text <str>] [--enter <bool>]
owo mux read-terminal [--session-id <id>]
owo mux list-panels
owo mux set-theme --preset <owo-brass|midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light>
owo mux list-tickets
```

Outputs a single JSON object on stdout and returns nonzero exit + typed error JSON (`{"error":{"code":"...","message":"..."}}`) on failure. Routes over `owod.sock` with standalone `control.sock` fallback so **OwO Macros** / **OwO Pad** (and compatible Wooting UwU keypads), local shell automation, and Tier 4 `/agent-fuzzing` work without weakening `owo mcp`'s fail-closed `McpPolicy`. See [`docs/cli-control.md`](docs/cli-control.md) for the complete JSON schemas, exit codes, direct `control.sock` `ctl/watch_stage` streaming protocol, and hotkey integration snippets.

### Health Probe CLI (`owo health --service mux`)

```bash
owo health --service mux
```

Probes the running desktop app's non-blocking UI heartbeat over `owod.sock` / `control.sock` with a tight timeout and prints a single JSON object (`ok`, `ui_stalled`, `not_running`, `disabled`, or `error`) with exit code `0` for `ok` and nonzero otherwise.

To opt into cross-session `orchestrate` tools, either set it in `~/.config/owo/mux.toml`:

```toml
[mcp]
allow_orchestrate = true
```

or pass `--allow-orchestrate` when launching the desktop app (`"/Applications/OwO Mux.app/Contents/MacOS/owo-mux" --allow-orchestrate`).

## Planning & Architecture

Architecture and product decisions are tracked as a **Wayfinder** map in [GitHub Issues](https://github.com/OwO-Workshop/owo-mux/issues) and documented in `GLOSSARY.md`, `docs/adr/`, and [`.owo-spec/products/owo-mux.md`](.owo-spec/products/owo-mux.md).

## License & Governance

- **License:** [Apache License, Version 2.0](LICENSE) (`Apache-2.0`) — No CLA (**Inbound = Outbound**; optional DCO `Signed-off-by`).
- **Governance:** [Master Charter](.owo-spec/CHARTER.md) · [Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Trademark Policy](TRADEMARK.md)
- **Trademarks & Non-Affiliation:** **The OwO Line** (`OwO Control`, `OwO Mux`, `OwO Buddy`, `OwO Speak`, `OwO Terminal`, `OwO Pad`, `OwO Macros`, `OwO Maker`, `OwO Print`, `OwO Harness`, `OwO Monitor`) is an independent open-source project by [`constdecimalserrno`](https://constdecimalserrno.dev/owo/) (`@const_errno`). It is **not affiliated with, endorsed by, or sponsored by OWO / OWO Haptics / OWO Game (Boreal Technology S.L.)**, maker of wearable haptic gaming vests. `Claude` (Anthropic), `Codex` (OpenAI), `Antigravity` (Google), `Cursor`, `Wooting` / `UwU`, and other third-party names are trademarks of their respective owners and are used strictly for nominative compatibility.
