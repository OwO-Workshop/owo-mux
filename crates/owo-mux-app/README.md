# `owo-mux-app`

Native macOS Apple Silicon GPUI desktop shell (full-height Terminal, Left Sidebar with inline animated Buddies and footer controls, collapsible Right Tickets Panel) and real OS/VT adapters for OwO Mux.

## Adapters

- `GhosttyTerminalBackend` - implements `TerminalBackend` over `libghostty-vt 1.0` (`ghostty-vt`), linking the official prebuilt macOS arm64 static library.
- `RemoteTmuxSessionBackend` / `LocalTmuxTransport` / `MultiHostSessionBackend` - implements `SessionBackend` for both persistent local `tmux -C` (`-L owo-mux-local`, `tmux >= 3.2`, `LocalSessionBackend::Tmux`) and remote SSH Hosts (such as `devbox`) over OpenSSH `ControlMaster`/`ControlPersist` (`ssh -T`, `Compression=no`) with automatic pane discovery/adoption, reconnect + `capture-pane` resync, Layer-2 `session_liveness`, clean `detach-client` shutdown, and `pane_dead_status` + OSC 7501 forwarding (see `docs/remote-ssh-hosts.md`).
- `LocalPtySessionBackend` (`LocalSessionBackend::Pty`) - ephemeral `portable-pty` fallback used when local `tmux` is unavailable, `< 3.2`, fails to start, or disabled via `[local] persistent_tmux = false`; launches the user's real login shell (`$SHELL -l`) with zero prompt injection, scrubbed universal parent-terminal env vars (`TMUX`, `TMUX_PANE`, `TERM_PROGRAM_VERSION`, `ITERM_SESSION_ID`) plus configured `[agents.*].scrub_env` entries, and `LANG=en_US.UTF-8` fallback.
- `GhTicketSource` - implements `TicketSource` via the locally authenticated `gh` CLI (resolved from `$PATH`, `~/.local/bin/gh`, or Homebrew), paired with `worktree_dispatch` (`../<repo>-wt/issue-<n>`, branch `owo/<n>-<slug>`, optional `.owo-mux/setup.sh`).
- `MacOsPowerAssertion` - implements `PowerAssertion` directly via macOS `IOKit` (`IOPMAssertionCreateWithDescription` with `kIOPMAssertPreventUserIdleSystemSleep` plus a paired `PreventSystemSleep` for AC lid-close, `IOPSCopyPowerSourcesInfo`, `IOPSGetProvidingPowerSourceType`) and `CoreGraphics` (`CGGetOnlineDisplayList`, `CGDisplayIsBuiltin`) with RAII `Drop` cleanup and zero extra crates.
- `lid_sleep` - battery lid-close override for Keep Alive (`#351`): a Micro-Approval toast, then one admin prompt running `pmset -a disablesleep 1` plus a root watchdog that restores sleep once `~/Library/Application Support/owo-mux/lid-sleep-disabled.marker` is gone or the app exits.
- `hang_detector` - always-on main-thread hang detector (`#400`): run-loop observers plus a parked watchdog; past 50 ms it samples the main stack (suspend + frame-pointer walk) and CPU vs wall, logs one `owo-mux ui hang:` line, emits an `ui-hang` signpost, and bumps `UiHeartbeat`'s `ui_hang_count` in `owo-mux health`.
- `agent_shim` - typed-agent statusline (`#371`): at launch writes `~/Library/Application Support/owo/mux/shell/` (`bin/claude`, `bin/agy` wrappers that exec `owo-mux agent-wrap`, zsh `ZDOTDIR` startup files that chain to the user's own, restore `ZDOTDIR`/`HISTFILE`, then put `bin/` first on PATH, and the version-free `owo-statusline` launcher). Local default zsh Sessions (local tmux and PTY) start with `ZDOTDIR` pointed there; nested shells and remote Hosts are untouched. The "Enable OwO status line" Micro-Approval toast writes only a `statusLine` key running `owo-statusline` into `~/.claude/settings.json`; `×` writes `status-line-offer-declined` (don't ask again).
- `UnixControlListener` / `UnixControlClient` (`control_socket`) - user-only `0o600` Unix domain socket server (`~/Library/Application Support/owo/mux/control.sock`, parent dirs `owo` and `owo/mux` `0o700`, 1-release client fallback to `owo-mux/control.sock`, stale-socket cleanup with live-instance protection, server-side fail-closed `orchestrate` gate on `tools/call`, local 10-command `ctl/call` allowlist, non-blocking UI-loop heartbeat `"health"` RPC with dedicated overflow pool), `owo-mux mcp [--allow-orchestrate]` stdio MCP bridge, `owo-mux ctl` native JSON CLI, and `owo-mux health [--socket <path>]` JSON health CLI.
- `BuddySpriteAtlas` (`buddy_sprites`, `standard_pack`, `agent_sprites`) - unified O(1) flat cache spanning Pack 1 `OwOStandard` clean-room Apache-2.0 2-color pixel companions (embedded directly from `.owo-spec/assets/owo-buddies/`: `owo-buddies-sheet.png` `512x4096` and `markers.png` `192x32` across 16 Pincer-family critters: `Pincer`, `Owo`, `Neko`, `Clack`, `Pip`, `Hex`, `Spark`, `Wisp`, `Hoot`, `Squid`, `Sprout`, `Byte`, `Moth`, `Bolt`, `Shell`, `Cloud`, `16x16` logical @4x nearest-neighbor to `64x64` Retina RGBA) and Pack 2 `Agent (Auto)` live-detected coding-agent sprites (`ClaudeCode`, `GeminiAntigravity`, `Codex`, `OpenCli`, `Shell`) across 4 poses x 8 frames, rendered lazily into 64x64 Retina BGRA8 `gpui::RenderImage` textures on GPUI Metal with zero PNG re-encoding and zero WebKit processes.
- `AmbientSliverHost` (`panels/ambient_sliver`) - optional `56 px` top-middle native GPUI ambient visualization bar aligned with the Left and Right `56 px` panel headers, rendering 21 built-in categorized presets (`Zen`, `Animation`, `Simulation`) plus declarative custom ambients directly via pure-Rust `owo_mux_core::render_ambient_nv12_planes` / `render_ambient_frame_bgra` at 24 FPS with strictly 0 Hz idle CPU when hidden, paused, occluded, or unfocused, downward GPUI drop shadow, and click-to-open `owo-mux://ambient` built-in WebView configuration Session.
- `remote_artifact` (`remote_artifact`, `panels/artifact_webview`) - allowlisted remote-Host SSH Artifact puller over the Host's warm one-off command OpenSSH `ControlPersist` socket (`shell_single_quote`), preferring `~/context/artifacts/<safe_name>.html` with `latest.html` fallback, enforcing a 32 MiB streaming cap into a `0o700` temp cache cleaned up on `Drop`/`on_app_quit`, serving strictly via loopback `ArtifactServer` with generation-counter stale suppression and optional default-off `Auto-open`.

