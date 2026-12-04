use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use owo_mux_core::{
    CoreError, DispatchPlan, Host, HostKind, LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH,
    REMOTE_HOMEBREW_PATH_PREFIX, RemoteHostConfig, RepoSlug, WORKTREE_SETUP_HOOK_RELATIVE_PATH,
    build_ssh_multiplexed_command_args, is_idle_shell_command, parse_github_remote_url,
};

pub use owo_mux_core::{decode_working_directory_path, shell_single_quote};

/// Stdout marker emitted by the remote SSH worktree helper when the setup hook runs.
const SETUP_HOOK_MARKER: &str = "OWO_MUX_SETUP_HOOK_RAN";
/// Deprecation warning emitted to stderr when falling back to legacy `.code-buddy/setup.sh`.
pub const LEGACY_SETUP_HOOK_DEPRECATION_WARNING: &str = "owo-mux: running legacy .code-buddy/setup.sh; migrate to .owo-mux/setup.sh (removed next release)";

/// Connection timeout in seconds for non-interactive SSH worktree preparation.
const SSH_CONNECT_TIMEOUT_SECONDS: u32 = 10;

/// Git's exit code for repository/remote errors (such as "not a git repository" or missing `origin`).
const GIT_FATAL_EXIT_CODE: i32 = 128;

/// Upper bound of standard non-shell/non-signal command exit codes (POSIX `126`/`127` are exec errors, `>= 129` are signals).
const POSIX_MAX_COMMAND_EXIT_CODE: i32 = 125;

/// Result returned after creating a worktree and optionally executing `.owo-mux/setup.sh` (or legacy `.code-buddy/setup.sh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    pub worktree_path: String,
    pub setup_hook_ran: bool,
}

/// Resolves the worktree setup hook inside `worktree_root`, preferring `.owo-mux/setup.sh`
/// and falling back for 1 release to legacy `.code-buddy/setup.sh` (`RULE-027`).
///
/// Returns `(script_path, relative_path, is_legacy)` when a hook file exists.
pub fn resolve_worktree_setup_hook(worktree_root: &Path) -> Option<(PathBuf, &'static str, bool)> {
    let primary = worktree_root.join(WORKTREE_SETUP_HOOK_RELATIVE_PATH);
    if primary.is_file() {
        return Some((primary, WORKTREE_SETUP_HOOK_RELATIVE_PATH, false));
    }
    let legacy = worktree_root.join(LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH);
    if legacy.is_file() {
        return Some((legacy, LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH, true));
    }
    None
}

/// Resolved executable, argument list, and working directory passed to `CockpitRuntime::spawn_session`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSpawnCommand {
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<String>,
}

/// Builds the remote POSIX shell script that validates the repo, creates the worktree, runs
/// `.owo-mux/setup.sh` (falling back with a deprecation warning to `.code-buddy/setup.sh`),
/// and rolls back the worktree + branch if the hook fails.
pub fn build_remote_worktree_script(plan: &DispatchPlan) -> String {
    let quoted_parent_dir = shell_single_quote(&plan.worktree_parent_dir);
    let quoted_repo_root = shell_single_quote(&plan.repo_root);
    let quoted_branch_name = shell_single_quote(&plan.branch_name);
    let quoted_worktree_path = shell_single_quote(&plan.worktree_path);
    let quoted_setup_hook = shell_single_quote(WORKTREE_SETUP_HOOK_RELATIVE_PATH);
    let quoted_legacy_hook = shell_single_quote(LEGACY_WORKTREE_SETUP_HOOK_RELATIVE_PATH);
    let quoted_legacy_warn = shell_single_quote(LEGACY_SETUP_HOOK_DEPRECATION_WARNING);

    format!(
        "set -e; \
         [ -d {quoted_repo_root} ] || {{ printf 'repository not found: %s\\n' {quoted_repo_root} >&2; exit 1; }}; \
         [ ! -e {quoted_worktree_path} ] || {{ printf 'worktree path already exists: %s\\n' {quoted_worktree_path} >&2; exit 1; }}; \
         mkdir -p {quoted_parent_dir}; \
         git -C {quoted_repo_root} worktree add -b {quoted_branch_name} {quoted_worktree_path}; \
         hook=''; \
         if [ -f {quoted_worktree_path}/{quoted_setup_hook} ]; then \
           hook={quoted_setup_hook}; \
         elif [ -f {quoted_worktree_path}/{quoted_legacy_hook} ]; then \
           printf '%s\\n' {quoted_legacy_warn} >&2; \
           hook={quoted_legacy_hook}; \
         fi; \
         if [ -n \"$hook\" ]; then \
           if ! (cd {quoted_worktree_path} && if [ -x \"$hook\" ]; then ./\"$hook\"; else sh \"$hook\"; fi); then \
             git -C {quoted_repo_root} worktree remove --force {quoted_worktree_path} >/dev/null 2>&1 || true; \
             git -C {quoted_repo_root} branch -D {quoted_branch_name} >/dev/null 2>&1 || true; \
             exit 1; \
           fi; \
           printf '{SETUP_HOOK_MARKER}\\n'; \
         fi"
    )
}

