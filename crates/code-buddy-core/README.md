# `code-buddy-core`

Pure-Rust domain model, state machine (`CockpitController`), runtime coordinator (`CockpitRuntime`), Keep Alive coordinator (`KeepAliveController`), VT input encoders, and port traits for Code Buddy.

## Seams

- `TerminalBackend` (sim: `SimTerminalBackend`) - headless VT parser, screen grid, resize reflow, viewport scroll, and event queue.
- `SessionBackend` (sim: `SimSessionBackend`) - transport-agnostic Session lifecycle (local native PTYs on `mbp`, `tmux -CC` over SSH on `mini`).
- `PowerAssertion` (sim: `SimPowerAssertion`) - unprivileged idle-sleep assertion lifecycle and local AC/battery + external display probing.
