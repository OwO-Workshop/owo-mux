# Code Buddy — Agent Instructions

Code Buddy is a native macOS desktop application written in Rust (with optional assembly where warranted) for managing parallel terminal-based AI coding agents across local and remote hosts.

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`constdecimalserrno/code-buddy`) via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context repo (`GLOSSARY.md` and `docs/adr/` at the repo root, created lazily via `/domain-modeling`). See `docs/agents/domain.md`.
