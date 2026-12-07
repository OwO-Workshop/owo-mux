# OwO Mux CLI Control & Health Reference

OwO Mux exposes a native, machine-readable CLI (`owo-mux health` and `owo-mux ctl`) over its user-only `0o600` Unix domain socket (`~/Library/Application Support/owo/mux/control.sock`). Every subcommand writes a single compact JSON object to `stdout` and returns deterministic exit codes so `3-key Claude`, shell automation, and Tier 4 `/agent-fuzzing` agents can inspect and drive the entire cockpit without AppleScript or simulated clicks (`PROG-008`, `PROG-010`, `PROG-012`, `PROG-013`).

## Socket, Config & Security Policy

### Default Socket Resolution

Socket paths resolve in priority order:

1. Explicit CLI flag `--socket <path>` (accepted anywhere after `ctl`, `health`, or `mcp`).
2. `[mcp].socket_path` in `~/.config/owo/mux.toml` (`~/` expansion supported).
3. Default macOS path: `~/Library/Application Support/owo/mux/control.sock` (clients probe the canonical path first and fall back to legacy `~/Library/Application Support/owo-mux/control.sock` for 1 release).

All socket paths must fit macOS's 103-byte `sun_path` limit, must be direct non-symlink Unix domain sockets, and must carry user-only `0o600` permissions (refusing group/other-accessible sockets fail-closed).

### Config (`~/.config/owo/mux.toml`)

```toml
[local]
id = "local"        # Set a custom ID (e.g. "devbox") when sharing config across hosts
label = "Local"

[mcp]
# Cross-session MCP orchestrate tools stay disabled fail-closed by default.
allow_orchestrate = false
# Optional custom 0o600 control socket path (<= 103 bytes):
# socket_path = "~/Library/Application Support/owo/mux/control.sock"
```

### Channel & Capability Separation (`ADR-0004`)

OwO Mux separates local CLI automation from untrusted agent MCP sessions on the same `0o600` socket:

- **`owo-mux health`** sends JSON-RPC `"health"`, answered directly from a lock-free `UiHeartbeat` (plus a dedicated 4-slot overflow pool) without touching or blocking on the GPUI main thread (`PROG-013`).
- **`owo-mux ctl`** sends JSON-RPC `"ctl/call"`, restricted to an explicit 63-command CLI allowlist with full parameter validation before any mutation (`PROG-064`), including `owo-mux ctl screenshot` backed by in-process macOS Metal `CAMetalLayer` capture (with `OWO_MUX_SCREENCAPTURE_BIN` override / `/usr/sbin/screencapture` fallback). On macOS, `control.sock` verifies peer effective UID via `getpeereid()` and inspects connecting peer process ancestry (`LOCAL_PEERPID` + `PROC_PIDTBSDINFO`) against OwO Mux's own PTY / isolated local `tmux` PIDs: external human terminals and `OwO Macros.app` work out of the box without `--allow-orchestrate`, while `ctl/call` orchestrate-tier mutations (`send_keys`, `read_terminal`, `create_session`, `close_session`, `dispatch_ticket`, `add_remote_host`, `remove_remote_host`, `manage_addon`, `quit`, `update_settings.dangerously_skip_permissions`) originating from inside an active OwO Mux PTY are rejected fail-closed unless `allow_orchestrate = true`.
- **`owo-mux mcp`** sends JSON-RPC `"tools/call"`, strictly enforcing `McpPolicy` fail-closed:
  - **Default (`read` + `customize`, 41 tools):** `get_state`, `get_settings`, `update_settings`, `list_terminal_themes`, `import_ghostty_config`, `send_toast`, `dismiss_toasts`, `navigate_ui`, `list_panels`, `toggle_panel`, `reset_layout`, `open_artifact`, `close_artifact`, `register_wasm_panel`, `reload_panel`, `set_layout`, `set_theme`, `create_palette`, `list_palettes`, `delete_palette`, `create_ambient`, `list_ambients`, `delete_ambient`, `create_buddy_sprite`, `list_buddy_sprites`, `delete_buddy_sprite`, `get_keep_alive_status`, `toggle_keep_alive`, `set_keep_alive_popover`, `set_buddy_species`, `set_buddy_sprite`, `set_buddy_note`, `list_sessions`, `get_session_status`, `focus_session`, `cycle_session`, `focus_next_attention`, `activate`, `list_tickets`, `set_ticket_filter`, `focus_ticket`.
  - **Opt-in (`orchestrate`, 15 tools — disabled by default):** `create_session`, `close_session`, `dispatch_ticket`, `open_ticket_launcher`, `select_launcher_host`, `select_launcher_agent`, `confirm_ticket_launcher`, `cancel_ticket_launcher`, `send_keys`, `read_terminal`, `capture_screenshot`, `add_remote_host`, `remove_remote_host`, `manage_addon`, `quit`. Enabling requires `[mcp] allow_orchestrate = true` (or `--allow-orchestrate` on both `owo-mux` and `owo-mux mcp`).

## Exit Codes & Error Envelope

| Exit code | Meaning | `stdout` JSON |
|-----------|---------|---------------|
| `0` | Command succeeded (`health` returned `status: "ok"`) | Command result JSON object |
| `1` | Runtime/control failure or non-`ok` `health` status | `{"error":{"code":"<type>","message":"<detail>"}}` (or `HealthReport` for `health`) |
| `2` | Invalid CLI flags, missing arguments, or unknown subcommand (`owo-mux ctl`) | `{"error":{"code":"invalid_arguments","message":"<detail>"}}` |