/// Creates the isolated Git worktree (`../<repo>-wt/issue-<n>` on `owo/<n>-<slug>`) and runs
/// `.owo-mux/setup.sh` (or legacy `.code-buddy/setup.sh`) if present, targeting either local or remote SSH.
pub fn prepare_worktree_for_host(
    plan: &DispatchPlan,
    host: &Host,
) -> Result<PreparedWorktree, CoreError> {
    match &host.kind {
        HostKind::Local => prepare_local_worktree(plan),
        HostKind::RemoteSsh { alias } => prepare_remote_worktree(plan, alias),
    }
}

/// Creates a local git worktree and runs `.owo-mux/setup.sh` (or legacy `.code-buddy/setup.sh` with deprecation warning), rolling back if setup fails.
fn prepare_local_worktree(plan: &DispatchPlan) -> Result<PreparedWorktree, CoreError> {
    // Validate repo existence and absence of target worktree before creating parent dirs (PROG-064).
    if !Path::new(&plan.repo_root).is_dir() {
        return Err(CoreError::backend(
            "git worktree add",
            format!("repository directory does not exist: {}", plan.repo_root),
        ));
    }
    if Path::new(&plan.worktree_path).exists() {
        return Err(CoreError::backend(
            "git worktree add",
            format!("worktree path already exists: {}", plan.worktree_path),
        ));
    }

    fs::create_dir_all(&plan.worktree_parent_dir).map_err(|err| {
        CoreError::backend(
            format!("create worktree parent `{}`", plan.worktree_parent_dir),
            err.to_string(),
        )
    })?;

    let git_output = Command::new("git")
        .arg("-C")
        .arg(&plan.repo_root)
        .args([
            "worktree",
            "add",
            "-b",
            &plan.branch_name,
            &plan.worktree_path,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| CoreError::backend("git worktree add", err.to_string()))?;

    if !git_output.status.success() {
        return Err(CoreError::backend(
            "git worktree add",
            stderr_or_status(&git_output),
        ));
    }

    let mut setup_hook_ran = false;
    if let Some((setup_script, hook_rel_path, is_legacy)) =
        resolve_worktree_setup_hook(Path::new(&plan.worktree_path))
    {
        if is_legacy {
            eprintln!("{LEGACY_SETUP_HOOK_DEPRECATION_WARNING}");
        }
        let mut hook_cmd = if is_executable_file(&setup_script) {
            Command::new(&setup_script)
        } else {
            let mut sh_cmd = Command::new("sh");
            sh_cmd.arg(&setup_script);
            sh_cmd
        };

        let hook_result = hook_cmd
            .current_dir(&plan.worktree_path)
            .stdin(Stdio::null())
            .output();

        let hook_output = match hook_result {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                rollback_local_worktree(plan);
                return Err(CoreError::backend(
                    format!("run {hook_rel_path}"),
                    stderr_or_status(&output),
                ));
            }
            Err(err) => {
                rollback_local_worktree(plan);
                return Err(CoreError::backend(
                    format!("run {hook_rel_path}"),
                    err.to_string(),
                ));
            }
        };
        let _ = hook_output;
        setup_hook_ran = true;
    }

    Ok(PreparedWorktree {
        worktree_path: plan.worktree_path.clone(),
        setup_hook_ran,
    })
}

/// Best-effort rollback removing the newly created worktree directory and branch after a failed setup hook.
fn rollback_local_worktree(plan: &DispatchPlan) {
    let _ = Command::new("git")
        .arg("-C")
        .arg(&plan.repo_root)
        .args(["worktree", "remove", "--force", &plan.worktree_path])
        .stdin(Stdio::null())
        .output();
    let _ = Command::new("git")
        .arg("-C")
        .arg(&plan.repo_root)
        .args(["branch", "-D", &plan.branch_name])
        .stdin(Stdio::null())
        .output();
}

