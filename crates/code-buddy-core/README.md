# `code-buddy-core`

Pure-Rust domain model, state machine (`CockpitController`), runtime coordinator (`CockpitRuntime`), VT input encoders, and port traits for Code Buddy.

## Seams

- `TerminalBackend` (sim: `SimTerminalBackend`) - headless VT parser, screen grid, resize reflow, viewport scroll, and event queue.
- `SessionBackend` (sim: `SimSessionBackend`) - transport-agnostic Session lifecycle (local native PTYs on `mbp`, `tmux -CC` over SSH on `mini`).
- `TicketSource` (sim: `SimTicketSource`) - pluggable async Ticket tracker port, Frontier/Active/Blocked grouping, `~/.config/code-buddy/config.toml` parser, and worktree Dispatch planner.
