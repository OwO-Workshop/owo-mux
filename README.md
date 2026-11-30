# Code Buddy

Native macOS Rust desktop cockpit for organizing parallel AI coding agents (`agy`, `claude`, `codex`, etc.) across local and remote (`ssh mini`) Hosts — built as a zero-bloat, zero-prompt-injection, zero-telemetry alternative to Herdr.

## Workspace Layout

- `crates/code-buddy-core` — pure-Rust domain model (`GLOSSARY.md` types), `CockpitController`, `CockpitRuntime`, VT key/paste encoders, and port traits (`TerminalBackend`, `SessionBackend`) with compile-time gated sim adapters.
- `crates/code-buddy-app` — native macOS GPUI 4-panel desktop shell backed by `libghostty-vt 1.0` (`ghostty-vt`) and native local PTYs (`portable-pty`).

## Development

```bash
./scripts/ci.sh check
cargo run -p code-buddy-app
```

## Planning & Architecture

Architecture and product decisions are tracked as a **Wayfinder** map in [GitHub Issues](https://github.com/constdecimalserrno/code-buddy/issues) and documented in `GLOSSARY.md` and `docs/adr/`.
