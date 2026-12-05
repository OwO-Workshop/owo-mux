//! OwO-owned `claude` / `agy` PATH wrappers for local zsh Session shells (`#371`).
//!
//! The app writes `~/Library/Application Support/owo-mux/shell/` at launch: `bin/<agent>` scripts that run
//! `owo-mux agent-wrap`, and zsh startup files that chain to the user's own and then put `bin/` first on PATH
//! (after the user's rc files, which would otherwise push `~/.local/bin` ahead of it). Local default-zsh
//! Sessions start with `ZDOTDIR` pointed at it; remote Hosts are untouched.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use owo_mux_core::{
    AgentRegistry, CoreError, find_real_agent_binary, resolve_harness_status_line_script,
    shell_single_quote,
};

/// Shim root relative to `$HOME`.
pub(crate) const AGENT_SHIM_RELATIVE_PATH: &str = "Library/Application Support/owo-mux/shell";
/// Hidden subcommand the `bin/<agent>` wrappers exec: `owo-mux agent-wrap <shim-bin-dir> <agent> [args…]`.
pub const AGENT_WRAP_SUBCOMMAND: &str = "agent-wrap";
/// Env var carrying the user's own `ZDOTDIR` (or `$HOME`) through the shim's zsh startup files.
const USER_ZDOTDIR_ENV: &str = "OWO_MUX_USER_ZDOTDIR";
/// Agents with a `StatusLineHook` that get a PATH wrapper.
const WRAPPED_AGENTS: [&str; 2] = ["claude", "agy"];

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

/// `.zshrc`: chain, restore the user's `ZDOTDIR` (so `.zlogin` and nested shells are theirs), then put the
/// wrappers first on PATH.
fn zshrc() -> String {
    format!(
        "{}ZDOTDIR=${USER_ZDOTDIR_ENV}\n\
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
         PATH=$(printf '%s\\n' \"$PATH\" | tr ':' '\\n' | grep -vxF {bin} | paste -sd: -) exec {agent} \"$@\"\n"
    )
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
        .map(|agent| (bin_dir.join(agent), wrapper_script(exe, bin, agent), 0o755))
        .chain([
            (zsh_dir.join(".zshenv"), zsh_chain(".zshenv"), 0o644),
            (zsh_dir.join(".zprofile"), zsh_chain(".zprofile"), 0o644),
            (zsh_dir.join(".zshrc"), zshrc(), 0o644),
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

fn write_if_changed(path: &Path, body: &str, mode: u32) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == body) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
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
    let user_zdotdir = user_zdotdir
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| home.as_os_str().to_os_string());
    vec![
        (OsString::from("ZDOTDIR"), zsh_dir.into_os_string()),
        (OsString::from(USER_ZDOTDIR_ENV), user_zdotdir),
    ]
}

/// `owo-mux agent-wrap <shim-bin-dir> <agent> [args…]`: execs the real agent with #340's `--settings` statusline
/// added when nothing configures one. Only returns on failure.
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
    let args = wrapped_agent_args(agent, agent_args.to_vec());
    std::process::Command::new(real).args(args).exec()
}

/// Adds the harness statusline `--settings` to `args` per `AgentRegistry::apply_status_line_settings`.
fn wrapped_agent_args(agent: &str, args: Vec<String>) -> Vec<String> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
    else {
        return args;
    };
    let owo_home = std::env::var("OWO_HOME").ok();
    let Some(script) = resolve_harness_status_line_script(&home, owo_home.as_deref()) else {
        return args;
    };
    let cwd = std::env::current_dir().ok();
    AgentRegistry::builtin().apply_status_line_settings(
        agent,
        args,
        &script,
        &home,
        cwd.as_deref(),
        |path: &Path| fs::read_to_string(path),
    )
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
        let _ = fs::remove_dir_all(&dir);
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
                "print -r -- \"$path[1]|$ZDOTDIR|$OWO_TEST_RC$OWO_TEST_ENV|${commands[claude]}\"",
            ])
            .env("HOME", &home)
            .env_remove("ZDOTDIR");
        for (key, value) in zsh_shim_env("/bin/zsh", &home, None) {
            command.env(key, value);
        }
        let output = command.output()?;
        let stdout = String::from_utf8(output.stdout)?;
        let bin = root.join("bin");
        let expected = format!(
            "{}|{}|11|{}",
            bin.display(),
            home.display(),
            bin.join("claude").display()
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
}
