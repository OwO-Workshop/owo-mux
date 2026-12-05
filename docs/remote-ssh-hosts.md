# Remote SSH Hosts (`tmux -C` + OpenSSH `ControlPersist`)

OwO Mux connects to remote SSH Hosts (such as a remote build workstation `devbox`) using `tmux` Control Mode over a persistent multiplexed OpenSSH `ControlMaster`/`ControlPersist` connection. Local (`local`) and remote (`devbox`) Sessions live side-by-side in one Sidebar, pre-existing `tmux` sessions on `devbox` are adopted automatically, and remote Sessions survive laptop lid-closes and Wi-Fi drops. One-off commands (ticket sync, probes, file index, artifact pulls) run over a second per-Host master (`c-<hash>.sock` beside the stream's `s-<hash>.sock`), so a large reply never queues ahead of the `tmux -C` stream; `ps` shows two `ssh: ... [mux]` masters per Host.

## 1. Configure `~/.config/owo/mux.toml`

Create `~/.config/owo/mux.toml` on your local machine:

```toml
[hosts.devbox]
label = "Dev Box"
ssh_alias = "devbox"
# Attach to the default tmux server so existing tmux sessions are adopted automatically.
# Uncomment tmux_socket to isolate OwO Mux on its own tmux server (-L owo-mux).
# tmux_socket = "owo-mux"
tmux_session = "owo-mux"
adopt_existing_sessions = true
# Compression=no avoids zlib CPU latency on Gigabit LAN / VPN.
compression = false
control_persist_secs = 600
server_alive_interval_secs = 15
server_alive_count_max = 3
pause_after_secs = 5
# Optional loopback forwards (for example Codex CLI OAuth callback on port 1455):
local_forwards = ["1455:localhost:1455"]
default_working_directory = "~/projects"
```

If `~/.config/owo/mux.toml` is absent, OwO Mux starts with the local `local` Host only. If the file exists with invalid syntax or unknown keys, OwO Mux surfaces the config error immediately without opening SSH connections.

When running OwO Mux natively on `devbox`, add a `[local]` table so `host_id = "devbox"` targets the local PTY and `[hosts.devbox]` is skipped without self-SSH:

```toml
[local]
id = "devbox"
label = "Dev Box"
```

## 2. Enable Remote Login Full Disk Access (TCC) on Remote macOS Hosts

On macOS remote Hosts, macOS attributes SSH commands to `/usr/libexec/sshd-keygen-wrapper`. Without Full Disk Access, commands under `~/Documents` or mounted volumes fail with `EPERM`:

1. Open **System Settings -> General -> Sharing -> Remote Login** (click the info `(i)` button).
2. Enable **Allow full disk access for remote users**.

## 3. Bootstrap `tmux` inside the Remote macOS `Aqua` GUI Session (CLI OAuth Keychain Compatibility)

On macOS, SSH login shells run in a `Background` Mach bootstrap session with no WindowServer access. If a `tmux` server is cold-started from SSH, every pane inherits that `Background` session and CLI OAuth tools (`claude`, `agy`, `codex`) fail with `errSecInteractionNotAllowed` (`OSStatus -25308`) when reading `login.keychain-db`.

Cold-starting `tmux` inside the remote macOS Host's **`Aqua`** GUI session fixes this permanently - every pane attached over SSH inherits `Aqua` Keychain access, identical to sitting in front of the machine in a local terminal.

Run the bundled bootstrap helper directly on the remote macOS Host (from a GUI terminal or once via SSH while logged into the GUI desktop):

```bash
./scripts/macos-aqua-tmux-bootstrap.sh install
```

This installs and loads `~/Library/LaunchAgents/dev.constdecimalserrno.owo-mux.tmux-aqua.plist` with `LimitLoadToSessionType = Aqua` and `AbandonProcessGroup = true`, starting `tmux new-session -d -A -s owo-mux` inside the GUI session on login (writing logs to `~/Library/Logs/`).

To verify `tmux >= 3.2`, TCC workspace access (defaulting to the remote `$HOME`), and Keychain lock state from your local machine:

```bash
./scripts/macos-aqua-tmux-bootstrap.sh doctor devbox
```

Pass an explicit remote absolute path as a second argument (e.g. `doctor devbox /path/to/projects`) to check a specific workspace directory.

## 4. Wire-Protocol Notes

- OwO Mux invokes `ssh -T` (non-PTY) with `exec tmux -C new-session -A -s <session>` because `tmux -CC` calls `tcgetattr(STDIN_FILENO)` and fails on non-PTY pipes; `ssh -T` disables remote TTY echo and MOTD banners cleanly.
- Input bytes are sent via binary-safe `send-keys -t %<pane> -H <hex...>` (chunked to 256 bytes per command).
- Backpressure uses `refresh-client -f pause-after=<secs>`; when `tmux` emits `%pause %<pane>`, OwO Mux snapshots state via `capture-pane -t %<pane> -p -e -J -S -` and resumes with `refresh-client -A '%<pane>:continue'`.
- Closing an adopted pre-existing remote pane detaches it from OwO Mux without killing the remote pane; closing a OwO Mux-spawned remote Session terminates its remote pane (`kill-pane`). Closing OwO Mux sends `detach-client` and drops only the local SSH client - remote `tmux` sessions keep running independently on the remote Host.

## 5. Hosting Remote Sessions on a Busy Build Box

When the remote Host also compiles Rust, a full `cargo` build competes with the agents, `tmux` and `sshd` that serve your OwO Mux panes. Measured on a Mac mini build box: load average 24 during builds, with 5.8 of 7.2 GB swap in use, and every builder sharing the default QoS with the interactive processes, so remote panes stuttered.

The macOS QoS clamp fixes the ordering. `taskpolicy -c utility` runs a process and all its children at utility QoS, so the scheduler serves default-QoS work first. A utility-clamped thread's wake latency p99 rises from 4.5 ms to 26 ms; that delay lands on the build, not on your terminal.

- `./scripts/ship.sh` and `./scripts/package-dmg.sh` already run their release build as `taskpolicy -c utility` with `CARGO_BUILD_JOBS=4` (a caller's `CARGO_BUILD_JOBS` wins).
- `./scripts/bench.sh`, including the `ship.sh` bench gate, runs at normal priority so measurements stay comparable with the recorded baselines.

To clamp your own `cargo` runs on the build box, add this to its `~/.zshrc` (opt-in; OwO Mux never edits your dotfiles):

```zsh
# Run interactive cargo below terminal priority; `command cargo` bypasses it (use it for `cargo bench`).
cargo() { CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" taskpolicy -c utility cargo "$@"; }
```

While a build is running, `pgrep -n rustc | xargs ps -o pid,pri,command -p` shows `PRI` 20 when clamped and 31 at default QoS.