Typed error `code` values emitted by `owo-mux ctl`:

- `invalid_arguments` — CLI flag or positional validation error (exit `2`).
- `invalid_params` — Server-side parameter schema validation error or disallowed tool (exit `1`).
- `capability_denied` — MCP `orchestrate` tool invoked without opt-in (exit `1`).
- `server_unavailable` — Control socket missing or desktop app not running (exit `1`).
- `unsafe_socket` — Symlink, non-socket, non-`0o600` permissions, or path > 103 bytes (exit `1`).
- `unsupported_method` — Listener does not support `ctl/call` (exit `1`).
- `parse_error` — Malformed JSON-RPC envelope or oversized message (> 1 MiB) (exit `1`).
- `io_error` — Socket read/write/timeout I/O error (exit `1`).
- `execution_failed` — Live cockpit execution error (unknown Session/Ticket/Host, Sidebar or Terminal cannot be hidden, etc.) (exit `1`).

---

## `owo-mux health`

```bash
owo-mux health [--socket <path>]
```

Returns a single read-only JSON snapshot with a closed `status` enum (`ok`, `ui_stalled`, `not_running`, `disabled`, `error`):

```json
{
  "allow_orchestrate": false,
  "heartbeat_age_ms": 12,
  "pid": 48210,
  "socket_path": "~/Library/Application Support/owo/mux/control.sock",
  "status": "ok",
  "ui_hang_count": 0,
  "version": "0.1.0"
}
```

`ui_hang_count` counts main-thread stretches over 50 ms since launch (each also logs one `owo-mux ui hang:` stderr line with wall, CPU and stack, and an `ui-hang` Points of Interest signpost); older listeners omit it.

On non-`ok` states, `detail` explains the failure (for example socket missing, timeout after 2 s, or `heartbeat_age_ms > 5000`) and the CLI exits with `1`.

---

## `owo-mux ctl` Commands

### 1. Unified Cockpit State Read

```bash
owo-mux ctl state [--socket <path>]
```

Maps to `get_state` (`CapabilityTier::Read`). Returns a complete snapshot of every cockpit subsystem:

```json
{
  "active_session_id": 1,
  "artifact": {
    "active_session_discovered_count": 1,
    "active_wasm_panel_id": null,
    "discovered": [],
    "entry_relative_path": null,
    "error": null,
    "kind": "live_url",
    "open": true,
    "panel_visible": true,
    "revision": null,
    "root_dir": null,
    "title": "Preview",
    "total_discovered_count": 1,
    "url": "https://example.com/preview"
  },
  "hosts": [
    {
      "connection_error": null,
      "connection_status": "local",
      "id": "local",
      "is_lid_safe": false,
      "kind": "local",
      "label": "Local",
      "reconnect_attempt": null,
      "ssh_alias": null
    },
    {
      "connection_error": null,
      "connection_status": "connected",
      "id": "devbox",
      "is_lid_safe": true,
      "kind": "remote_ssh",
      "label": "Dev Box",
      "reconnect_attempt": null,
      "ssh_alias": "devbox"
    }
  ],
  "keep_alive": {
    "button_label": "Keep Alive: On (AC)",
    "clamshell_behavior": "apple_clamshell_supported",
    "enabled": true,
    "error": null,
    "external_display_connected": true,
    "headline": "Active — Clamshell Mode supported (AC + external display)",
    "lid_warning": "...",
    "popover_open": false,
    "power_source": "ac",
    "power_source_label": "AC Power",
    "remote_lid_safe_hosts": ["devbox"],
    "remote_lid_safe_sessions": 1,
    "remote_persistence_note": "1 active remote Session on devbox stays alive even when the laptop lid closes."
  },
  "last_error": null,
  "layout": {
    "artifact": true,
    "buddies_sliver": true,
    "last_right_drawer_tab": "artifact",
    "preset": "review",
    "right_drawer_tab": "artifact",
    "sidebar": true,
    "terminal": true,
    "tickets": false
  },
  "panels": [
    {"id": "sidebar", "slot": "sidebar", "title": "Sessions", "visible": true},
    {"id": "buddies-sliver", "slot": "buddies_sliver", "title": "Buddies", "visible": true},
    {"id": "terminal", "slot": "terminal", "title": "Terminal", "visible": true},
    {"id": "tickets", "slot": "tickets", "title": "Tickets", "visible": false},
    {"id": "artifact", "slot": "artifact", "title": "Artifact", "visible": true}
  ],
  "sessions": [
    {
      "active": true,
      "buddy_icon": "owo_standard:pincer",
      "buddy_note": null,
      "buddy_species": "pincer",
      "detected_agent": "shell",
      "has_custom_sprite": false,
      "host_id": "local",
      "linked_ticket_id": null,
      "session_id": 1,
      "status": "running",
      "title": "zsh",
      "unread_attention": false,
      "working_directory": "/workspace/owo-mux"
    }
  ],
  "settings": {
    "ambient_preset": "aurora_drift",
    "ambient_visible": false,
    "attention_color": null,
    "confirm_close_session": true,
    "dangerously_skip_permissions": false,
    "default_sidebar_mode": "expanded",
    "effective_attention_color": "#FBBF24",
    "icon_pack": "owo_standard",
    "keep_alive_enabled": true,
    "notifications": {
      "auto_dismiss": true,
      "auto_dismiss_secs": 6,
      "bell_enabled": true,
      "effective_colors": {
        "attention": "#FBBF24",
        "error": "#F87171",
        "info": "#4C8DFF",
        "success": "#34D399"
      },
      "notify_on_attention": true,
      "notify_on_error": true,
      "notify_on_info": true,
      "toast_attention_color": null,
      "toast_enabled": true,
      "toast_error_color": null,
      "toast_info_color": null,
      "toast_success_color": null
    },
    "session_override_count": 0,
    "show_inline_buddies": true,
    "status_bar": {
      "show_5h_quota": true,
      "show_7d_quota": true,
      "show_audit_button": true,
      "show_context_window": true,
      "show_folder": true,
      "show_pace": true,
      "show_subagents": true,
      "show_system_summary": true,
      "visible": true
    },
    "terminal_font_size_px": 13,
    "theme_preset": "owo-brass"
  },
  "theme": {
    "colors": { "bg_window": "#101113", "...": "..." },
    "preset": "owo-brass"
  },
  "tickets": {
    "config_error": null,
    "counts": {"active": 0, "blocked": 0, "frontier": 1, "total": 1},
    "current_repo": "OwO-Workshop/owo-mux",
    "dispatch_launcher": {
      "agent": null,
      "branch": null,
      "error": null,
      "host_id": null,
      "launching": false,
      "open": false,
      "preview_error": null,
      "repo_root": null,
      "ticket_id": null,
      "ticket_title": null,
      "worktree_path": null
    },
    "filter": "all",
    "items": [
      {
        "id": "OwO-Workshop/owo-mux#37",
        "linked_session_id": null,
        "number": 37,
        "repository": "OwO-Workshop/owo-mux",
        "state": "frontier",
        "title": "Build: Full cockpit state inspection & CLI parity"
      }
    ],
    "last_synced_at_ms": 14250,
    "loading": false,
    "refresh_in_flight": false,
    "status_error": null,
    "sync_completed": 0,
    "sync_phase": "idle",
    "sync_total": 0,
    "syncing_repo": null,
    "watched_repos": ["OwO-Workshop/owo-mux"]
  },
  "tmux_hosts_synced": true,
  "ui": {
    "ambient_picker_open": false,
    "command_palette_open": false,
    "icon_picker_open": false,
    "kanban_open": false,
    "right_tab": "artifacts",
    "settings_open": false,
    "sidebar_mode": "expanded",
    "system_monitor_open": false,
    "ticket_detail_id": null
  },
  "wasm_panels": [],
  "windows": {
    "main_window_id": 4242,
    "settings_window_id": null
  }
}
```