## Build Notes

- `gpui = "=0.2.2"` depends only on `features = ["font-kit"]`, with `gpui/runtime_shaders` gated behind this crate's `runtime-shaders` feature (enabled by default so local dev/CI builds work without Xcode's downloadable `MetalToolchain`). Building with `cargo build --release -p owo-mux-app --no-default-features --bin owo-mux` (used automatically by `./scripts/ship.sh` when `xcodebuild -downloadComponent MetalToolchain` is installed) compiles and embeds precompiled `.metallib` shaders.
- Terminal mouse & selection: TUI apps requesting DECSET mouse reporting (`9/1000/1002/1003` + `1005/1006/1015/1016`) receive Left/Middle/Right press/drag/release and wheel (`64`/`65`) events (hold `Shift` to bypass for local selection/context menu); `DECSET 1007` (`ALT_SCROLL`) maps alternate-screen scroll wheel to Up/Down arrows; on the primary screen with mouse tracking off, `Option+Click` and plain zero-drag single click safely position the cursor across single-line/soft-wrapped prompts (Left/Right only) and multi-line coding-harness prompt boxes (Claude Code, Codex CLI, `agy`, via 2-phase closed-loop verification and unique inverse software cursor support, respecting `DECCKM`, wide glyphs, and OSC 133 bounds); highlighting editable prompt text and pressing unmodified `Backspace`, unmodified `Delete`, or `Cmd+X` deletes the selected range (single-line/soft-wrapped prompts via one atomic write; multi-row Layer 1 OSC 133 and Layer 2 TUI prompt boxes via 3-phase anchor-verified deletion that survives bottom-anchored box row shifts); local selection supports click-drag, double-click word, triple-click logical line (across soft wraps), Shift+click extension, contextual right-click smart copy (`Copy`, `Copy as Markdown` (box tables, bullets and code turned back into markdown; a local Claude Code pane copies the source blocks from its bound transcript), `Copy URL` / `Open URL` or `Copy Path`, `Copy Word`, `Copy Line`, OSC 133 `Copy Last Output`, `Copy Visible Screen`, `Paste`), `Cmd+Click` safe `http(s)://` URL / OSC 8 hyperlink open, `Cmd+A` / `Cmd+C` / `Cmd+Shift+C` / `Cmd+X`, and write-only OSC 52 (capped at 256 KiB, active focused Session only).
- Prompt selection-delete limits: synthetic highlight deletion is strictly all-or-nothing (capped at 2048 steps, 500 ms closed-loop budget) and refuses whenever mouse tracking is active, the alternate screen is active (`vim`/`less`), the viewport is scrolled into scrollback, the selection overlaps read-only output/borders/footers, or the selection touches collapsed paste/image chips (`[Pasted text #`, `[Image #`). Normal typing after `Cmd+C` never replaces a selection, `Cmd+X` is a no-op on refused selections, and any keypress, click, scroll, resize, window blur, or Session switch cancels an in-flight multi-row delete immediately.