/// Returns `true` on Unix when `path` has any executable permission bit (`0o111`) set.
fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Executes `build_remote_worktree_script` on `ssh_alias` over non-interactive SSH (`BatchMode=yes`).
fn prepare_remote_worktree(
    plan: &DispatchPlan,
    ssh_alias: &str,
) -> Result<PreparedWorktree, CoreError> {
    let remote_script = build_remote_worktree_script(plan);
    let timeout_option = format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECONDS}");

    let output = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            &timeout_option,
            "--",
            ssh_alias,
            &remote_script,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            CoreError::backend(format!("ssh {ssh_alias} worktree add"), err.to_string())
        })?;

    if !output.status.success() {
        return Err(CoreError::backend(
            format!("ssh {ssh_alias} worktree add"),
            stderr_or_status(&output),
        ));
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains(LEGACY_SETUP_HOOK_DEPRECATION_WARNING) {
        eprintln!("{LEGACY_SETUP_HOOK_DEPRECATION_WARNING}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(PreparedWorktree {
        worktree_path: plan.worktree_path.clone(),
        setup_hook_ran: stdout.contains(SETUP_HOOK_MARKER),
    })
}

/// Builds the unmodified native CLI spawn specification for launching `agent_command` + `agent_args`
/// on `host` with login-shell `PATH` bootstrap and interactive login-shell fallback on exit (`RULE-027`).
pub fn build_agent_spawn_command(
    agent_command: &str,
    agent_args: &[String],
    working_directory: Option<String>,
    host: &Host,
    login_shell: &str,
) -> DispatchSpawnCommand {
    let agent_cmdline = format_agent_cmdline(agent_command, agent_args);
    let path_bootstrap = "export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"";

    match &host.kind {
        HostKind::Local => {
            if agent_args.is_empty() && is_idle_shell_command(agent_command) {
                let default_shell_name = Path::new(login_shell)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(login_shell);
                if agent_command == default_shell_name || agent_command == login_shell {
                    DispatchSpawnCommand {
                        program: None,
                        args: Vec::new(),
                        working_directory,
                    }
                } else {
                    DispatchSpawnCommand {
                        program: Some(agent_command.to_string()),
                        args: vec!["-l".to_string()],
                        working_directory,
                    }
                }
            } else {
                let quoted_login_shell = shell_single_quote(login_shell);
                let script =
                    format!("{path_bootstrap}; {agent_cmdline}; exec {quoted_login_shell} -l");
                DispatchSpawnCommand {
                    program: Some(login_shell.to_string()),
                    args: vec!["-l".to_string(), "-c".to_string(), script],
                    working_directory,
                }
            }
        }
        HostKind::RemoteSsh { .. } => {
            if agent_args.is_empty() && is_idle_shell_command(agent_command) {
                if agent_command == "zsh" {
                    DispatchSpawnCommand {
                        program: None,
                        args: Vec::new(),
                        working_directory,
                    }
                } else {
                    DispatchSpawnCommand {
                        program: Some(agent_command.to_string()),
                        args: vec!["-l".to_string()],
                        working_directory,
                    }
                }
            } else {
                let script =
                    format!("{path_bootstrap}; {agent_cmdline}; exec ${{SHELL:-/bin/zsh}} -l");
                DispatchSpawnCommand {
                    program: Some("/bin/zsh".to_string()),
                    args: vec!["-l".to_string(), "-c".to_string(), script],
                    working_directory,
                }
            }
        }
    }
}

/// Builds the unmodified native CLI spawn specification for a dispatched worktree Session.
///
/// Both local (`LocalPtySessionBackend`) and remote SSH (`RemoteTmuxSessionBackend` via
/// `MultiHostSessionBackend`) execute directly on the target Host in `plan.worktree_path`,
/// so remote Hosts launch inside remote `tmux -CC` windows with no double-SSH nesting.
pub fn build_dispatch_spawn_command(
    plan: &DispatchPlan,
    host: &Host,
    login_shell: &str,
) -> DispatchSpawnCommand {
    build_agent_spawn_command(
        &plan.agent_command,
        &plan.agent_args,
        Some(plan.worktree_path.clone()),
        host,
        login_shell,
    )
}

/// POSIX-single-quotes `agent_command` and every argument in `agent_args`, joining them with spaces.
fn format_agent_cmdline(agent_command: &str, agent_args: &[String]) -> String {
    let mut parts = Vec::with_capacity(agent_args.len() + 1);
    parts.push(shell_single_quote(agent_command));
    for arg in agent_args {
        parts.push(shell_single_quote(arg));
    }
    parts.join(" ")
}