### 2. Window & App Lifecycle

```bash
owo-mux ctl activate
owo-mux ctl quit
```

- `activate` -> `{"activated": true, "active_session_id": 1 | null}`
- `quit` -> `{"quitting": true}` (persists open sessions, unlinks `control.sock`, and terminates the app cleanly).

### 3. Sessions & Terminal I/O

```bash
owo-mux ctl sessions list [--host <id>] [--status <running|needs_attention|stopped|error>]
owo-mux ctl sessions focus (<id> | --index <1..N>) [--no-activate]
owo-mux ctl sessions cycle (next | prev) [--no-activate]
owo-mux ctl sessions next-attention [--no-activate]
owo-mux ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]
owo-mux ctl sessions close [<id>]
owo-mux ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...
owo-mux ctl read [--session <id>]
```

- `sessions list` -> `{"active_session_id": 1 | null, "sessions": [...]}`
- `sessions focus` -> `{"activated": true, "active_session_id": 2, "focused": true}` (`<id>` accepts `2` or `session-2`; `--index` is 1-based Sidebar position).
- `sessions cycle (next|prev)` -> `{"activated": true, "active_session_id": 2, "direction": "next", "focused": true, "session": {...}}` (wraps deterministically in Sidebar order, never MRU).
- `sessions next-attention` -> `{"activated": true, "active_session_id": 3, "focused": true, "session": {...}}` (`focused: false` when no Session is in `needs_attention`).
- `sessions create` -> `{"activated": true, "host_id": "devbox", "session_id": 2, "title": "devbox #2", "working_directory": "..."}`
- `sessions close [<id>]` -> `{"active_session_id": 1 | null, "closed": true, "remaining_sessions": 1, "session_id": 2}` (defaults to active Session when `<id>` is omitted).
- `send` -> `{"sent_bytes": 12, "session_id": 1}` (payload order: `--text`, then each `--key` in order, then `--enter`; max 64 KiB text, max 256 `--key` events; supported keys: `ctrl-<key>`, `alt-<key>`, `escape`/`esc`, `tab`, `shift-tab`/`backtab`, `enter`/`return`, `backspace`/`bs`, `space`, `up`, `down`, `left`, `right`, `home`, `end`, `page-up`, `page-down`, `insert`, `delete`, `f1`..`f12`).
- `read` -> `{"cols": 100, "host_id": "local", "rows": 32, "session_id": 1, "status": "running", "text": "...", "title": "zsh", "working_directory": "..."}`

### 4. Panels, Layout & Theme

```bash
owo-mux ctl panels list
owo-mux ctl panels toggle <sidebar|buddies|terminal|tickets|artifact>
owo-mux ctl panels set-layout [--preset <default|focus|review>] [--sidebar <bool>] [--buddies <bool>] [--tickets <bool>] [--artifact <bool>]
owo-mux ctl panels reset-layout
owo-mux ctl theme set <owo-brass|midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light|custom_id>
```

