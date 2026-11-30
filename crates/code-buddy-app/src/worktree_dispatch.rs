use std::fs;
use std::path::Path;
use std::process::Command;

use code_buddy_core::{CoreError, DispatchPlan, Host, HostKind, RepoSlug, parse_github_remote_url};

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
    fs::create_dir_all(&plan.worktree_parent_dir).map_err(|err| {
        CoreError::backend(
            format!("create worktree parent `{}`", plan.worktree_parent_dir),
            err.to_string(),
        )
    })?;

    let git_output = Command::new("git")
        .arg("-C")
        .arg(&plan.repo_root)
        .arg("worktree")
        .arg("add")
        .arg("-b")
        .arg(&plan.branch_name)
        .arg(&plan.worktree_path)
        .output()
        .map_err(|err| CoreError::backend("git worktree add", err.to_string()))?;

    if !git_output.status.success() {
        return Err(CoreError::backend(
            "git worktree add",
            stderr_or_status(&git_output),
        ));
    }

    let setup_script = Path::new(&plan.worktree_path).join(&plan.setup_script_relative_path);
    let mut setup_hook_ran = false;
    if setup_script.is_file() {
        let hook_output = Command::new("sh")
            .arg(&setup_script)
            .current_dir(&plan.worktree_path)
            .output()
            .map_err(|err| CoreError::backend("run .code-buddy/setup.sh", err.to_string()))?;
        if !hook_output.status.success() {
            return Err(CoreError::backend(
                "run .code-buddy/setup.sh",
                stderr_or_status(&hook_output),
            ));
        }
        setup_hook_ran = true;
    }

    Ok(PreparedWorktree {
        worktree_path: plan.worktree_path.clone(),
        setup_hook_ran,
    })
}

fn prepare_remote_worktree(
    plan: &DispatchPlan,
    ssh_alias: &str,
) -> Result<PreparedWorktree, CoreError> {
    let parent_q = shell_single_quote(&plan.worktree_parent_dir);
    let repo_q = shell_single_quote(&plan.repo_root);
    let branch_q = shell_single_quote(&plan.branch_name);
    let wt_q = shell_single_quote(&plan.worktree_path);
    let hook_q = shell_single_quote(&plan.setup_script_relative_path);

    let remote_script = format!(
        "set -e; mkdir -p {parent_q}; git -C {repo_q} worktree add -b {branch_q} {wt_q}; \
         if [ -f {wt_q}/{hook_q} ]; then (cd {wt_q} && sh {hook_q}); printf 'CB_SETUP_HOOK_RAN\\n'; fi"
    );

    let output = Command::new("ssh")
        .arg(ssh_alias)
        .arg(remote_script)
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
        setup_hook_ran: stdout.contains("CB_SETUP_HOOK_RAN"),
    })
}

/// Builds the unmodified native CLI spawn specification for a dispatched worktree Session.
pub fn build_dispatch_spawn_command(
    plan: &DispatchPlan,
    host: &Host,
    login_shell: &str,
) -> DispatchSpawnCommand {
    let agent_cmdline = format_agent_cmdline(&plan.agent_command, &plan.agent_args);

    match &host.kind {
        HostKind::Local => {
            if plan.agent_args.is_empty() {
                DispatchSpawnCommand {
                    program: None,
                    args: Vec::new(),
                    working_directory: Some(plan.worktree_path.clone()),
                }
            } else {
                let shell_q = shell_single_quote(login_shell);
                let script = format!("{agent_cmdline}; exec {shell_q} -l");
                DispatchSpawnCommand {
                    program: Some(login_shell.to_string()),
                    args: vec!["-l".to_string(), "-c".to_string(), script],
                    working_directory: Some(plan.worktree_path.clone()),
                }
            }
        }
        HostKind::RemoteSsh { alias } => {
            let wt_q = shell_single_quote(&plan.worktree_path);
            let inner = if plan.agent_args.is_empty() {
                format!("cd {wt_q} && exec ${{SHELL:-/bin/zsh}} -l")
            } else {
                format!(
                    "cd {wt_q} && ${{SHELL:-/bin/zsh}} -l -c {}",
                    shell_single_quote(&format!("{agent_cmdline}; exec ${{SHELL:-/bin/zsh}} -l"))
                )
            };
            DispatchSpawnCommand {
                program: Some("ssh".to_string()),
                args: vec!["-t".to_string(), alias.clone(), inner],
                working_directory: None,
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

/// Discovers the GitHub `RepoSlug` and checkout root directory for a local working directory.
pub fn discover_git_repo_from_dir(dir: &str) -> Option<(RepoSlug, String)> {
    let toplevel_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !toplevel_out.status.success() {
        return None;
    }
    let toplevel = String::from_utf8_lossy(&toplevel_out.stdout)
        .trim()
        .to_string();
    if toplevel.is_empty() {
        return None;
    }

    let remote_out = Command::new("git")
        .arg("-C")
        .arg(&toplevel)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !remote_out.status.success() {
        return None;
    }
    let remote_url = String::from_utf8_lossy(&remote_out.stdout);
    let slug = parse_github_remote_url(&remote_url)?;
    Some((slug, toplevel))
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
