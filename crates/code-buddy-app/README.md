# `code-buddy-app`

Native macOS Apple Silicon GPUI 4-panel desktop shell and real OS/VT adapters for Code Buddy.

## Adapters

- `GhosttyTerminalBackend` - implements `TerminalBackend` over `libghostty-vt 1.0` (`ghostty-vt`).
- `LocalPtySessionBackend` - implements `SessionBackend` over `portable-pty` launching the user's real login shell with zero prompt injection.

## Running locally

```bash
cargo run -p code-buddy-app
```