- `panels list` -> `{"panels": [...], "wasm_panels": [...]}`
- `panels toggle <slot>` -> `{"layout": {...}, "slot": "tickets", "visible": false}` (`sidebar` and `terminal` return `execution_failed` because neither the Left Sessions Sidebar nor the center Terminal can be hidden).
- `panels set-layout ...` -> `{"artifact": true, "buddies_sliver": true, "last_right_drawer_tab": "artifact", "preset": "review", "right_drawer_tab": "artifact", "sidebar": true, "terminal": true, "tickets": false}` (at least one flag required; `tickets` and `artifact` are mutually exclusive right-drawer tabs; `--sidebar false` returns `execution_failed`, and `--preset focus` condenses the Left Sessions Sidebar to `60 px` while hiding the Right Drawer).
- `panels reset-layout` -> restores `default` preset (`Cmd+Shift+0`), expands the Left Sessions Sidebar to `264 px`, clears `last_error`, and returns the layout object.
- `theme set <name>` -> `{"colors": {...}, "preset": "nord"}` (accepts any built-in preset or saved custom palette ID; when a custom palette is active, also includes `"custom_palette": "<id>"`).

### 4b. Modular Local Custom Assets (`customize` tier)

Custom palettes, declarative procedural ambients, and multi-state Buddy sprites are persisted atomically under `~/Library/Application Support/owo/mux/assets/`. Palette, ambient and Buddy sprite create/delete reply as soon as the live registry changes; a background writer then does the disk write, so a disk failure is logged rather than returned:

- `assets/palettes/<id>.json` — Saved 20-token custom color palettes
- `assets/ambients/<id>.json` — Declarative procedural ambient specs (gradient stops, `wave`/`nebula`/`caustic` layers, `drift`/`swim`/`float` particle groups, periodic `streak`/`burst` events)
- `assets/buddies/<id>/manifest.json` + frame files — Multi-state (`idle`, `working`, `attention`, `error`) Buddy sprites (`pixel_grid`, `rgba`, or `png`)
- `assets/selections.json` — Persisted active custom palette and workspace-wide custom Buddy selection

All custom IDs must match `^[a-z0-9][a-z0-9_-]{0,47}$` and cannot collide with built-in preset names. All 9 MCP tools (`create_palette`, `list_palettes`, `delete_palette`, `create_ambient`, `list_ambients`, `delete_ambient`, `create_buddy_sprite`, `list_buddy_sprites`, `delete_buddy_sprite`) belong to `CapabilityTier::Customize` (enabled by default).

```bash
owo-mux ctl palettes list
owo-mux ctl palettes create (--file <json_path> | --json <json> | --id <id> [--label <l>] [--base <preset>] [--color <token=#RRGGBB>]...) [--activate]
owo-mux ctl palettes delete <id>

owo-mux ctl ambients list
owo-mux ctl ambients create (--file <json_path> | --json <json>) [--activate]
owo-mux ctl ambients delete <id>

owo-mux ctl buddies list
owo-mux ctl buddies create (--file <json_path> | --json <json>) [--session <id> | --apply-to-all]
owo-mux ctl buddies delete <id>
owo-mux ctl buddies use <id> (--session <id> | --all)
```

- `palettes list` -> `{"active_is_custom": false, "active_palette": "owo-brass", "built_in": [...], "custom": [...]}`
- `palettes create` -> `{"activated": true, "palette": {"colors": {...}, "id": "<id>", "label": "...", "version": 1}}` (appears immediately in Settings and selectable via `theme set <id>` or `settings set --theme <id>`)
- `palettes delete <id>` -> `{"deleted": "<id>", "reset_to_builtin": false}` (falls back cleanly to the built-in theme preset if active)
- `ambients list` -> `{"active_ambient": "aurora_drift", "active_is_custom": false, "built_in": [...], "custom": [...]}`
- `ambients create` -> `{"activated": true, "ambient": {"gradient": [...], "id": "<id>", "label": "...", "version": 1, ...}}` (renders natively via the ambient engine including NV12 `CVPixelBuffer` & BGRA8, and appears immediately in the ambient picker popover and Settings)
- `ambients delete <id>` -> `{"deleted": "<id>", "reset_to_builtin": false}`
- `buddies list` -> `{"active_workspace_buddy_id": "<id>" | null, "buddies": [...]}`
- `buddies create` -> `{"applied_to_all": false, "buddy": {"id": "<id>", "label": "...", "states": {...}, "version": 1}}` (appears immediately under the `Custom` tab in the Choose Character picker)
- `buddies use <id> (--session <id> | --all)` -> assigns a saved custom Buddy to one Session (via `set_buddy_sprite`) or workspace-wide to all Sessions (via `update_settings`)
- `buddies delete <id>` -> `{"cleared_active": false, "deleted": "<id>"}`

### 5. Keep Alive

```bash
owo-mux ctl keep-alive status
owo-mux ctl keep-alive toggle
owo-mux ctl keep-alive popover (open | close | toggle)
```

All three return the Keep Alive status object (`enabled`, `popover_open`, `power_source`, `power_source_label`, `external_display_connected`, `clamshell_behavior`, `button_label`, `headline`, `lid_warning`, `remote_lid_safe_sessions`, `remote_lid_safe_hosts`, `remote_persistence_note`, `error`). Lid-safe Keep Alive is enabled by default on startup; the Keep Alive popover UI has been removed, so `popover close` is an idempotent no-op (`popover_open: false`) while `popover open` and `popover toggle` return `execution_failed`.

### 6. Artifacts & Rust -> WASM Panels

```bash
owo-mux ctl artifact open (--url <url> | --path <path>) [--title <t>]
owo-mux ctl artifact reload [--panel <id>]
owo-mux ctl artifact close
owo-mux ctl wasm register --id <id> [--title <t>] --path <wasm_dir> [--no-open]
```