## Keyboard Shortcuts

- `Cmd+N` — spawn a new local PTY Session
- `Cmd+W` — close the active Session
- `Cmd+Up` / `Cmd+Down` (or `Cmd+Option+Up` / `Cmd+Option+Down`) — focus previous / next Session
- `Cmd+S` — toggle the built-in multi-Host System Monitor WebView Session (`owo-mux://system-monitor/`)
- `Cmd+Shift+S` — toggle the searchable Session Tracker & History WebView Session (`owo-mux://session-tracker/`)
- `Cmd+B` / `Cmd+Shift+T` — toggle collapsible Right Tickets Panel
- `Cmd+Shift+V` — toggle optional top-middle `56 px` native GPUI ambient visualization bar
- `Cmd+Shift+0` — reset Panel layout back to defaults
- `Cmd+` (`Cmd=`) / `Cmd-` / `Cmd+0` — zoom terminal font size in / out (`9..=28 px`, persisted in `settings.json`) or reset to `13 px`
- `Cmd+R` / `Cmd+Shift+R` — full refresh (active terminal hard redraw via `SIGWINCH`/tmux resize bounce + Tickets sync + tmux/PTY metadata refresh)
- `Cmd+A` — select all visible terminal rows
- `Cmd+C` / `Cmd+Shift+C` / `Cmd+X` / `Cmd+V` — copy active terminal selection / copy selection or full visible screen / cut editable prompt selection (no-op on read-only output) / paste (with bracketed paste)
- `Cmd+Option+Shift+C` — copy the active terminal selection as markdown
- `Backspace` / `Delete` (unmodified, with editable prompt selection) — delete highlighted prompt text (atomic on single/soft-wrapped lines; 3-phase anchor-verified on multi-line prompt boxes)
- `Cmd+Backspace` / `Cmd+Delete` / `Cmd+Left` / `Cmd+Right` — primary-screen line-editing shortcuts (`Ctrl+U` / `Ctrl+K` / `Ctrl+A` / `Ctrl+E`; ignored on alternate screen)
- `Cmd+Click` — open safe `http(s)://` URL or OSC 8 hyperlink under the terminal cursor
- `Cmd+,` — open or focus Settings (the `owo ui mux` webview Session in Center Stage; `Cmd+W` closes it)
- `Cmd+Q` — quit OwO Mux

## Running locally

```bash
cargo run -p owo-mux-app
cargo run -p owo-mux-app -- mcp
cargo run -p owo-mux-app -- health
cargo run -p owo-mux-app -- ctl sessions list
```
