//! OwO-owned `claude` / `agy` PATH wrappers for local zsh Session shells (`#371`).
//!
//! The app writes `~/Library/Application Support/owo/mux/shell/` at launch: `bin/<agent>` scripts that run
//! `owo-mux agent-wrap`, and zsh startup files that chain to the user's own and then put `bin/` first on PATH
//! (after the user's rc files, which would otherwise push `~/.local/bin` ahead of it). Local default-zsh
//! Sessions start with `ZDOTDIR` pointed at it; remote Hosts are untouched.

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AgentRegistry, CoreError, OWO_MUX_SESSION_ID_ENV, current_epoch_ms, ensure_private_directory,
    find_real_agent_binary, format_uuid_v4, grok_status_line_config_overlay,
    parse_owo_mux_session_id_env, resolve_harness_status_line_script, shell_single_quote,
    update_claude_hook_telemetry_in_home,
};

/// Shim root relative to `$HOME`.
pub(crate) const AGENT_SHIM_RELATIVE_PATH: &str = "Library/Application Support/owo/mux/shell";
/// Hidden subcommand the `bin/<agent>` wrappers exec: `owo-mux agent-wrap <shim-bin-dir> <agent> [args…]`.
pub const AGENT_WRAP_SUBCOMMAND: &str = "agent-wrap";
/// Hidden subcommand invoked by injected Claude Code lifecycle hooks: `owo-mux claude-hook <event>`.
pub const CLAUDE_HOOK_SUBCOMMAND: &str = "claude-hook";
/// Hidden subcommand invoked by injected Claude Code `statusLine`: `owo-mux claude-statusline`.
pub const CLAUDE_STATUSLINE_SUBCOMMAND: &str = "claude-statusline";
/// Maximum stdin bytes read by `claude-hook` and `claude-statusline` (`RULE-027`).
const MAX_CLAUDE_HOOK_STDIN_BYTES: u64 = 256 * 1024;
/// Env var carrying the user's own `ZDOTDIR` (or `$HOME`) through the shim's zsh startup files.
const USER_ZDOTDIR_ENV: &str = "OWO_MUX_USER_ZDOTDIR";
/// Statusline command the one-click toast writes into settings, under the shim root.
const STATUS_LINE_LAUNCHER: &str = "owo-statusline";
/// Agents with a `StatusLineHook` or runtime config overlay that get a PATH wrapper.
const WRAPPED_AGENTS: [&str; 3] = ["claude", "agy", "grok"];

/// Sources the user's `$OWO_MUX_USER_ZDOTDIR/<file>` with `ZDOTDIR` pointing at the user's dir, like VS Code's
/// shell integration, so `.zshenv` / `.zprofile` behave exactly as without OwO.
fn zsh_chain(file: &str) -> String {
    format!(
        "# OwO Mux (#371): run your own {file}, then hand back to OwO's ZDOTDIR shim.\n\
         OWO_MUX_SHIM_ZDOTDIR=$ZDOTDIR\n\
         if [[ -f \"${USER_ZDOTDIR_ENV}/{file}\" ]]; then\n\
         \x20 ZDOTDIR=${USER_ZDOTDIR_ENV}\n\
         \x20 . \"${USER_ZDOTDIR_ENV}/{file}\"\n\
         \x20 {USER_ZDOTDIR_ENV}=$ZDOTDIR\n\
         \x20 ZDOTDIR=$OWO_MUX_SHIM_ZDOTDIR\n\
         fi\n"
    )
}

/// `.zshrc`: move `/etc/zshrc`'s `HISTFILE` (set from the shim `ZDOTDIR`) back to the user's, chain, restore the
/// user's `ZDOTDIR` (so `.zlogin` and nested shells are theirs), then put the wrappers first on PATH.
fn zshrc() -> String {
    format!(
        "[[ $HISTFILE == \"$ZDOTDIR/.zsh_history\" ]] && HISTFILE=${USER_ZDOTDIR_ENV}/.zsh_history\n\
         {}ZDOTDIR=${USER_ZDOTDIR_ENV}\n\
         owo_mux_agent_bin=${{OWO_MUX_SHIM_ZDOTDIR:h}}/bin\n\
         path=(\"$owo_mux_agent_bin\" ${{path:#$owo_mux_agent_bin}})\n\
         unset {USER_ZDOTDIR_ENV} OWO_MUX_SHIM_ZDOTDIR owo_mux_agent_bin\n",
        zsh_chain(".zshrc")
    )
}