/// Discovers the GitHub `RepoSlug` and main checkout root directory for a local working directory
/// (accepting raw filesystem paths or OSC 7 `file://` URIs, and resolving linked worktrees back
/// to the primary repository checkout via `--git-common-dir`).
pub fn discover_git_repo_from_dir(dir: &str) -> Option<(RepoSlug, String)> {
    let decoded_dir = decode_working_directory_path(dir)?;
    if !Path::new(&decoded_dir).is_dir() {
        return None;
    }

    let main_root = resolve_main_repo_root(&decoded_dir)?;

    let remote_out = Command::new("git")
        .arg("-C")
        .arg(&main_root)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !remote_out.status.success() {
        return None;
    }
    let remote_url = String::from_utf8_lossy(&remote_out.stdout);
    let slug = parse_github_remote_url(&remote_url)?;
    Some((slug, main_root))
}

/// Builds the remote POSIX shell command that queries `git -C <dir> remote get-url origin`.
pub fn build_remote_git_probe_command(dir: &str) -> String {
    let quoted_dir = shell_single_quote(dir);
    format!(
        "export PATH=\"{REMOTE_HOMEBREW_PATH_PREFIX}:$PATH\"; git -C {quoted_dir} remote get-url origin"
    )
}

/// Builds non-interactive OpenSSH arguments for probing a remote git repository.
///
/// Uses `ControlMaster=no` with the Host's `ControlPath` so the probe reuses an existing warm
/// `ControlPersist` master created by `RemoteTmuxSessionBackend` without ever usurping mastership.
pub fn build_remote_git_probe_ssh_args(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    dir: &str,
) -> Vec<String> {
    let remote_cmd = build_remote_git_probe_command(dir);
    build_ssh_multiplexed_command_args(ssh_alias, remote_host_config, &remote_cmd)
}

/// Classifies the exit status and output of a remote `ssh ... git remote get-url origin` probe.
///
/// Returns `Ok(Some(slug))` for a GitHub remote, `Ok(None)` for a non-git directory or non-GitHub
/// remote (`1..=125` or `128`, safe to negative-cache), and `Err` for shell exec errors (`126`/`127`),
/// signal kills (`>= 129`), or SSH transport failures (`255`) so transient or environment errors
/// never poison the directory cache.
pub fn classify_remote_git_probe_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<Option<RepoSlug>, CoreError> {
    match exit_code {
        Some(0) => Ok(parse_github_remote_url(stdout)),
        Some(1..=POSIX_MAX_COMMAND_EXIT_CODE | GIT_FATAL_EXIT_CODE) => Ok(None),
        _ => {
            let trimmed = stderr.trim();
            let detail = if trimmed.is_empty() {
                match exit_code {
                    Some(code) => format!("remote probe exited with code {code}"),
                    None => "remote probe terminated by signal".to_string(),
                }
            } else {
                trimmed.to_string()
            };
            Err(CoreError::backend("remote git probe", detail))
        }
    }
}

/// Discovers the GitHub `RepoSlug` for a directory on a remote SSH Host over its warm OpenSSH socket.
pub fn discover_remote_git_repo_from_dir(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    dir: &str,
) -> Result<Option<RepoSlug>, CoreError> {
    let Some(decoded_dir) = decode_working_directory_path(dir) else {
        return Ok(None);
    };
    let args = build_remote_git_probe_ssh_args(ssh_alias, remote_host_config, &decoded_dir);
    let output = Command::new("ssh")
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| CoreError::backend("remote git probe", err.to_string()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    classify_remote_git_probe_output(output.status.code(), &stdout, &stderr)
}

/// Resolves the primary repository checkout root for `dir`, normalizing linked worktrees back via `--git-common-dir`.
fn resolve_main_repo_root(dir: &str) -> Option<String> {
    if let Ok(common_out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .stdin(Stdio::null())
        .output()
        && common_out.status.success()
    {
        let common_dir = String::from_utf8_lossy(&common_out.stdout)
            .trim()
            .to_string();
        let common_path = PathBuf::from(&common_dir);
        if common_path.file_name().and_then(|name| name.to_str()) == Some(".git")
            && let Some(parent) = common_path.parent()
            && !parent.as_os_str().is_empty()
        {
            return Some(parent.to_string_lossy().into_owned());
        }
    }

    let toplevel_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !toplevel_out.status.success() {
        return None;
    }
    let toplevel = String::from_utf8_lossy(&toplevel_out.stdout)
        .trim()
        .to_string();
    if toplevel.is_empty() {
        None
    } else {
        Some(toplevel)
    }
}

/// Extracts a concise diagnostic string from a failed subprocess's stderr, stdout, or exit status.
fn stderr_or_status(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("command exited with status {}", output.status)
}
