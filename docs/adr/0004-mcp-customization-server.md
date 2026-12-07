---
status: accepted
---

# Opt-in stdio MCP server over 0o600 Unix socket with two-tier capability boundary

OwO Mux ships a built-in, strictly opt-in MCP server (`owo-mux mcp`) speaking MCP over stdio and proxying to the running GPUI app through a user-only `0o600` Unix domain socket (`~/Library/Application Support/owo/mux/control.sock`, with 1-release client fallback to `~/Library/Application Support/owo-mux/control.sock`). To enable Herdr-level live customization without inheriting Herdr's unconstrained "single trust zone" across panes, MCP `tools/call` tools are split into two capability tiers: a default **`customize` + `read`** tier (unified `get_state` inspection, managing Panels/layout, Keep Alive, `open_artifact`/`close_artifact`, Rust → WASM panel registration/hot-reload, themes, Buddy sprites/notes, and read-only Session/Ticket inspection, filter switching, and focus/cycling) and an explicitly opt-in **`orchestrate`** tier (off by default, enabled via `--allow-orchestrate` or `mux.toml`) guarding cross-session mutation, Ticket dispatch/launcher control, and screen reads (`create_session`, `close_session`, `dispatch_ticket`, `open_ticket_launcher`, `select_launcher_host`, `select_launcher_agent`, `confirm_ticket_launcher`, `cancel_ticket_launcher`, `send_keys`, `read_terminal`, `quit`). Separately, the native local CLI (`owo-mux ctl`) speaks a dedicated `ctl/call` method on the same user-only `0o600` socket restricted to the explicit CLI command allowlist so local user tooling (`3-key Claude`, Wooting macros, Tier 4 `/agent-fuzzing`, external terminal agents) works without extra flags while `owo-mux mcp` remains fail-closed.

## Considered Options

- **Unrestricted local control socket (Herdr model):** Any agent inside any pane can send keystrokes into sibling panes, allowing an untrusted repository to hijack unrelated sessions.
- **Auto-injecting the MCP server into `claude` / `agy` / `codex`:** Violates OwO Mux's zero-prompt-injection / iTerm2-identical fidelity guarantee.

## Consequences

- Agents only see OwO Mux MCP tools if the user explicitly adds `owo-mux mcp` to their MCP config.
- `open_artifact` gives agents a first-class way to push reviewable local HTML files/folders and WASM bundles straight into a docked `wry` Artifact Panel; http(s) URLs open in the default browser instead, so no remote page renders inside OwO's chrome or webview stores (`#388`).
