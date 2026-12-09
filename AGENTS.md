# OwO Mux — Agent Instructions

OwO Mux is a native macOS desktop application written in Rust (with optional assembly/Metal and Rust → WASM WebView panels) for managing parallel terminal-based AI coding agents across local and remote SSH Hosts.

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`OwO-Workshop/owo-mux`) via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context repo (`GLOSSARY.md` and `docs/adr/` at the repo root, created lazily via `/domain-modeling`). See `docs/agents/domain.md`.

## Ticket runbook

- **Deploys:** no deploy (local macOS Rust desktop app)
- **Merge deploys:** no
- **Deploy window / freeze:** none
- **Shared code needing extra care:** `owo-mux-core` port traits (`TerminalBackend`, `SessionBackend`, `TicketSource`, `ControlServer`, `PowerAssertion`) and `CockpitController` state machine
- **Expected outages:** none
- **Documented checks:** `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `./scripts/test-headless-verify.sh` (plus `./scripts/test-ship-and-update.sh` when touching packaging/release scripts)
- **Headless visual & fuzzing gate (required before merge for UI/feature changes):** Run `./scripts/headless-verify.sh --out-dir <scratch-dir>` (or `--exec -- <scenario>`) against a temp build on `mini` or `mbp` so new features, bug fixes, and Tier 4 `/agent-fuzzing` probes are driven over an isolated `control.sock` (`--headless --allow-orchestrate`, `OWO_MUX_DISABLE_OWOD_CLIENT=1`) and visually verified via in-process Metal `capture_screenshot` PNGs without disturbing a live user instance. See `docs/headless-verification.md`.
- **Merging to `main`:** Agents may merge into `main` without asking (and build/publish locally via `./scripts/ship.sh`) once all reviews and documented checks pass.
- **Step 13 human review:** standard (as written in `/ticket-runbook`)