/// `bin/<agent>`: hands off to `owo-mux agent-wrap`, or straight to the real agent if OwO Mux moved.
fn wrapper_script(exe: &str, bin_dir: &str, agent: &str) -> String {
    let exe = shell_single_quote(exe);
    let bin = shell_single_quote(bin_dir);
    format!(
        "#!/bin/sh\n\
         # OwO Mux (#371): adds the shared harness statusline when none is configured, then runs the real {agent}.\n\
         if [ -x {exe} ]; then exec {exe} {AGENT_WRAP_SUBCOMMAND} {bin} {agent} \"$@\"; fi\n\
         PATH=$(printf '%s\\n' \"$PATH\" | tr ':' '\\n' | grep -vxF -e {bin} -e {bin}/ | paste -sd: -) exec {agent} \"$@\"\n"
    )
}

/// `owo-statusline`: runs the newest installed, non-orphaned owo-harness `statusline.py` at every call (else the
/// `$OWO_HOME` clone), so the settings entry never pins a plugin version Claude Code later prunes.
const STATUS_LINE_LAUNCHER_SCRIPT: &str = r#"#!/bin/sh
# OwO Mux (#371): runs the newest installed owo-harness statusline.py; written by OwO Mux at launch.
cache="$HOME/.claude/plugins/cache/owo-harness/owo-harness"
script=
for version in $(ls "$cache" 2>/dev/null | grep -E '^[0-9]+(\.[0-9]+)*$' | sort -t. -k1,1n -k2,2n -k3,3n); do
  candidate="$cache/$version/tools/statusline/statusline.py"
  [ -f "$candidate" ] && [ ! -e "$cache/$version/.orphaned_at" ] && script=$candidate
done
if [ -z "$script" ]; then
  for owo in "$OWO_HOME" "$HOME/.owo" "$HOME/context"; do
    if [ -n "$owo" ] && [ -f "$owo/harness/tools/statusline/statusline.py" ]; then
      script="$owo/harness/tools/statusline/statusline.py"
      break
    fi
  done
fi
[ -n "$script" ] && exec "$script"
"#;

/// Absolute path of the `owo-statusline` launcher the toast writes into settings.
pub(crate) fn status_line_launcher(home: &Path) -> PathBuf {
    home.join(AGENT_SHIM_RELATIVE_PATH)
        .join(STATUS_LINE_LAUNCHER)
}

/// Writes the wrappers and zsh startup files under `root`, rewriting only files whose content changed.
pub(crate) fn install_agent_shims(root: &Path, exe: &Path) -> Result<(), CoreError> {
    let bin_dir = root.join("bin");
    let zsh_dir = root.join("zsh");
    let exe = exe
        .to_str()
        .ok_or_else(|| CoreError::backend("install agent shims", "app path is not UTF-8"))?;
    let bin = bin_dir
        .to_str()
        .ok_or_else(|| CoreError::backend("install agent shims", "shim path is not UTF-8"))?;
    let files = WRAPPED_AGENTS
        .iter()
        .map(|agent| (bin_dir.join(agent), wrapper_script(exe, bin, agent), 0o700))
        .chain([
            (zsh_dir.join(".zshenv"), zsh_chain(".zshenv"), 0o600),
            (zsh_dir.join(".zprofile"), zsh_chain(".zprofile"), 0o600),
            (zsh_dir.join(".zshrc"), zshrc(), 0o600),
            (
                root.join(STATUS_LINE_LAUNCHER),
                STATUS_LINE_LAUNCHER_SCRIPT.to_string(),
                0o700,
            ),
        ]);
    for (path, body, mode) in files {
        write_if_changed(&path, &body, mode).map_err(|err| {
            CoreError::backend("install agent shims", format!("{}: {err}", path.display()))
        })?;
    }
    Ok(())
}