- `artifact open` -> `{"kind": "live_url|local_html_file|local_html_directory|wasm_module_directory", "opened": true, "revision": 1 | null, "target": "...", "title": "...", "url": "..."}` (`--url` requires `http://` or `https://` and opens the page in the default browser, never in the app, returning `{"opened": true, "opened_in": "default_browser", "kind": "live_url", "target": "...", "title": "...", "url": "..."}` with the Artifact Panel untouched (`#388`); `--path` expands leading `~/` and requires a local `.html`/`.htm`/`.svg`/`.png`/`.jpg`/`.jpeg`/`.webp`/`.gif`/`.pdf` file, HTML directory with `index.html`, or WASM directory).
- `artifact reload [--panel <id>]` -> `{"panel_id": "artifact", "reloaded": true, "revision": 2 | null}` (omit `--panel` to reload the active Artifact; pass `--panel <wasm_id>` to reload a registered WASM Panel).
- `artifact close` -> `{"closed": true, "had_active_artifact": true}` (tears down the mounted `WKWebView` and loopback server).
- `wasm register` -> `{"id": "viz1", "kind": "wasm_module_directory", "opened": true, "path": "...", "title": "..."}` (validates a local directory containing `index.html` and a `.wasm` binary; `--title` defaults to `--id` when omitted; `--id` must be 1..=64 ASCII `[A-Za-z0-9_-]` and cannot shadow built-in Panel IDs).

### 7. Tickets & Dispatch Launcher

```bash
owo-mux ctl tickets list [--state <frontier|active|blocked|closed>] [--repo <owner/repo>]
owo-mux ctl tickets filter (all | current-repo | frontier | active | blocked)
owo-mux ctl tickets refresh
owo-mux ctl tickets focus <ticket_id> [--no-activate]
owo-mux ctl tickets dispatch <ticket_id> [--host <id>] [--agent <profile|cmd>]
owo-mux ctl tickets launcher open <ticket_id>
owo-mux ctl tickets launcher select-host <id>
owo-mux ctl tickets launcher select-agent <profile|cmd>
owo-mux ctl tickets launcher confirm
owo-mux ctl tickets launcher cancel
```

- `tickets list` -> `{"tickets": [...]}`
- `tickets filter <mode>` -> full `tickets` state object with updated `filter`, `counts`, and filtered `items`.
- `tickets refresh` -> `{"panel_id": "tickets", "reloaded": true}` (triggers async `gh` ticket sync).
- `tickets focus <ticket_id>` -> `{"activated": true, "active_session_id": 2, "focused": true, "ticket_id": "owner/repo#37"}` (fails with `execution_failed` if the Ticket is not linked to an active Session).
- `tickets dispatch <ticket_id>` -> `{"branch": "owo/37-...", "host_id": "devbox", "session_id": 2, "ticket_id": "owner/repo#37", "worktree_path": "..."}` (prepares git worktree, spawns & links agent Session, and claims the issue).
- `tickets launcher open|select-host|select-agent` -> returns the `dispatch_launcher` state object (`open`, `ticket_id`, `ticket_title`, `host_id`, `agent`, `repo_root`, `branch`, `worktree_path`, `preview_error`, `launching`, `error`).
- `tickets launcher confirm` -> same response schema as `tickets dispatch`.
- `tickets launcher cancel` -> `{"open": false, "was_open": true}`.

### 8. Settings (`AppSettings` & Ambient Bar)

```bash
owo-mux ctl settings get
owo-mux ctl settings set \
  [--theme <owo-brass|midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light|custom_id>] \
  [--attention-color <#RRGGBB|amber|cyan|violet|emerald|coral|crisp-white|crisp-ink|default>] \
  [--icon-pack <owo_standard|agent>] [--custom-buddy <id|none>] [--apply-to-all] \
  [--show-inline-buddies <true|false>] \
  [--default-sidebar-mode <expanded|condensed>] \
  [--terminal-font-size <9..=28>] \
  [--terminal-font-family <name>] \
  [--terminal-line-height <100..=200>] \
  [--terminal-ligatures <true|false>] \
  [--terminal-cursor-style <block|bar|underline|block_hollow>] \
  [--terminal-cursor-blink <true|false|default>] \
  [--terminal-cursor-opacity <10..=100>] \
  [--terminal-cursor-color <#RRGGBB|default>] \
  [--terminal-cursor-text-color <#RRGGBB|default>] \
  [--terminal-palette <theme_default|ghostty_default|catppuccin_mocha|tokyo_night|gruvbox_dark|nord|dracula|one_dark|rose_pine|solarized_dark|solarized_light>] \
  [--terminal-bg <#RRGGBB|default>] \
  [--terminal-fg <#RRGGBB|default>] \
  [--terminal-selection-bg <#RRGGBB|default>] \
  [--terminal-selection-fg <#RRGGBB|default>] \
  [--terminal-bold-is-bright <true|false>] \
  [--terminal-min-contrast <1.0..=21.0>] \
  [--terminal-padding-x <0..=48>] \
  [--terminal-padding-y <0..=48>] \
  [--terminal-scrollback-bytes <0..=104857600>] \
  [--terminal-scroll-multiplier <1..=10>] \
  [--terminal-copy-on-select <true|false>] \
  [--terminal-option-as-alt <true|false>] \
  [--terminal-mouse-hide-while-typing <true|false>] \
  [--terminal-predictive-echo <true|false>] \
  [--terminal-clipboard-write <allow|deny>] \
  [--terminal-json <json>] \
  [--reset-terminal] \
  [--ambient-visible <true|false>] \
  [--ambient-preset <aurora_drift|liquid_plasma|breathing_moire|lava_flow|aquarium|space|assembly_line|corridor_crawl|torchlit_dungeon|custom_id>] \
  [--dangerously-skip-permissions <true|false>] \
  [--confirm-close-session <true|false>] \
  [--keep-alive <true|false>] \
  [--toast-enabled <true|false>] \
  [--bell-enabled <true|false>] \
  [--auto-dismiss <true|false>] \
  [--auto-dismiss-secs <2..=60>] \
  [--notify-on-attention <true|false>] \
  [--notify-on-error <true|false>] \
  [--notify-on-info <true|false>] \
  [--toast-info-color <#RRGGBB|swatch|default>] \
  [--toast-attention-color <#RRGGBB|swatch|default>] \
  [--toast-error-color <#RRGGBB|swatch|default>] \
  [--toast-success-color <#RRGGBB|swatch|default>] \
  [--status-bar-visible <true|false>] \
  [--status-bar-show-context-window <true|false>] \
  [--status-bar-show-5h-quota <true|false>] \
  [--status-bar-show-7d-quota <true|false>] \
  [--status-bar-show-pace <true|false>] \
  [--status-bar-show-subagents <true|false>] \
  [--status-bar-show-folder <true|false>] \
  [--status-bar-show-audit-button <true|false>] \
  [--status-bar-show-system-summary <true|false>]
owo-mux ctl settings import-ghostty [--path <file>] [--dry-run]
owo-mux ctl settings terminal-themes
```

