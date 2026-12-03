# `code-buddy-core`

Pure-Rust domain model, state machine (`CockpitController`), runtime coordinator (`CockpitRuntime`), Keep Alive coordinator (`KeepAliveController`), VT input encoders, and port traits for Code Buddy.

## Seams

- `TerminalBackend` (sim: `SimTerminalBackend`) - headless VT parser, screen grid, resize reflow, viewport scroll, mouse tracking/encoding (`DECSET 9/1000/1002/1003` + `1005/1006/1015/1016` + `1007 ALT_SCROLL`), OSC 133 semantic cell/prompt queries, and event queue.
- `SessionBackend` (sim: `SimSessionBackend`) - transport-agnostic Session lifecycle (local native PTYs, `tmux -CC` over SSH on remote Hosts, or sim).
- `TicketSource` (sim: `SimTicketSource`) - pluggable async Ticket tracker port, Frontier/Active/Blocked grouping, `~/.config/code-buddy/config.toml` parser, and worktree Dispatch planner.
- `PowerAssertion` (sim: `SimPowerAssertion`) - unprivileged idle-sleep assertion lifecycle and local AC/battery + external display probing.
- `BuddyStateController` (`buddies`, value seam `now_ms: u64`) - deterministic `SessionStatus` -> `BuddyPose` animation state machine, compact Ticket/project pill labels, and validated species/note/custom-RGBA override seams.
- `ControlServer` (sim: `SimControlServer`) - pure-Rust zero-dependency MCP JSON-RPC 2.0 handler (`McpServer`), two-tier `McpPolicy` capability router (`customize` + `read` default with 16 tools including `activate`/`cycle_session`/`focus_next_attention`, `orchestrate` fail-closed with 6 tools), local `ctl/call` session/terminal allowlist + key-name parser, lock-free UI heartbeat watchdog (`UiHeartbeat`, `HealthReport`, `HealthStatus`), `ThemeColors` presets/overrides, `[mcp]` `config.toml` parser, plus zero-dependency `json` (`JsonValue`, `parse_json`, `decode_base64`) and `theme` (`ThemePreset`, `ThemeColors`, `ThemeOverrides`) modules.

## Protocol & Config

- `tmux_control` - pure-Rust streaming `tmux -C` / `-CC` wire-protocol parser, command encoders (`refresh-client -C`, `send-keys -H`, `capture-pane`, `pause-after`), and flow-control state machine.
- `host_config` - strict `~/.config/code-buddy/config.toml` parser and OpenSSH `ControlMaster`/`ControlPersist` argument builder.
- `ambient` - pure-Rust ambient visualization preset/state model, atomic `0o600` `ambient.json` persistence, and native 4-preset pixel shader (`Aurora Drift`, `Liquid Plasma`, `Breathing Moiré`, `Lava Flow`).
- `settings` - pure-Rust `AppSettings` and `DefaultSidebarMode` model with forward-compatible JSON parsing and atomic `0o600` `settings.json` persistence (`~/Library/Application Support/code-buddy/settings.json`).