/// Installs the shims for this app binary under the real `$HOME`; failures only cost the typed-agent statusline.
pub(crate) fn install_local_agent_shims() {
    let home = std::env::var_os("HOME").filter(|raw| !raw.is_empty());
    let result = match (home, std::env::current_exe()) {
        (Some(home), Ok(exe)) => {
            install_agent_shims(&Path::new(&home).join(AGENT_SHIM_RELATIVE_PATH), &exe)
        }
        (None, _) => Ok(()),
        (_, Err(err)) => Err(CoreError::backend("resolve app path", err.to_string())),
    };
    if let Err(err) = result {
        eprintln!("owo-mux agent shims not installed: {err}");
    }
}

/// Writes via a sibling temp file and `rename` so a shell starting mid-install never reads a half-written file.
fn write_if_changed(path: &Path, body: &str, mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shim path has no parent"))?;
    ensure_private_directory(parent).map_err(|(_, err)| err)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to overwrite symlink or non-regular shim file",
            ));
        }
        Ok(meta) => {
            let mode_matches = (meta.permissions().mode() & 0o777) == mode;
            if mode_matches && fs::read_to_string(path).is_ok_and(|current| current == body) {
                return Ok(());
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    static NEXT_SHIM_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_SHIM_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("owo-tmp-{}-{seq}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    let write_res = file.write_all(body.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Env for a local default-shell Session: `ZDOTDIR` → the installed zsh shim, carrying the user's own `ZDOTDIR`
/// (or `$HOME`). Empty for non-zsh shells or when the shim isn't installed.
pub(crate) fn zsh_shim_env(
    shell: &str,
    home: &Path,
    user_zdotdir: Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let zsh_dir = home.join(AGENT_SHIM_RELATIVE_PATH).join("zsh");
    let is_zsh = Path::new(shell).file_name() == Some(OsStr::new("zsh"));
    if !is_zsh || !zsh_dir.join(".zshrc").is_file() {
        return Vec::new();
    }
    // An inherited shim ZDOTDIR (OwO launched from an OwO Session) would make `.zshenv` source itself.
    let user_zdotdir = user_zdotdir
        .filter(|dir| !dir.is_empty() && Path::new(dir) != zsh_dir)
        .unwrap_or_else(|| home.as_os_str().to_os_string());
    vec![
        (OsString::from("ZDOTDIR"), zsh_dir.into_os_string()),
        (OsString::from(USER_ZDOTDIR_ENV), user_zdotdir),
    ]
}

/// `owo-mux agent-wrap <shim-bin-dir> <agent> [args…]`: execs the real agent with #340/#484's `--settings`
/// (lifecycle hooks + statusline when unset) and `--session-id <uuid>` (for typed `claude`) added.
/// Only returns on failure.
pub fn run_agent_wrapper(args: &[String]) -> io::Error {
    let [bin_dir, agent, agent_args @ ..] = args else {
        return io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("usage: owo-mux {AGENT_WRAP_SUBCOMMAND} <shim-bin-dir> <agent> [args…]"),
        );
    };
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let Some(real) = find_real_agent_binary(agent, &path_var, Path::new(bin_dir)) else {
        return io::Error::new(
            io::ErrorKind::NotFound,
            format!("{agent}: command not found"),
        );
    };
    let agents = AgentRegistry::builtin();
    let args = match std::env::var_os("HOME").filter(|raw| !raw.is_empty()) {
        Some(home) => apply_harness_status_line(
            &agents,
            agent,
            agent_args.to_vec(),
            Path::new(&home),
            std::env::current_dir().ok().as_deref(),
        ),
        None => agent_args.to_vec(),
    };
    let args = apply_local_session_id(&agents, agent, args);
    let mut cmd = Command::new(real);
    cmd.args(args);
    if agent == "grok"
        && let Some(home) = std::env::var_os("HOME").filter(|raw| !raw.is_empty())
    {
        let existing_cfg = std::env::var("GROK_CONFIG").ok();
        let existing_cfg_path = std::env::var("GROK_CONFIG_PATH").ok();
        let grok_home = std::env::var("GROK_HOME").ok();
        if let Some(overlay) = grok_status_line_config_overlay(
            existing_cfg.as_deref(),
            existing_cfg_path.as_deref(),
            Path::new(&home),
            grok_home.as_deref(),
            |path: &Path| {
                const MAX_GROK_CONFIG_BYTES: u64 = 64 * 1024;
                let file = fs::File::open(path)?;
                let mut bytes = Vec::new();
                file.take(MAX_GROK_CONFIG_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if (bytes.len() as u64) > MAX_GROK_CONFIG_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "grok config.toml exceeds size cap",
                    ));
                }
                String::from_utf8(bytes)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
            },
        ) {
            cmd.env("GROK_CONFIG", overlay);
        }
    }
    cmd.exec()
}