- `settings get` (`get_settings`, `CapabilityTier::Read`) and `settings set` (`update_settings`, `CapabilityTier::Customize`) return the full persisted preferences object:

```json
{
  "ambient_preset": "lava_flow",
  "ambient_visible": true,
  "attention_color": "#22D3EE",
  "confirm_close_session": true,
  "dangerously_skip_permissions": false,
  "default_sidebar_mode": "condensed",
  "effective_attention_color": "#22D3EE",
  "icon_pack": "owo_standard",
  "keep_alive_enabled": true,
  "notifications": {
    "auto_dismiss": true,
    "auto_dismiss_secs": 6,
    "bell_enabled": true,
    "effective_colors": {
      "attention": "#22D3EE",
      "error": "#EF4444",
      "info": "#E5E5E5",
      "success": "#D4D4D4"
    },
    "notify_on_attention": true,
    "notify_on_error": true,
    "notify_on_info": true,
    "toast_attention_color": null,
    "toast_enabled": true,
    "toast_error_color": null,
    "toast_info_color": null,
    "toast_success_color": null
  },
  "session_override_count": 0,
  "show_inline_buddies": true,
  "speak_tab_mode": "auto",
  "status_bar": {
    "show_5h_quota": true,
    "show_7d_quota": true,
    "show_audit_button": true,
    "show_context_window": true,
    "show_folder": true,
    "show_pace": true,
    "show_subagents": true,
    "show_system_summary": true,
    "visible": true
  },
  "terminal": {
    "ansi_palette_overrides": {},
    "ansi_palette_preset": "theme_default",
    "background_color": null,
    "bold_is_bright": false,
    "clipboard_paste_protection": true,
    "clipboard_write_policy": "allow",
    "copy_on_select": false,
    "cursor_blink": null,
    "cursor_color": null,
    "cursor_opacity_percent": 65,
    "cursor_style": "block",
    "cursor_text_color": null,
    "font_family": "Menlo",
    "font_features": [],
    "font_ligatures": false,
    "font_size_px": 16,
    "foreground_color": null,
    "line_height_percent": 146,
    "macos_option_as_alt": true,
    "minimum_contrast_tenths": 10,
    "mouse_hide_while_typing": false,
    "mouse_scroll_multiplier": 3,
    "padding_x_px": 10,
    "padding_y_px": 10,
    "predictive_echo": false,
    "scrollback_limit_bytes": 10485760,
    "selection_background": null,
    "selection_foreground": null
  },
  "terminal_font_size_px": 16,
  "theme_preset": "monochrome_dark",
  "control_tile_hidden": false,
  "active_local_pack_id": null,
  "installed_addons": ["speak"]
}
```

