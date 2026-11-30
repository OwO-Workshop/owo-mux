---
status: accepted
---

# Native local PTYs, tmux -CC over SSH for Mac Mini, OSC 7501 state machine, and unprivileged v1 Keep Alive

Code Buddy exposes a transport-agnostic `SessionBackend` trait: local Sessions on the MacBook Pro run in direct native PTYs (`openpty`/`portable-pty`) with iTerm2-identical CLI OAuth and zero prompt injection, while remote Sessions on `ssh mini` run over **`tmux -CC` (Control Mode)** across OpenSSH `ControlMaster`/`ControlPersist` (bootstrapped inside the Mac Mini's `Aqua` GUI session so CLI OAuth Keychain access works and existing `tmux` sessions can be adopted without deploying a remote binary). Session status (`Running`, `NeedsAttention`, `Stopped`, `Error`) is detected without prompt injection via a 4-layer stack anchored by **OSC 7501** query-response (`ESC ] 7501 ; ? ST`), DECSET 1004 focus reporting, OSC 9/9;4/777/133 + BEL, and process/`tmux` liveness checks; v1 **Keep Alive** uses unprivileged `IOPMAssertionCreateWithDescription(PreventUserIdleSystemSleep)` with explicit lid-safe badges for `ssh mini` Sessions, deferring a privileged `SMAppService.daemon` headless-clamshell helper to v1.1.

## Considered Options

- **Custom Rust `portable-pty` daemon on `mini` (Herdr-style):** Requires maintaining and version-syncing a remote binary plus a server-side VT engine, and macOS SIP/`ptrace` prevents adopting pre-existing `tmux` sessions on `mini`.
- **Standard `tmux` CLI attach (non-`-CC`):** Causes nested keybind conflicts, degraded native scrollback, and clumsy resize behavior.
- **Privileged `disablesleep` root daemon in v1:** Adds notarized `SMAppService` helper complexity and thermal/battery risk before core cockpit ergonomics are proven.

## Consequences

- `SessionBackend` remains decoupled so a custom remote Rust daemon can be added in v2 if `tmux -CC` raw DCS/OSC 52 passthrough limits ever block a workflow.
- Code Buddy must answer `ESC ] 7501 ; ? ST` during terminal handshake so Claude Code enables OSC 7501 status emissions automatically.
- Local MacBook Pro Sessions still obey macOS hardware clamshell sleep on battery without an external display; UI must surface this honestly and encourage dispatching long-running work to `mini`.
