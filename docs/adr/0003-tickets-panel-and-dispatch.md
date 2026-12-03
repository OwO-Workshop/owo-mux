---
status: accepted
---

# TicketSource trait backed by gh CLI and 1-click worktree dispatch

The right-hand **Tickets Panel** talks to a pluggable async Rust `TicketSource` trait (`list_open`, `get`, `claim`, `comment`) backed in v1 by the locally authenticated `gh` CLI (reusing existing GitHub keyring OAuth with zero extra tokens, and natively surfacing GitHub sub-issues and blocking dependencies into Frontier, Active, and Blocked sections). Watched repositories live in `~/.config/owo/mux.toml` (auto-seeded from open Sessions' git remotes plus pinned repos) with a Current-Repo vs. All-Repos filter; clicking a linked Ticket focuses its Session, while clicking **Dispatch** opens a pre-filled Enter-to-go launcher defaulting to Host `local` and Agent `agy`, creating a Git worktree at `../<repo>-wt/issue-<n>` on branch `owo/<n>-<slug>` (running `.owo-mux/setup.sh` if present) and starting an unmodified native CLI Session bound to that Ticket and Buddy.

## Considered Options

- **Direct GitHub REST/GraphQL client with personal access tokens:** Adds credential storage and OAuth setup overhead when `gh` is already authenticated on both hosts.
- **Local Markdown tickets first:** Misses native GitHub sub-issues and Wayfinder blocking graphs already used across repositories.

## Consequences

- `TicketSource` keeps Linear and local-Markdown adapters trivial to add post-v1 without touching panel UI code.
- Worktree bootstrapping remains project-owned via optional `.owo-mux/setup.sh` hooks rather than hardcoding language-specific dependency managers.