- Every mutation updates live UI state across the main cockpit and the `mux` Settings Session, clears terminal `shaped_row_cache` where needed, and persists atomically to `settings.json` / `ambient.json`.
- `--apply-to-all` clears all per-Session Buddy sprite overrides immediately so every open Session uses the active Icon Pack (preserving custom Buddy notes).
- Pass `--attention-color default` (or JSON `"default"` / `null` in MCP) to clear the custom Needs-Attention override back to the active theme preset's default. The same `#RRGGBB`, named swatch, or `"default"` / `null` syntax works for `--toast-info-color`, `--toast-attention-color`, `--toast-error-color`, and `--toast-success-color`.
- MCP `update_settings` (`customize` tier) accepts both flat `status_bar_*` booleans (`status_bar_visible`, `status_bar_show_context_window`, `status_bar_show_5h_quota`, `status_bar_show_7d_quota`, `status_bar_show_pace`, `status_bar_show_subagents`, `status_bar_show_folder`, `status_bar_show_audit_button`, `status_bar_show_system_summary`) and an optional nested `status_bar` object with the corresponding unprefixed keys (`visible`, `show_context_window`, etc.).
- MCP `update_settings` also accepts a nested `terminal` object covering all 27 Ghostty-compatible terminal preferences plus optional `reset_terminal_defaults: true` (resets terminal preferences to defaults before applying sibling `terminal` / `terminal_font_size_px` fields). Specifying both top-level `terminal_font_size_px` and `terminal.font_size_px` in the same call is rejected fail-closed, as are unknown keys and out-of-range numeric values.
- `--speak-tab-mode <auto|always|hidden>` (`speak_tab_mode`) sets the OwO Speak Dictation Context Tile (`hidden` disables it, `auto` re-enables it); `--control-tile-hidden <bool>` (`control_tile_hidden`) hides or shows the OwO Control tile; `--local-buddy-pack <pack_id>` (`local_buddy_pack`) applies an unlocked local Buddy pack workspace-wide, resolved by id among discovered packs (never a path) and rejected together with `custom_buddy_id`.
- `ctl hosts add <id> --ssh <alias|user@host> [--label <l>] [--tmux-session <name>] [--cwd <dir>]` (`add_remote_host`) persists a remote Host to `mux.toml` and connects it live; `ssh_alias` and `tmux_session` accept only plain tokens (no whitespace, shell metacharacters or leading `-`) and `--cwd` must be absolute or `~/`. `ctl hosts remove <id> --yes` (`remove_remote_host`, wire `confirm: true` required) removes it and detaches its Sessions without killing remote panes. Hosts are listed in `ctl state` under `hosts`.
- `ctl addons (install | uninstall) <speak|control|hardware|harness>` (`manage_addon`) runs the add-on install/uninstall in the background via explicit `owo`/`brew` argv; uninstall needs `--yes` (wire `confirm: true`). Watch `installed_addons` in `ctl settings get` for the result. All three are `orchestrate` tier for MCP.
- `settings terminal-themes` (`list_terminal_themes`, `CapabilityTier::Read`) returns `{"active_preset": "<slug>", "presets": [{"id", "label", "is_light", "background", "foreground", "cursor", "selection_background", "selection_foreground", "palette_16": ["#RRGGBB"; 16]}]}` for all 11 built-in 16-color terminal schemes.
- `settings import-ghostty [--path <file>] [--dry-run]` (`import_ghostty_config`, `CapabilityTier::Customize`; MCP also supports inline `content` mutually exclusive with `path`) probes `~/.config/ghostty/config` then `~/Library/Application Support/com.mitchellh.ghostty/config` when omitted, rejects symlinks / non-regular files / files > 256 KiB fail-closed, and returns `{"applied": true|false, "source": "...", "applied_keys": [...], "ignored_keys": [...], "warnings": [...], "settings": {...}}`.
- Updating `dangerously_skip_permissions` via MCP `update_settings` requires the opt-in `orchestrate` tier (`--allow-orchestrate` or `[mcp] allow_orchestrate = true`), while local `owo-mux ctl settings set --dangerously-skip-permissions <true|false>` is always permitted.

### 8b. Toast Notifications & Bell (`customize` tier)

```bash
owo-mux ctl toast send \
  [--kind <info|attention|error|success>] \
  --title <text> \
  [--body <text>] \
  [--session <id>] \
  [--action <open_settings|configure>] \
  [--action-label <text>]
owo-mux ctl toast dismiss [<toast_id>]
```

Maps to MCP `send_toast` and `dismiss_toasts` (`CapabilityTier::Customize`, enabled by default):

- `toast send` -> `{"active_count": 1, "bell_played": false, "shown": true, "suppressed": false, "toast": {"action": {"label": "Configure", "type": "open_settings"}, "body": "SSH connection refused", "created_at_ms": 1200, "expires_at_ms": 7200, "id": 1, "kind": "error", "session_id": null, "title": "Host devbox unreachable"}}`
- `toast dismiss [<toast_id>]` -> `{"dismissed": 1, "remaining": 0}` (omit `<toast_id>` to dismiss all active toasts).
- Both `toast send` and automatic runtime alerts honor persisted `notifications` settings (`toast_enabled`, `bell_enabled`, `auto_dismiss`, `auto_dismiss_secs`, and category toggles). When `auto_dismiss` is `false` or no toasts are active, the cockpit stays at 0 Hz idle without polling.

### 9. UI Navigation

```bash
owo-mux ctl ui settings (open [--tab <appearance|terminal|workspace|alerts|hosts>] | close)
owo-mux ctl ui kanban (open | close)
owo-mux ctl ui system-monitor (open | close)
owo-mux ctl ui session-tracker (open | close)
owo-mux ctl ui ticket-detail (open --ticket <ticket_id> | close)
owo-mux ctl ui runbook-popover (open --ticket <ticket_id> | close)
owo-mux ctl ui command-palette (open [--query <text>] | close)
owo-mux ctl ui icon-picker (open [--session <id>] | close)
owo-mux ctl ui ambient-picker (open | close)
owo-mux ctl ui sidebar-mode (expanded | condensed)
owo-mux ctl ui right-tab (tickets | artifacts)
```

Maps to MCP `navigate_ui` (`CapabilityTier::Customize`). Every command returns the target/action echo plus live `ui` overlay state and macOS `windows` (`CGWindowID`) metadata:

```json
{
  "action": "open",
  "target": "settings",
  "ui": {
    "ambient_picker_open": false,
    "command_palette_open": false,
    "icon_picker_open": false,
    "kanban_open": false,
    "right_tab": "tickets",
    "runbook_popover_ticket_id": null,
    "session_tracker_open": false,
    "settings_open": true,
    "settings_tab": "terminal",
    "sidebar_mode": "expanded",
    "system_monitor_open": false,
    "ticket_detail_id": null
  },
  "windows": {
    "main_window_id": 4242,
    "settings_window_id": 4242
  }
}
```