/// Prepends a fresh `--session-id <uuid>` for a local launch of a profile that binds one (`claude`),
/// so parallel panes in the same workspace read their own transcripts (`AgentRegistry::apply_session_id_flag`).
pub(crate) fn apply_local_session_id(
    agents: &AgentRegistry,
    agent_id_or_cmd: &str,
    args: Vec<String>,
) -> Vec<String> {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom")
        .and_then(|mut urandom| Read::read_exact(&mut urandom, &mut bytes));
    match read {
        Ok(()) => agents.apply_session_id_flag(agent_id_or_cmd, args, &format_uuid_v4(bytes)),
        Err(err) => {
            eprintln!(
                "owo-mux could not read /dev/urandom for a session id, launching unbound: {err}"
            );
            args
        }
    }
}

/// Adds `--settings` for OwO-launched and typed local agents: for `claude`, injects lightweight
/// lifecycle hooks (`claude-hook`) plus structured `statusLine` (`claude-statusline`, when no user/project
/// settings file already declares one); for other hooked agents (`agy`), injects the harness `statusline.py`.
pub(crate) fn apply_harness_status_line(
    agents: &AgentRegistry,
    agent: &str,
    args: Vec<String>,
    home: &Path,
    cwd: Option<&Path>,
) -> Vec<String> {
    let owo_home = std::env::var("OWO_HOME").ok();
    let script = resolve_harness_status_line_script(home, owo_home.as_deref());
    if let Ok(exe) = std::env::current_exe() {
        return agents.apply_claude_telemetry_settings(
            agent,
            args,
            &exe,
            script.as_deref(),
            home,
            cwd,
            |path: &Path| fs::read_to_string(path),
        );
    }
    let Some(script) = script else {
        return args;
    };
    agents.apply_status_line_settings(agent, args, &script, home, cwd, |path: &Path| {
        fs::read_to_string(path)
    })
}

/// Reads bounded stdin bytes for Claude hook / statusLine subcommands (`RULE-027`).
fn read_bounded_stdin() -> Vec<u8> {
    let mut buf = Vec::new();
    if let Err(err) = io::stdin()
        .take(MAX_CLAUDE_HOOK_STDIN_BYTES)
        .read_to_end(&mut buf)
    {
        eprintln!("owo-mux claude hook stdin read failed: {err}");
    }
    buf
}

/// Persists a Claude Code lifecycle hook event for `owo_session_id` under `home` using a locked
/// read-modify-write so concurrent hooks never drop updates.
pub(crate) fn handle_claude_hook_event(home: &Path, owo_session_id: u64, event: &str, stdin: &str) {
    let now_ms = current_epoch_ms();
    if let Err(err) = update_claude_hook_telemetry_in_home(home, owo_session_id, |state| {
        state.apply_claude_lifecycle_hook_json(event, stdin, now_ms)
    }) {
        eprintln!("owo-mux claude-hook telemetry update failed: {err}");
    }
}

