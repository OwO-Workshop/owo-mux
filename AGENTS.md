# Code Buddy — Agent Instructions

Code Buddy is a native macOS desktop application written in Rust (with optional assembly/Metal and Rust → WASM WebView panels) for managing parallel terminal-based AI coding agents across local (`mbp`) and remote (`ssh mini`) Hosts.

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`constdecimalserrno/code-buddy`) via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context repo (`GLOSSARY.md` and `docs/adr/` at the repo root, created lazily via `/domain-modeling`). See `docs/agents/domain.md`.

## Ticket runbook

- **Deploys:** no deploy (local macOS Rust desktop app)
- **Merge deploys:** no
- **Deploy window / freeze:** none
- **Shared code needing extra care:** `code-buddy-core` port traits (`TerminalBackend`, `SessionBackend`, `TicketSource`, `ControlServer`, `PowerAssertion`) and `CockpitController` state machine
- **Expected outages:** none
- **Documented checks:** `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
- **Merging to `main`:** Agents may merge into `main` without asking (and build/publish on `mini` via `./scripts/ship.sh`) once all reviews and documented checks pass.
- **Step 13 human review:** standard (as written in `/ticket-runbook`)