- `ui settings open [--tab <tab>]` focuses the `mux` webview Session (`owo ui mux`) in Center Stage, creating it when none is open. A tab opens route `#/<tab>` (for example `#/terminal`) and closes any `mux` Session on another route; no tab refocuses the open `mux` Session. `ui settings close` closes every `mux` Session. There is no separate Settings window.
- `ui.settings_open` is `true` while the active Session is a `mux` webview Session; `ui.settings_tab` is its route tab (`appearance` when it has none). `windows.settings_window_id` repeats `main_window_id` while Settings is open, else `null`.

### 10. macOS Window Screenshots

```bash
owo-mux ctl screenshot [--window main|settings] [--open] [--output <path>]
```

Also available via MCP `capture_screenshot` (`CapabilityTier::Orchestrate`, requiring `--allow-orchestrate`).

- By default (when `OWO_MUX_SCREENCAPTURE_BIN` is unset), renders and captures the target GPUI window in-process via macOS Metal `CAMetalLayer` readback (`backend: "metal"`) — requiring zero macOS Screen Recording TCC permissions, zero window popup/focus steal, and working even when the window is occluded or headless — and writes the RGBA PNG atomically with `0o600` permissions.
- `--window settings` captures the main window showing the `mux` Settings Session. If Settings is closed, it fails cleanly with `execution_failed` unless `--open` is passed, in which case Settings is opened first before capturing. The Metal readback captures GPUI only, so the Settings webview content itself is not in the image; use `/usr/sbin/screencapture -l <window_id>` to see it.
- When `OWO_MUX_SCREENCAPTURE_BIN` is set (for deterministic offline tests) or in-process Metal capture is unavailable, falls back to client-side `/usr/sbin/screencapture -l <window_id> -x -o <path>`.
- Defaults `--output` to `~/Library/Caches/owo-mux/screenshots/owo-mux-<window>-<epoch_ms>.png` (`0o700` directory).
- Returns verified PNG metadata (plus `width`, `height`, and `backend: "metal"` for in-process Metal captures):

```json
{
  "backend": "metal",
  "bytes": 184320,
  "height": 1800,
  "path": "~/Library/Caches/owo-mux/screenshots/owo-mux-main-1764734000000.png",
  "width": 2880,
  "window": "main",
  "window_id": 4242
}
```

---

## `3-key Claude` (Wooting UwU) Integration Snippets

`3-key Claude` executes scripts under `launchd`'s minimal `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`), so always reference the installed binary path in `~/.config/uwu/actions.json` or helper scripts:

- Local build (published by `./scripts/ship.sh`): `~/.cargo/bin/owo-mux` (or `<repo>/play-kit/owo-mux`).
- Remote pull install (pulled by `./scripts/update-from-remote.sh`): `$HOME/.local/bin/owo-mux` (symlink to `$HOME/.local/share/owo-mux/owo-mux`).

### Hop Key (F13): Attention-First Hop with Deterministic Cycle Fallback

Save as `~/.config/uwu/owo-mux-hop.sh` (`chmod +x`):

```bash
#!/bin/sh
set -eu
if [ -n "${OWO_MUX_BIN:-}" ]; then
    CB="$OWO_MUX_BIN"
elif [ -x "$HOME/.local/bin/owo-mux" ]; then
    CB="$HOME/.local/bin/owo-mux"
elif [ -x "$HOME/.cargo/bin/owo-mux" ]; then
    CB="$HOME/.cargo/bin/owo-mux"
else
    CB="/Applications/OwO Mux.app/Contents/MacOS/owo-mux"
fi

# Prefer any Session waiting for attention; otherwise step cleanly to the next Sidebar Session.
attn="$("$CB" ctl sessions next-attention 2>/dev/null || true)"
case "$attn" in
    *'"focused":true'*) exit 0 ;;
esac
"$CB" ctl sessions cycle next >/dev/null
```

### Laptop (`local`) + Remote Host (`devbox`) — `~/.config/uwu/actions.json`

Controls both local and remote `devbox` Sessions side-by-side (Macro 1 = new Claude session on `devbox` for lid-safe work, Macro 2 = approve/Enter on active session, Macro 3 = interrupt with `Ctrl-C`):

```json
[
  {
    "run": "\"$HOME/.local/bin/owo-mux\" ctl sessions create --host devbox --cwd ~/projects --program /bin/zsh --arg -lic --arg 'claude; exec zsh -l'"
  },
  {
    "run": "\"$HOME/.local/bin/owo-mux\" ctl send --text yes --enter"
  },
  {
    "run": "\"$HOME/.local/bin/owo-mux\" ctl send --key ctrl-c"
  }
]
```

### Workstation (`devbox`) — `~/.config/uwu/actions.json`

When running OwO Mux natively on `devbox` with `[local] id = "devbox"` in `~/.config/owo/mux.toml` (Macro 1 = new local `devbox` agent session, Macro 2 = jump to next attention or cycle, Macro 3 = send `Escape` / interrupt):

```json
[
  {
    "run": "\"$HOME/.cargo/bin/owo-mux\" ctl sessions create --host devbox --cwd ~/projects --program /bin/zsh --arg -lic --arg 'claude; exec zsh -l'"
  },
  {
    "script": "owo-mux-hop.sh"
  },
  {
    "run": "\"$HOME/.cargo/bin/owo-mux\" ctl send --key escape"
  }
]
```

### Quick Health & Fuzzing Sanity Check

```bash
owo-mux health && owo-mux ctl state
```
