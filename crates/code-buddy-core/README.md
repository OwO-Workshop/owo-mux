# `code-buddy-core`

Pure-Rust domain model, state machine (`CockpitController`), runtime coordinator (`CockpitRuntime`), Keep Alive coordinator (`KeepAliveController`), VT input encoders, and port traits for Code Buddy.

## Seams

- `TerminalBackend` (sim: `SimTerminalBackend`) - headless VT parser, screen grid, resize reflow, viewport scroll, and event queue.
- `SessionBackend` (sim: `SimSessionBackend`) - transport-agnostic Session lifecycle (local native PTYs on `mbp`, `tmux -CC` over SSH on `mini`).
- `TicketSource` (sim: `SimTicketSource`) - pluggable async Ticket tracker port, Frontier/Active/Blocked grouping, `~/.config/code-buddy/config.toml` parser, and worktree Dispatch planner.
- `PowerAssertion` (sim: `SimPowerAssertion`) - unprivileged idle-sleep assertion lifecycle and local AC/battery + external display probing.
- `BuddyStateController` (`buddies`, value seam `now_ms: u64`) - deterministic `SessionStatus` -> `BuddyPose` animation state machine, compact Ticket/project pill labels, and validated `#18` species/note/custom-RGBA override seams.

## Protocol & Config

- `tmux_control` - pure-Rust streaming `tmux -C` / `-CC` wire-protocol parser, command encoders (`refresh-client -C`, `send-keys -H`, `capture-pane`, `pause-after`), and flow-control state machine.
- `host_config` - strict `~/.config/code-buddy/config.toml` parser and OpenSSH `ControlMaster`/`ControlPersist` argument builder.
