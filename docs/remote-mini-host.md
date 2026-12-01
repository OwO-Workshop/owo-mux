# Remote Mac Mini Host (`ssh mini` via `tmux -C` + OpenSSH `ControlPersist`)

Code Buddy connects to remote SSH Hosts (such as your Mac Mini `mini`) using `tmux` Control Mode over a persistent multiplexed OpenSSH `ControlMaster`/`ControlPersist` connection. Local (`mbp`) and remote (`mini`) Sessions live side-by-side in one Sidebar, pre-existing `tmux` sessions on `mini` are adopted automatically, and remote Sessions survive MacBook Pro lid-closes and Wi-Fi drops.

## 1. Configure `~/.config/code-buddy/config.toml`

Create `~/.config/code-buddy/config.toml` on your MacBook Pro:

```toml
[hosts.mini]
label = "Mac Mini"
ssh_alias = "mini"
# Attach to the default tmux server so existing tmux sessions are adopted automatically.
# Uncomment tmux_socket to isolate Code Buddy on its own tmux server (-L code-buddy).
# tmux_socket = "code-buddy"
tmux_session = "code-buddy"
adopt_existing_sessions = true
# Compression=no avoids zlib CPU latency on Gigabit LAN / Tailscale.
compression = false
control_persist_secs = 600
server_alive_interval_secs = 15
server_alive_count_max = 3
pause_after_secs = 5
# Optional loopback forwards (for example Codex CLI OAuth callback on port 1455):
local_forwards = ["1455:localhost:1455"]
default_working_directory = "/Volumes/Tabletop/Office"
```

If `~/.config/code-buddy/config.toml` is absent, Code Buddy starts with the local `mbp` Host only. If the file exists with invalid syntax or unknown keys, Code Buddy surfaces the config error immediately without opening SSH connections.

When running Code Buddy natively on `mini`, add a `[local]` table so `host_id = "mini"` targets the local PTY and `[hosts.mini]` is skipped without self-SSH:

```toml
[local]
id = "mini"
label = "Mac Mini"
```

## 2. Enable Remote Login Full Disk Access (TCC) on `mini`

On the Mac Mini, macOS attributes SSH commands to `/usr/libexec/sshd-keygen-wrapper`. Without Full Disk Access, commands under `~/Documents` or `/Volumes/Tabletop` fail with `EPERM`:

1. Open **System Settings -> General -> Sharing -> Remote Login** (click the info `(i)` button).
2. Enable **Allow full disk access for remote users**.

## 3. Bootstrap `tmux` inside `mini`'s `Aqua` GUI Session (CLI OAuth Keychain Compatibility)

On macOS, SSH login shells run in a `Background` Mach bootstrap session with no WindowServer access. If a `tmux` server is cold-started from SSH, every pane inherits that `Background` session and CLI OAuth tools (`claude`, `agy`, `codex`) fail with `errSecInteractionNotAllowed` (`OSStatus -25308`) when reading `login.keychain-db`.

Cold-starting `tmux` inside `mini`'s **`Aqua`** GUI session fixes this permanently - every pane attached over SSH inherits `Aqua` Keychain access, identical to sitting in front of `mini` in iTerm2.

Run the bundled bootstrap helper directly on `mini` (from a GUI terminal or once via SSH while logged into the GUI desktop):

```bash
./scripts/mini-aqua-tmux-bootstrap.sh install
```

This installs and loads `~/Library/LaunchAgents/dev.constdecimalserrno.code-buddy.tmux-aqua.plist` with `LimitLoadToSessionType = Aqua` and `AbandonProcessGroup = true`, starting `tmux new-session -d -A -s code-buddy` inside the GUI session on login (writing logs to `~/Library/Logs/`).

To verify `tmux >= 3.2`, TCC workspace access, and Keychain lock state from `mbp`:

```bash
./scripts/mini-aqua-tmux-bootstrap.sh doctor mini /Volumes/Tabletop/Office
```

## 4. Wire-Protocol Notes

- Code Buddy invokes `ssh -T` (non-PTY) with `exec tmux -C new-session -A -s <session>` because `tmux -CC` calls `tcgetattr(STDIN_FILENO)` and fails on non-PTY pipes; `ssh -T` disables remote TTY echo and MOTD banners cleanly.
- Input bytes are sent via binary-safe `send-keys -t %<pane> -H <hex...>` (chunked to 256 bytes per command).
- Backpressure uses `refresh-client -f pause-after=<secs>`; when `tmux` emits `%pause %<pane>`, Code Buddy snapshots state via `capture-pane -t %<pane> -p -e -J -S -` and resumes with `refresh-client -A '%<pane>:continue'`.
- Closing an adopted pre-existing remote pane detaches it from Code Buddy without killing the remote pane; closing a Code Buddy-spawned remote Session terminates its remote pane (`kill-pane`). Closing Code Buddy sends `detach-client` and drops only the local SSH client - remote `tmux` sessions keep running independently on `mini`.
