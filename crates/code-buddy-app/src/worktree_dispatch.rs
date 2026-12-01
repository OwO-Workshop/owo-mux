use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use code_buddy_core::{
    CoreError, DispatchPlan, Host, HostKind, RepoSlug, WORKTREE_SETUP_HOOK_RELATIVE_PATH,
    parse_github_remote_url,
};

/// Stdout marker emitted by the remote SSH worktree helper when `.code-buddy/setup.sh` runs.
const SETUP_HOOK_MARKER: &str = "CB_SETUP_HOOK_RAN";

/// Connection timeout in seconds for non-interactive SSH worktree preparation.
const SSH_CONNECT_TIMEOUT_SECONDS: u32 = 10;

/// Result returned after creating a worktree and optionally executing `.code-buddy/setup.sh`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    pub worktree_path: String,
    pub setup_hook_ran: bool,
}

/// Resolved executable, argument list, and working directory passed to `CockpitRuntime::spawn_session`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSpawnCommand {
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<String>,
}

/// Wraps `input` in POSIX single quotes (`'...'`), escaping embedded single quotes safely.
pub fn shell_single_quote(input: &str) -> String {
    let mut quoted = String::with_capacity(input.len() + 2);
    quoted.push('\'');
    for ch in input.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Normalizes a Session working directory string, decoding OSC 7 `file://<host>/<path>` URIs.
pub fn decode_working_directory_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Some(without_scheme) = trimmed.strip_prefix("file://") else {
        return Some(trimmed.to_string());
    };
    let slash_index = without_scheme.find('/')?;
    let encoded_path = &without_scheme[slash_index..];
    percent_decode_path(encoded_path)
}

fn percent_decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let hex_str = std::str::from_utf8(hex).ok()?;
            let value = u8::from_str_radix(hex_str, 16).ok()?;
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Builds the remote POSIX shell script that validates the repo, creates the worktree, runs
/// `.code-buddy/setup.sh` if present, and rolls back the worktree + branch if the hook fails.
pub fn build_remote_worktree_script(plan: &DispatchPlan) -> String {
    let quoted_parent_dir = shell_single_quote(&plan.worktree_parent_dir);
    let quoted_repo_root = shell_single_quote(&plan.repo_root);
    let quoted_branch_name = shell_single_quote(&plan.branch_name);
    let quoted_worktree_path = shell_single_quote(&plan.worktree_path);
    let quoted_setup_hook = shell_single_quote(WORKTREE_SETUP_HOOK_RELATIVE_PATH);

    format!(
        "set -e; \
         [ -d {quoted_repo_root} ] || {{ printf 'repository not found: %s\\n' {quoted_repo_root} >&2; exit 1; }}; \
         [ ! -e {quoted_worktree_path} ] || {{ printf 'worktree path already exists: %s\\n' {quoted_worktree_path} >&2; exit 1; }}; \
         mkdir -p {quoted_parent_dir}; \
         git -C {quoted_repo_root} worktree add -b {quoted_branch_name} {quoted_worktree_path}; \
         if [ -f {quoted_worktree_path}/{quoted_setup_hook} ]; then \
           if ! (cd {quoted_worktree_path} && if [ -x {quoted_setup_hook} ]; then ./{quoted_setup_hook}; else sh {quoted_setup_hook}; fi); then \
             git -C {quoted_repo_root} worktree remove --force {quoted_worktree_path} >/dev/null 2>&1 || true; \
             git -C {quoted_repo_root} branch -D {quoted_branch_name} >/dev/null 2>&1 || true; \
             exit 1; \
           fi; \
           printf '{SETUP_HOOK_MARKER}\\n'; \
         fi"
    )
}

/// Creates the isolated Git worktree (`../<repo>-wt/issue-<n>` on `cb/<n>-<slug>`) and runs
/// `.code-buddy/setup.sh` if present, targeting either the local Host or a remote SSH Host.
pub fn prepare_worktree_for_host(
    plan: &DispatchPlan,
    host: &Host,
) -> Result<PreparedWorktree, CoreError> {
    match &host.kind {
        HostKind::Local => prepare_local_worktree(plan),
        HostKind::RemoteSsh { alias } => prepare_remote_worktree(plan, alias),
    }
}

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

    let setup_script = Path::new(&plan.worktree_path).join(WORKTREE_SETUP_HOOK_RELATIVE_PATH);
    let mut setup_hook_ran = false;
    if setup_script.is_file() {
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
                    "run .code-buddy/setup.sh",
                    stderr_or_status(&output),
                ));
            }
            Err(err) => {
                rollback_local_worktree(plan);
                return Err(CoreError::backend(
                    "run .code-buddy/setup.sh",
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

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(PreparedWorktree {
        worktree_path: plan.worktree_path.clone(),
        setup_hook_ran: stdout.contains(SETUP_HOOK_MARKER),
    })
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
    let agent_cmdline = format_agent_cmdline(&plan.agent_command, &plan.agent_args);
    let path_bootstrap = "export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:$PATH\"";

    match &host.kind {
        HostKind::Local => {
            if plan.agent_args.is_empty() {
                let default_shell_name = Path::new(login_shell)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(login_shell);
                if plan.agent_command == default_shell_name || plan.agent_command == login_shell {
                    DispatchSpawnCommand {
                        program: None,
                        args: Vec::new(),
                        working_directory: Some(plan.worktree_path.clone()),
                    }
                } else {
                    DispatchSpawnCommand {
                        program: Some(plan.agent_command.clone()),
                        args: vec!["-l".to_string()],
                        working_directory: Some(plan.worktree_path.clone()),
                    }
                }
            } else {
                let quoted_login_shell = shell_single_quote(login_shell);
                let script =
                    format!("{path_bootstrap}; {agent_cmdline}; exec {quoted_login_shell} -l");
                DispatchSpawnCommand {
                    program: Some(login_shell.to_string()),
                    args: vec!["-l".to_string(), "-c".to_string(), script],
                    working_directory: Some(plan.worktree_path.clone()),
                }
            }
        }
        HostKind::RemoteSsh { .. } => {
            if plan.agent_args.is_empty() {
                if plan.agent_command == "zsh" {
                    DispatchSpawnCommand {
                        program: None,
                        args: Vec::new(),
                        working_directory: Some(plan.worktree_path.clone()),
                    }
                } else {
                    DispatchSpawnCommand {
                        program: Some(plan.agent_command.clone()),
                        args: vec!["-l".to_string()],
                        working_directory: Some(plan.worktree_path.clone()),
                    }
                }
            } else {
                let script =
                    format!("{path_bootstrap}; {agent_cmdline}; exec ${{SHELL:-/bin/zsh}} -l");
                DispatchSpawnCommand {
                    program: Some("/bin/zsh".to_string()),
                    args: vec!["-l".to_string(), "-c".to_string(), script],
                    working_directory: Some(plan.worktree_path.clone()),
                }
            }
        }
    }
}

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