/// `owo-mux claude-hook <event>`: records one Claude Code lifecycle hook event into the session's
/// private telemetry JSON file, emitting nothing to stdout so Claude Code's hook protocol is untouched.
pub fn run_claude_hook(args: &[String]) {
    let Some(event) = args.first().map(String::as_str) else {
        return;
    };
    let Some(session_id) = std::env::var(OWO_MUX_SESSION_ID_ENV)
        .ok()
        .and_then(|raw| parse_owo_mux_session_id_env(&raw))
    else {
        return;
    };
    let Some(home) = std::env::var_os("HOME").filter(|raw| !raw.is_empty()) else {
        return;
    };
    let stdin_bytes = read_bounded_stdin();
    let stdin_str = String::from_utf8_lossy(&stdin_bytes);
    handle_claude_hook_event(Path::new(&home), session_id, event, &stdin_str);
}

/// `owo-mux claude-statusline`: captures structured Claude Code `statusLine` JSON into the session's
/// private telemetry JSON file, then forwards the exact stdin payload to the harness `statusline.py`
/// when installed so Claude Code's terminal status line renders normally.
pub fn run_claude_statusline() {
    let stdin_bytes = read_bounded_stdin();
    let home = std::env::var_os("HOME").filter(|raw| !raw.is_empty());
    if let (Some(home_os), Some(session_id)) = (
        home.as_ref(),
        std::env::var(OWO_MUX_SESSION_ID_ENV)
            .ok()
            .and_then(|raw| parse_owo_mux_session_id_env(&raw)),
    ) {
        let now_ms = current_epoch_ms();
        let stdin_str = String::from_utf8_lossy(&stdin_bytes);
        if let Err(err) =
            update_claude_hook_telemetry_in_home(Path::new(home_os), session_id, |state| {
                state.apply_claude_status_line_json(&stdin_str, now_ms)
            })
        {
            eprintln!("owo-mux claude-statusline telemetry update failed: {err}");
        }
    }
    if let Some(home_os) = home {
        let owo_home = std::env::var("OWO_HOME").ok();
        if let Some(script) =
            resolve_harness_status_line_script(Path::new(&home_os), owo_home.as_deref())
            && let Ok(mut child) = Command::new(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::inherit())
                .stderr(Stdio::null())
                .spawn()
        {
            if let Some(mut child_stdin) = child.stdin.take()
                && let Err(err) = child_stdin.write_all(&stdin_bytes)
                && err.kind() != io::ErrorKind::BrokenPipe
            {
                eprintln!("owo-mux claude-statusline child write failed: {err}");
            }
            if let Err(err) = child.wait() {
                eprintln!("owo-mux claude-statusline child wait failed: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_home(prefix: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "owo-mux-shim-{prefix}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::remove_dir_all(&dir) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn shim_env_targets_installed_zsh_only() -> TestResult {
        let home = temp_home("env")?;
        assert!(zsh_shim_env("/bin/zsh", &home, None).is_empty());
        install_agent_shims(
            &home.join(AGENT_SHIM_RELATIVE_PATH),
            Path::new("/x/owo-mux"),
        )?;
        assert!(zsh_shim_env("/bin/bash", &home, None).is_empty());
        let env = zsh_shim_env("/bin/zsh", &home, Some(OsString::new()));
        assert_eq!(
            env,
            vec![
                (
                    OsString::from("ZDOTDIR"),
                    home.join(AGENT_SHIM_RELATIVE_PATH)
                        .join("zsh")
                        .into_os_string()
                ),
                (
                    OsString::from(USER_ZDOTDIR_ENV),
                    home.clone().into_os_string()
                ),
            ]
        );
        fs::remove_dir_all(&home)?;
        Ok(())
    }

    /// Real zsh: the user's `.zshrc` prepends its own bin dir, yet the wrapper dir still ends up first, the
    /// user's ZDOTDIR is restored, and `claude` resolves to the wrapper.
    #[test]
    fn zsh_shim_puts_wrappers_first_after_user_rc_files() -> TestResult {
        if !Path::new("/bin/zsh").is_file() {
            return Ok(());
        }
        let home = temp_home("zsh")?;
        let root = home.join(AGENT_SHIM_RELATIVE_PATH);
        install_agent_shims(&root, Path::new("/x/owo-mux"))?;
        fs::write(
            home.join(".zshrc"),
            "path=(\"$HOME/.local/bin\" $path)\nexport OWO_TEST_RC=1\n",
        )?;
        fs::write(home.join(".zshenv"), "export OWO_TEST_ENV=1\n")?;
        let mut command = Command::new("/bin/zsh");
        command
            .args([
                "-l",
                "-i",
                "-c",
                "print -r -- \"$path[1]|$ZDOTDIR|$OWO_TEST_RC$OWO_TEST_ENV|${commands[claude]}|$HISTFILE\"",
            ])
            .env("HOME", &home)
            .env_remove("ZDOTDIR")
            .env_remove("HISTFILE");
        for (key, value) in zsh_shim_env("/bin/zsh", &home, None) {
            command.env(key, value);
        }
        let output = command.output()?;
        let stdout = String::from_utf8(output.stdout)?;
        let bin = root.join("bin");
        let expected = format!(
            "{}|{}|11|{}|{}",
            bin.display(),
            home.display(),
            bin.join("claude").display(),
            home.join(".zsh_history").display()
        );
        assert_eq!(stdout.lines().last(), Some(expected.as_str()));
        fs::remove_dir_all(&home)?;
        Ok(())
    }

    #[test]
    fn wrapper_falls_back_to_the_real_agent_when_the_app_is_gone() -> TestResult {
        let home = temp_home("fallback")?;
        let root = home.join(AGENT_SHIM_RELATIVE_PATH);
        install_agent_shims(&root, &home.join("missing/owo-mux"))?;
        let real = home.join("real");
        fs::create_dir_all(&real)?;
        fs::write(real.join("claude"), "#!/bin/sh\necho real \"$@\"\n")?;
        fs::set_permissions(real.join("claude"), fs::Permissions::from_mode(0o755))?;
        let path = std::env::join_paths([
            root.join("bin"),
            real,
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])?;
        let output = Command::new(root.join("bin/claude"))
            .arg("hi there")
            .env("PATH", path)
            .output()?;
        assert_eq!(String::from_utf8(output.stdout)?, "real hi there\n");
        fs::remove_dir_all(&home)?;
        Ok(())
    }

    #[test]
    fn status_line_launcher_runs_the_newest_non_orphaned_harness() -> TestResult {
        let home = temp_home("launcher")?;
        install_agent_shims(
            &home.join(AGENT_SHIM_RELATIVE_PATH),
            Path::new("/x/owo-mux"),
        )?;
        let cache = home.join(".claude/plugins/cache/owo-harness/owo-harness");
        for version in ["0.2.2", "0.2.3", "0.2.10"] {
            let script = cache.join(version).join("tools/statusline/statusline.py");
            fs::create_dir_all(script.parent().ok_or("no parent")?)?;
            fs::write(&script, format!("#!/bin/sh\necho {version}\n"))?;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        }
        fs::write(cache.join("0.2.10/.orphaned_at"), "")?;
        let output = Command::new(status_line_launcher(&home))
            .env("HOME", &home)
            .env_remove("OWO_HOME")
            .output()?;
        assert_eq!(String::from_utf8(output.stdout)?, "0.2.3\n");
        fs::remove_dir_all(&home)?;
        Ok(())
    }

    #[test]
    fn install_agent_shims_uses_canonical_owo_mux_shell_and_enforces_0700_0600() -> TestResult {
        assert_eq!(
            AGENT_SHIM_RELATIVE_PATH,
            "Library/Application Support/owo/mux/shell"
        );
        let home = temp_home("perms")?;
        let root = home.join(AGENT_SHIM_RELATIVE_PATH);
        install_agent_shims(&root, Path::new("/x/owo-mux"))?;

        let owo_dir = home.join("Library/Application Support/owo");
        let mux_dir = owo_dir.join("mux");
        assert_eq!(
            fs::symlink_metadata(&owo_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&mux_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&root)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(root.join("zsh/.zshrc"))?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::symlink_metadata(root.join("bin/claude"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        fs::remove_dir_all(&home)?;
        Ok(())
    }

    #[test]
    fn claude_telemetry_settings_injects_hooks_and_respects_existing_status_line() -> TestResult {
        let agents = AgentRegistry::builtin();
        let home = temp_home("claude-settings")?;
        let exe = Path::new("/opt/owo-mux");

        // No user settings: injects both `statusLine` and all 8 lifecycle `hooks`.
        let injected = agents.apply_claude_telemetry_settings(
            "claude",
            vec!["fix bug".to_string()],
            exe,
            None,
            &home,
            None,
            |p| fs::read_to_string(p),
        );
        assert_eq!(injected.first().map(String::as_str), Some("--settings"));
        let settings_json = injected.get(1).ok_or("expected settings json")?;
        assert!(settings_json.contains("claude-statusline"));
        for event in owo_mux_core::CLAUDE_LIFECYCLE_HOOK_EVENTS {
            assert!(
                settings_json.contains(&format!("claude-hook {event}")),
                "missing hook for {event}"
            );
        }

        // Existing user statusLine: keeps user's statusLine (omits `statusLine` key) while still injecting `hooks`.
        fs::create_dir_all(home.join(".claude"))?;
        fs::write(
            home.join(".claude/settings.json"),
            r#"{"statusLine":{"type":"command","command":"my-custom-statusline"}}"#,
        )?;
        let hooks_only = agents.apply_claude_telemetry_settings(
            "claude",
            vec![],
            exe,
            None,
            &home,
            None,
            |p| fs::read_to_string(p),
        );
        assert_eq!(hooks_only.first().map(String::as_str), Some("--settings"));
        let hooks_json = hooks_only.get(1).ok_or("expected hooks-only settings json")?;
        assert!(!hooks_json.contains("statusLine"));
        assert!(hooks_json.contains("claude-hook SessionStart"));

        // Explicit --settings or passthrough subcommand is left untouched.
        let explicit = agents.apply_claude_telemetry_settings(
            "claude",
            vec!["--settings".into(), "{}".into()],
            exe,
            None,
            &home,
            None,
            |p| fs::read_to_string(p),
        );
        assert_eq!(explicit, vec!["--settings", "{}"]);

        let mcp = agents.apply_claude_telemetry_settings(
            "claude",
            vec!["mcp".into(), "list".into()],
            exe,
            None,
            &home,
            None,
            |p| fs::read_to_string(p),
        );
        assert_eq!(mcp, vec!["mcp", "list"]);

        fs::remove_dir_all(&home)?;
        Ok(())
    }

    #[test]
    fn apply_local_session_id_binds_typed_claude_unless_session_already_chosen() {
        let agents = AgentRegistry::builtin();
        let bound = apply_local_session_id(&agents, "claude", vec!["hello".into()]);
        assert_eq!(bound.first().map(String::as_str), Some("--session-id"));
        assert_eq!(bound.get(2).map(String::as_str), Some("hello"));
        assert_eq!(bound.get(1).map(String::len), Some(36));

        let resumed = apply_local_session_id(&agents, "claude", vec!["--resume".into()]);
        assert_eq!(resumed, vec!["--resume"]);

        let continued = apply_local_session_id(&agents, "claude", vec!["--continue".into()]);
        assert_eq!(continued, vec!["--continue"]);

        let explicit = apply_local_session_id(
            &agents,
            "claude",
            vec!["--session-id".into(), "11111111-1111-4111-8111-111111111111".into()],
        );
        assert_eq!(
            explicit,
            vec!["--session-id", "11111111-1111-4111-8111-111111111111"]
        );
    }
}
