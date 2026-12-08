use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use crate::agent_detect::INTERACTIVE_SHELL_COMMANDS;
use crate::agent_shim::{insert_status_line_into_settings, status_line_settings_value};
use crate::error::CoreError;
use crate::input::shell_single_quote;
use crate::json::{JsonValue, parse_json};
use crate::tickets::{
    array_brackets_balanced, parse_toml_key, parse_toml_string, parse_toml_string_array,
    split_toml_key_value, strip_toml_comment,
};

/// Neutral fallback agent profile identifier used when no `[dispatch].default_agent` is set
/// and no built-in coding agent CLI is installed on `PATH` (`PROG-051`).
pub const DEFAULT_AGENT_FALLBACK: &str = "zsh";

/// Prompt substitution token expanded inside `AgentProfile::prompt_args` (`PROG-051`).
pub const PROMPT_PLACEHOLDER: &str = "{prompt}";

/// Universal parent-terminal environment variables scrubbed from every spawned local PTY
/// and isolated local `tmux` server regardless of configured agent profiles (`PROG-051`).
pub const BASE_SCRUBBED_PARENT_ENV_VARS: [&str; 4] = [
    "TMUX",
    "TMUX_PANE",
    "TERM_PROGRAM_VERSION",
    "ITERM_SESSION_ID",
];

/// Deterministic ordering of the 10 built-in declarative agent profiles shipped by `AgentRegistry`.
pub const BUILTIN_AGENT_IDS: [&str; 10] = [
    "agy", "claude", "codex", "grok", "kimi", "opencode", "goose", "crush", "aider", "zsh",
];

/// Inline `GROK_CONFIG` JSON overlay enabling Grok Build's built-in status line when unset (`#486`).
pub const GROK_STATUS_LINE_CONFIG_OVERLAY: &str =
    r#"{"ui":{"status_line":{"type":"builtin","items":["cwd","model","context"]}}}"#;

/// Maximum character length of an `[agents.<id>]` identifier (64 bytes fits concise profile names
/// and UI launcher pills cleanly while rejecting oversized untrusted keys, `PROG-051`).
const MAX_AGENT_ID_LEN: usize = 64;

/// Maximum byte length of an agent `command` string (512 bytes covers deeply nested macOS binary
/// paths while bounding untrusted config and IPC input, `PROG-051`).
const MAX_AGENT_COMMAND_BYTES: usize = 512;

/// Claude Code subcommands that take no session flags; a launch starting with one is never bound to a session id.
const CLAUDE_SUBCOMMANDS: [&str; 8] = [
    "mcp",
    "config",
    "doctor",
    "update",
    "install",
    "plugin",
    "setup-token",
    "migrate-installer",
];

/// Claude Code lifecycle hook events injected via `--settings` to drive Layer-1 session state,
/// exact `active_subagents`, and live `session_id` tracking across `/clear` and `/resume` (`#484`).
pub const CLAUDE_LIFECYCLE_HOOK_EVENTS: [&str; 8] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "SubagentStart",
    "SubagentStop",
    "Notification",
    "Stop",
];

/// Process-wide immutable built-in `AgentRegistry` avoiding per-call allocations on hot helpers.
static BUILTIN_AGENT_REGISTRY: LazyLock<AgentRegistry> = LazyLock::new(AgentRegistry::builtin);

/// Declarative coding-agent dispatch, env-scrub, and footer telemetry profile from `[agents.<id>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfile {
    /// Canonical lowercase profile identifier (e.g., `"claude"`, `"codex"`, `"mybot"`).
    pub id: String,
    /// Executable name or path launched for this profile (validated via `is_valid_agent_command`).
    pub command: String,
    /// Ordered CLI argument template passed when launching with an initial prompt (`{prompt}` is substituted).
    pub prompt_args: Vec<String>,
    /// Optional opt-in CLI flag prepended when `dangerously_skip_permissions` is enabled (`None` by default).
    pub skip_permissions_flag: Option<String>,
    /// Per-agent parent environment variable names unset before spawning child sessions.
    pub scrub_env: Vec<String>,
    /// Extra lowercased footer statusline keywords recognized by `telemetry.rs`.
    pub telemetry_keywords: Vec<String>,
    /// Built-in hook injecting the shared harness statusline at launch (`None` for custom profiles).
    pub status_line: Option<StatusLineHook>,
    /// Built-in flag binding a launch to a caller-chosen session id (`--session-id` for `claude`; `None` otherwise).
    pub session_id_flag: Option<String>,
}

/// How a harness takes an injected `statusLine.command` and where its own settings may already declare one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLineHook {
    /// CLI flag taking an inline JSON settings object merged over the user's settings (e.g. `--settings`).
    pub settings_flag: String,
    /// Settings files relative to `$HOME` that may declare a `statusLine`.
    pub user_settings_files: Vec<String>,
    /// Settings files relative to the session working directory that may declare a `statusLine`.
    pub project_settings_files: Vec<String>,
    /// Leading subcommands (e.g. `mcp`) that take no settings flag, so wrapped launches pass them through untouched.
    pub passthrough_subcommands: Vec<String>,
}

impl StatusLineHook {
    /// Returns `true` when `args` start with a passthrough subcommand or already supply `settings_flag`.
    fn is_blocked_by_args(&self, args: &[String]) -> bool {
        let flag_with_value = format!("{}=", self.settings_flag);
        let passthrough = args
            .first()
            .is_some_and(|first| self.passthrough_subcommands.contains(first));
        passthrough
            || args
                .iter()
                .any(|arg| arg == &self.settings_flag || arg.starts_with(&flag_with_value))
    }

    /// Returns `true` when any user or project settings file already declares a `statusLine` or cannot be read/parsed.
    fn has_declared_or_unknown_status_line(
        &self,
        home: &Path,
        cwd: Option<&Path>,
        read_settings: impl Fn(&Path) -> io::Result<String>,
    ) -> bool {
        let user_files = self.user_settings_files.iter().map(|rel| home.join(rel));
        let project_files = cwd.into_iter().flat_map(|dir| {
            self.project_settings_files
                .iter()
                .map(move |rel| dir.join(rel))
        });
        user_files
            .chain(project_files)
            .any(|path| match read_settings(&path) {
                Ok(raw) => settings_json_declares_status_line(&raw) != Some(false),
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(_) => true,
            })
    }
}

/// Returns whether a settings JSON document declares a non-empty `statusLine.command`; `None` when it is not a JSON object.
fn settings_json_declares_status_line(raw: &str) -> Option<bool> {
    let parsed = parse_json(raw).ok()?;
    parsed.as_object()?;
    Some(
        parsed
            .get("statusLine")
            .and_then(|line| line.get("command"))
            .and_then(JsonValue::as_str)
            .is_some_and(|command| !command.trim().is_empty()),
    )
}

impl AgentProfile {
    /// Expands `self.prompt_args` with `initial_prompt` substituted for every `{prompt}` token,
    /// returning an explicit argv vector with zero shell interpolation.
    pub fn build_prompt_args(&self, initial_prompt: &str) -> Vec<String> {
        self.prompt_args
            .iter()
            .map(|template| template.replace(PROMPT_PLACEHOLDER, initial_prompt))
            .collect()
    }
}

/// Validated registry of built-in and user-configured `[agents.<id>]` dispatch profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRegistry {
    /// Ordered list of validated profiles: the 10 built-ins in canonical order followed by sorted custom profiles.
    profiles: Vec<AgentProfile>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl AgentRegistry {
    /// Returns the registry seeded with all 10 validated built-in agent profiles
    /// (`agy`, `claude`, `codex`, `grok`, `kimi`, `opencode`, `goose`, `crush`, `aider`, `zsh`).
    pub fn builtin() -> Self {
        Self {
            profiles: builtin_agent_profiles(),
        }
    }

    /// Returns a shared static reference to the built-in `AgentRegistry` without allocating.
    pub fn builtin_ref() -> &'static Self {
        &BUILTIN_AGENT_REGISTRY
    }

    /// Parses and validates `[agents.<id>]` tables from `toml_source`, merging user overrides
    /// and custom profiles over the 8 built-in defaults (`PROG-075`).
    ///
    /// Foreign tables (`[tickets]`, `[dispatch]`, `[repos]`, `[hosts.*]`, `[[hosts]]`, `[local]`, `[mcp]`)
    /// are skipped cleanly. Unknown keys, duplicate keys/sections, invalid IDs/commands/env vars,
    /// control characters, or custom profiles missing `command` fail loudly with line numbers.
    pub fn parse_toml(toml_source: &str) -> Result<Self, CoreError> {
        let mut drafts: BTreeMap<String, AgentProfileDraft> = BTreeMap::new();
        let mut active_agent_id: Option<String> = None;
        let lines: Vec<&str> = toml_source.lines().collect();
        let mut line_index: usize = 0;

        while line_index < lines.len() {
            let line_number = line_index + 1;
            let stripped = strip_toml_comment(lines[line_index]).trim();
            if stripped.is_empty() {
                line_index += 1;
                continue;
            }

            if let Some(after_open) = stripped.strip_prefix('[') {
                if active_agent_id.is_none() && stripped.ends_with(',') {
                    line_index += 1;
                    continue;
                }
                if let Some(after_double) = after_open.strip_prefix('[') {
                    let Some(array_inner) = after_double.strip_suffix("]]") else {
                        return Err(CoreError::InvalidConfig {
                            key: format!("line {line_number}"),
                            message: format!("unclosed array table header at line {line_number}"),
                        });
                    };
                    let trimmed = array_inner.trim();
                    if is_agents_table_prefix(trimmed) {
                        return Err(CoreError::InvalidConfig {
                            key: format!("line {line_number}"),
                            message: format!(
                                "`[[{trimmed}]]` is not valid; use `[agents.<id>]` table syntax at line {line_number}"
                            ),
                        });
                    }
                    active_agent_id = None;
                    line_index += 1;
                    continue;
                }

                let Some(section_name) = after_open.strip_suffix(']') else {
                    return Err(CoreError::InvalidConfig {
                        key: format!("line {line_number}"),
                        message: format!("unclosed table header at line {line_number}"),
                    });
                };
                let trimmed_section = section_name.trim();
                if trimmed_section.is_empty() {
                    return Err(CoreError::InvalidConfig {
                        key: format!("line {line_number}"),
                        message: format!("empty table header at line {line_number}"),
                    });
                }

                if let Some(parsed_id) = parse_agents_section_header(trimmed_section, line_number)?
                {
                    if drafts.contains_key(&parsed_id) {
                        return Err(CoreError::InvalidConfig {
                            key: format!("agents.{parsed_id}"),
                            message: format!(
                                "duplicate `[agents.{parsed_id}]` section at line {line_number}"
                            ),
                        });
                    }
                    drafts.insert(parsed_id.clone(), AgentProfileDraft::new(line_number));
                    active_agent_id = Some(parsed_id);
                } else {
                    active_agent_id = None;
                }
                line_index += 1;
                continue;
            }

            let Some(ref agent_id) = active_agent_id else {
                line_index += 1;
                continue;
            };

            let Some((raw_key, raw_value_first_line)) = split_toml_key_value(stripped) else {
                return Err(CoreError::InvalidConfig {
                    key: format!("agents.{agent_id}"),
                    message: format!("expected `key = value` entry at line {line_number}"),
                });
            };

            let key = parse_toml_key(raw_key, line_number)?;
            let mut combined_value = raw_value_first_line.trim().to_string();

            if combined_value.starts_with('[') && !array_brackets_balanced(&combined_value) {
                while !array_brackets_balanced(&combined_value) {
                    line_index += 1;
                    if line_index >= lines.len() {
                        return Err(CoreError::InvalidConfig {
                            key: format!("agents.{agent_id}.{key}"),
                            message: format!("unterminated array starting at line {line_number}"),
                        });
                    }
                    let continuation = strip_toml_comment(lines[line_index]).trim();
                    if !continuation.is_empty() {
                        combined_value.push(' ');
                        combined_value.push_str(continuation);
                    }
                }
            }

            if let Some(draft) = drafts.get_mut(agent_id) {
                draft.apply_field(agent_id, &key, &combined_value, line_number)?;
            }
            line_index += 1;
        }

        let mut profiles = builtin_agent_profiles();
        for profile in &mut profiles {
            if let Some(draft) = drafts.remove(&profile.id) {
                draft.apply_override_to(profile);
            }
        }
        for (id, draft) in drafts {
            profiles.push(draft.finish_custom(id)?);
        }

        Ok(Self { profiles })
    }

    /// Returns all registered profiles in deterministic order (built-ins first, then sorted custom profiles).
    pub fn profiles(&self) -> &[AgentProfile] {
        &self.profiles
    }

    /// Looks up a profile by its canonical identifier (ASCII case-insensitive).
    pub fn get(&self, id: &str) -> Option<&AgentProfile> {
        let trimmed = id.trim();
        self.profiles
            .iter()
            .find(|profile| profile.id.eq_ignore_ascii_case(trimmed))
    }

    /// Returns `true` when `id` is a user-defined custom profile not in `BUILTIN_AGENT_IDS`.
    pub fn is_custom(&self, id: &str) -> bool {
        let trimmed = id.trim();
        self.get(trimmed).is_some()
            && !BUILTIN_AGENT_IDS
                .iter()
                .any(|builtin_id| builtin_id.eq_ignore_ascii_case(trimmed))
    }

    /// Resolves `agent_id_or_cmd` first by profile ID, then by executable basename matching a profile command.
    pub fn resolve_profile(&self, agent_id_or_cmd: &str) -> Option<&AgentProfile> {
        let trimmed = agent_id_or_cmd.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(by_id) = self.get(trimmed) {
            return Some(by_id);
        }
        let binary_name = extract_command_basename(trimmed);
        self.profiles.iter().find(|profile| {
            extract_command_basename(&profile.command).eq_ignore_ascii_case(binary_name)
        })
    }

    /// Resolves the executable command to launch for `agent_id_or_cmd`.
    ///
    /// When `agent_id_or_cmd` matches a profile ID (e.g., `"mybot"`), returns that profile's configured
    /// `command`. When the caller supplied an explicit path or ad-hoc binary (e.g., `"/opt/homebrew/bin/claude"`),
    /// preserves the caller's command string verbatim.
    pub fn resolve_command(&self, agent_id_or_cmd: &str) -> String {
        let trimmed = agent_id_or_cmd.trim();
        if let Some(by_id) = self.get(trimmed) {
            by_id.command.clone()
        } else {
            trimmed.to_string()
        }
    }

    /// Returns the opt-in skip-permissions CLI flag configured for `agent_id_or_cmd`, if any.
    pub fn skip_permissions_flag(&self, agent_id_or_cmd: &str) -> Option<&str> {
        self.resolve_profile(agent_id_or_cmd)?
            .skip_permissions_flag
            .as_deref()
    }

    /// Prepends the profile's opt-in skip-permissions flag onto `args` when `dangerously_skip_permissions`
    /// is enabled, leaving `args` unchanged when disabled, unconfigured, or already present (`RULE-027`).
    pub fn apply_skip_permissions_flag(
        &self,
        agent_id_or_cmd: &str,
        mut args: Vec<String>,
        dangerously_skip_permissions: bool,
    ) -> Vec<String> {
        if !dangerously_skip_permissions {
            return args;
        }
        let Some(flag) = self.skip_permissions_flag(agent_id_or_cmd) else {
            return args;
        };
        if !args.iter().any(|existing| existing == flag) {
            args.insert(0, flag.to_string());
        }
        args
    }

    /// Prepends `<settings_flag> {"statusLine":…}` pointing at `script` when `agent_id_or_cmd` resolves to a
    /// built-in profile with a `StatusLineHook`, `args` lack that flag and start with no passthrough subcommand
    /// (`mcp`, `config`, …), and no user or project settings file declares a `statusLine`. `NotFound` files count
    /// as empty; any other read or parse failure skips the injection so a user's own statusline is never
    /// overridden (the flag's settings win over theirs).
    pub fn apply_status_line_settings(
        &self,
        agent_id_or_cmd: &str,
        mut args: Vec<String>,
        script: &Path,
        home: &Path,
        cwd: Option<&Path>,
        read_settings: impl Fn(&Path) -> io::Result<String>,
    ) -> Vec<String> {
        let Some(status_line) = status_line_settings_value(script) else {
            return args;
        };
        let Some(hook) = self.status_line_hook(agent_id_or_cmd) else {
            return args;
        };
        if hook.is_blocked_by_args(&args)
            || hook.has_declared_or_unknown_status_line(home, cwd, read_settings)
        {
            return args;
        }
        let settings = JsonValue::Object(BTreeMap::from([("statusLine".to_string(), status_line)]));
        args.splice(
            0..0,
            [hook.settings_flag.clone(), settings.to_json_string()],
        );
        args
    }

    /// Prepends a single `--settings` JSON object for Claude Code injecting lightweight lifecycle hooks
    /// (`CLAUDE_LIFECYCLE_HOOK_EVENTS`) pointing at `owo_mux_exe claude-hook <event>`, and also adding
    /// `statusLine` (`owo_mux_exe claude-statusline`) when no user or project settings file already declares one.
    ///
    /// Skipped when `agent_id_or_cmd` does not resolve to `claude`, when `args` already include `--settings`,
    /// or when `args` start with a passthrough subcommand (`mcp`, `config`, …). Non-`claude` profiles fall back
    /// to `apply_status_line_settings` when `fallback_status_line_script` is provided.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_claude_telemetry_settings(
        &self,
        agent_id_or_cmd: &str,
        mut args: Vec<String>,
        owo_mux_exe: &Path,
        fallback_status_line_script: Option<&Path>,
        home: &Path,
        cwd: Option<&Path>,
        read_settings: impl Fn(&Path) -> io::Result<String>,
    ) -> Vec<String> {
        let Some(profile) = self.resolve_profile(agent_id_or_cmd) else {
            return args;
        };
        if profile.id != "claude" {
            return match fallback_status_line_script {
                Some(script) => self.apply_status_line_settings(
                    agent_id_or_cmd,
                    args,
                    script,
                    home,
                    cwd,
                    read_settings,
                ),
                None => args,
            };
        }
        let Some(hook) = profile.status_line.as_ref() else {
            return args;
        };
        let Some(exe_str) = owo_mux_exe.to_str().filter(|s| !s.is_empty()) else {
            return args;
        };
        if hook.is_blocked_by_args(&args) {
            return args;
        }
        let declared_or_unknown =
            hook.has_declared_or_unknown_status_line(home, cwd, read_settings);

        let quoted_exe = shell_single_quote(exe_str);
        let mut settings_map = BTreeMap::new();
        if !declared_or_unknown {
            settings_map.insert(
                "statusLine".to_string(),
                JsonValue::Object(BTreeMap::from([
                    ("type".to_string(), JsonValue::String("command".to_string())),
                    (
                        "command".to_string(),
                        JsonValue::String(format!("{quoted_exe} claude-statusline")),
                    ),
                ])),
            );
        }
        let mut hooks_map = BTreeMap::new();
        for event in CLAUDE_LIFECYCLE_HOOK_EVENTS {
            let hook_cmd = JsonValue::Object(BTreeMap::from([
                ("type".to_string(), JsonValue::String("command".to_string())),
                (
                    "command".to_string(),
                    JsonValue::String(format!("{quoted_exe} claude-hook {event}")),
                ),
            ]));
            let matcher_entry = JsonValue::Object(BTreeMap::from([(
                "hooks".to_string(),
                JsonValue::Array(vec![hook_cmd]),
            )]));
            hooks_map.insert(event.to_string(), JsonValue::Array(vec![matcher_entry]));
        }
        settings_map.insert("hooks".to_string(), JsonValue::Object(hooks_map));

        let settings = JsonValue::Object(settings_map);
        args.splice(
            0..0,
            [hook.settings_flag.clone(), settings.to_json_string()],
        );
        args
    }

    /// Returns the user settings file a one-click "Enable OwO status line" would edit for `agent_id_or_cmd`, or
    /// `None` when it already holds a `statusLine` key or can't take one (unreadable, not a JSON object) (`#371`).
    pub fn status_line_enable_target(
        &self,
        agent_id_or_cmd: &str,
        home: &Path,
        read_settings: impl Fn(&Path) -> io::Result<String>,
    ) -> Option<PathBuf> {
        let path = home.join(
            self.status_line_hook(agent_id_or_cmd)?
                .user_settings_files
                .first()?,
        );
        let raw = match read_settings(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(_) => return None,
        };
        matches!(
            insert_status_line_into_settings(&raw, Path::new("statusline.py")),
            Ok(Some(_))
        )
        .then_some(path)
    }

    fn status_line_hook(&self, agent_id_or_cmd: &str) -> Option<&StatusLineHook> {
        self.resolve_profile(agent_id_or_cmd)?.status_line.as_ref()
    }

    /// Prepends `<session_id_flag> <session_id>` when `agent_id_or_cmd` resolves to a built-in profile with a
    /// `session_id_flag`, so the status bar can read that pane's own transcript. Skipped when `args` already pick
    /// a session (the flag itself, `--resume`/`-r`, `--continue`/`-c`, `--from-pr`, `--teleport`), which Claude
    /// rejects alongside it, or start with a subcommand such as `mcp` or `update`.
    pub fn apply_session_id_flag(
        &self,
        agent_id_or_cmd: &str,
        mut args: Vec<String>,
        session_id: &str,
    ) -> Vec<String> {
        let Some(flag) = self
            .resolve_profile(agent_id_or_cmd)
            .and_then(|profile| profile.session_id_flag.as_deref())
        else {
            return args;
        };
        let picks_session = args.iter().any(|arg| {
            [
                flag,
                "--resume",
                "-r",
                "--continue",
                "-c",
                "--from-pr",
                "--teleport",
            ]
            .iter()
            .any(|taken| arg == taken || arg.starts_with(&format!("{taken}=")))
        });
        let subcommand = args
            .first()
            .is_some_and(|first| CLAUDE_SUBCOMMANDS.contains(&first.as_str()));
        if !picks_session && !subcommand {
            args.splice(0..0, [flag.to_string(), session_id.to_string()]);
        }
        args
    }

    /// Builds unmodified native CLI arguments for launching `agent_id_or_cmd` seeded with `initial_prompt`.
    pub fn build_invocation(&self, agent_id_or_cmd: &str, initial_prompt: &str) -> Vec<String> {
        self.build_invocation_with_options(agent_id_or_cmd, initial_prompt, false)
    }

    /// Builds native CLI arguments for launching `agent_id_or_cmd` seeded with `initial_prompt`,
    /// optionally prepending the profile's skip-permissions flag when `dangerously_skip_permissions` is `true`.
    pub fn build_invocation_with_options(
        &self,
        agent_id_or_cmd: &str,
        initial_prompt: &str,
        dangerously_skip_permissions: bool,
    ) -> Vec<String> {
        let base_args = if let Some(profile) = self.resolve_profile(agent_id_or_cmd) {
            profile.build_prompt_args(initial_prompt)
        } else {
            let binary_name = extract_command_basename(agent_id_or_cmd);
            if INTERACTIVE_SHELL_COMMANDS
                .iter()
                .any(|shell| shell.eq_ignore_ascii_case(binary_name))
            {
                Vec::new()
            } else {
                vec![initial_prompt.to_string()]
            }
        };
        self.apply_skip_permissions_flag(agent_id_or_cmd, base_args, dangerously_skip_permissions)
    }

    /// Returns the deduplicated union of `BASE_SCRUBBED_PARENT_ENV_VARS` and every profile's `scrub_env` entries.
    pub fn all_scrub_env_vars(&self) -> Vec<String> {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut vars = Vec::new();
        for base in BASE_SCRUBBED_PARENT_ENV_VARS {
            if seen.insert(base) {
                vars.push(base.to_string());
            }
        }
        for profile in &self.profiles {
            for env_var in &profile.scrub_env {
                if seen.insert(env_var.as_str()) {
                    vars.push(env_var.clone());
                }
            }
        }
        vars
    }

    /// Returns the deduplicated list of lowercased footer telemetry keywords across all profiles.
    pub fn all_telemetry_keywords(&self) -> Vec<String> {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut keywords = Vec::new();
        for profile in &self.profiles {
            for keyword in &profile.telemetry_keywords {
                if seen.insert(keyword.as_str()) {
                    keywords.push(keyword.clone());
                }
            }
        }
        keywords
    }
}

/// Resolves the default dispatch agent purely from optional `[dispatch].default_agent` config
/// and the list of agent executables discovered on `PATH`.
///
/// Picks `configured` when non-empty; otherwise picks the first installed built-in coding agent
/// in canonical order (`agy`, `claude`, `codex`, `grok`, `opencode`, `goose`, `crush`, `aider`);
/// falls back to `DEFAULT_AGENT_FALLBACK` (`"zsh"`).
pub fn resolve_default_agent(configured: Option<&str>, installed_on_path: &[&str]) -> String {
    if let Some(explicit) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        return explicit.to_string();
    }
    for builtin_id in BUILTIN_AGENT_IDS {
        if builtin_id == DEFAULT_AGENT_FALLBACK {
            continue;
        }
        let installed = installed_on_path
            .iter()
            .any(|candidate| extract_command_basename(candidate).eq_ignore_ascii_case(builtin_id));
        if installed {
            return builtin_id.to_string();
        }
    }
    DEFAULT_AGENT_FALLBACK.to_string()
}

/// Returns `true` for a single non-empty executable name or path free of whitespace, ASCII control bytes,
/// leading `'-'` option injection, and `..` path traversal components (`RULE-027`, `policies/security.md` §5).
pub fn is_valid_agent_command(command: &str) -> bool {
    !command.is_empty()
        && command.len() <= MAX_AGENT_COMMAND_BYTES
        && !command.starts_with('-')
        && command
            .bytes()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
        && !Path::new(command)
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

/// Returns `true` for a valid `[agents.<id>]` identifier (`[A-Za-z0-9._-]`, non-empty, not starting with `'-'`, not `.`/`..`).
pub fn is_valid_agent_id(id: &str) -> bool {
    if id.is_empty()
        || id.len() > MAX_AGENT_ID_LEN
        || id == "."
        || id == ".."
        || id.starts_with('-')
    {
        return false;
    }
    id.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Returns `true` for a valid POSIX environment variable name (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_env_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Returns `true` for a prompt argument template free of ASCII control bytes (including NUL, CR, LF).
fn is_valid_prompt_arg(arg: &str) -> bool {
    !arg.bytes().any(|byte| byte.is_ascii_control())
}

/// Returns `true` for a single skip-permissions CLI flag token free of whitespace and ASCII control bytes.
fn is_valid_skip_permissions_flag(flag: &str) -> bool {
    !flag.is_empty()
        && flag
            .bytes()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
}

/// Extracts the trailing executable file name from `command` without heap allocation (`RULE-027`).
fn extract_command_basename(command: &str) -> &str {
    let trimmed = command.trim();
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(trimmed)
}

/// Splits the leading `agents` table prefix (unquoted or quoted, allowing TOML whitespace around `.`),
/// returning `Some(Some(remainder))` for `agents.<rest>`, `Some(None)` for bare `agents`, or `None` for foreign tables.
fn strip_agents_table_prefix(section: &str) -> Option<Option<&str>> {
    let trimmed = section.trim();
    for prefix in ["agents", "\"agents\"", "'agents'"] {
        if let Some(after_prefix) = trimmed.strip_prefix(prefix) {
            let after_ws = after_prefix.trim_start();
            if after_ws.is_empty() {
                return Some(None);
            }
            if let Some(after_dot) = after_ws.strip_prefix('.') {
                return Some(Some(after_dot.trim()));
            }
        }
    }
    None
}

/// Returns `true` when `section` names `agents` or a child `agents.*` table (including quoted or whitespace-padded TOML keys).
fn is_agents_table_prefix(section: &str) -> bool {
    strip_agents_table_prefix(section).is_some()
}

/// Parses an `[agents.<id>]` table header into its normalized lowercase agent ID.
///
/// Returns `Ok(None)` for unrelated foreign sections (`[tickets]`, `[hosts.*]`, etc.) and
/// `Err(CoreError::InvalidConfig)` with line numbers for malformed `[agents]` / `[agents.<bad>]` headers.
fn parse_agents_section_header(
    trimmed_section: &str,
    line_number: usize,
) -> Result<Option<String>, CoreError> {
    let Some(rest) = strip_agents_table_prefix(trimmed_section) else {
        return Ok(None);
    };
    let Some(trimmed_id) = rest else {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: format!(
                "`[agents]` requires a profile id (`[agents.<id>]`) at line {line_number}"
            ),
        });
    };
    if trimmed_id.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: format!("empty agent profile id in `[agents.]` at line {line_number}"),
        });
    }
    let parsed_id = if trimmed_id.starts_with('"') || trimmed_id.starts_with('\'') {
        parse_toml_string(trimmed_id, &format!("line {line_number}"), line_number)?
    } else {
        if trimmed_id.contains('.') {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: format!(
                    "nested sub-table `[agents.{trimmed_id}]` is not supported at line {line_number}"
                ),
            });
        }
        trimmed_id.to_string()
    };
    if !is_valid_agent_id(&parsed_id) {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: format!(
                "invalid agent profile id `{parsed_id}` at line {line_number} (expected [A-Za-z0-9._-] not starting with `-`)"
            ),
        });
    }
    Ok(Some(parsed_id.to_ascii_lowercase()))
}

/// Mutable draft accumulating parsed keys for one `[agents.<id>]` table prior to validation and merging.
#[derive(Debug)]
struct AgentProfileDraft {
    /// 1-based line number of the `[agents.<id>]` table header for missing-field diagnostics.
    header_line: usize,
    /// Keys already seen inside this table to reject duplicates loudly (`PROG-075`).
    seen_keys: HashSet<String>,
    /// Optional validated `command` executable name or path.
    command: Option<String>,
    /// Optional validated `prompt_args` template list.
    prompt_args: Option<Vec<String>>,
    /// Optional explicit override for `skip_permissions_flag` (`Some(None)` explicitly disables an inherited flag).
    skip_permissions_flag: Option<Option<String>>,
    /// Optional validated, deduplicated `scrub_env` list.
    scrub_env: Option<Vec<String>>,
    /// Optional validated, lowercased, deduplicated `telemetry_keywords` list.
    telemetry_keywords: Option<Vec<String>>,
}

impl AgentProfileDraft {
    /// Creates an empty draft recorded at `header_line`.
    fn new(header_line: usize) -> Self {
        Self {
            header_line,
            seen_keys: HashSet::new(),
            command: None,
            prompt_args: None,
            skip_permissions_flag: None,
            scrub_env: None,
            telemetry_keywords: None,
        }
    }

    /// Validates and records one `key = value` entry for `[agents.<agent_id>]`, failing loudly with line numbers (`PROG-075`).
    fn apply_field(
        &mut self,
        agent_id: &str,
        key: &str,
        raw_value: &str,
        line_number: usize,
    ) -> Result<(), CoreError> {
        let qualified_key = format!("agents.{agent_id}.{key}");
        if !self.seen_keys.insert(key.to_string()) {
            return Err(CoreError::InvalidConfig {
                key: qualified_key,
                message: format!("duplicate key at line {line_number}"),
            });
        }

        match key {
            "command" => {
                let raw_cmd = parse_toml_string(raw_value, &qualified_key, line_number)?;
                if raw_cmd.bytes().any(|byte| byte.is_ascii_control())
                    || !is_valid_agent_command(raw_cmd.trim())
                {
                    return Err(CoreError::InvalidConfig {
                        key: qualified_key,
                        message: format!(
                            "command `{raw_cmd}` must be a non-empty executable name or path without whitespace, control characters, `..`, or leading `-` (line {line_number})"
                        ),
                    });
                }
                self.command = Some(raw_cmd.trim().to_string());
            }
            "prompt_args" => {
                let raw_args = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
                for arg in &raw_args {
                    if !is_valid_prompt_arg(arg) {
                        return Err(CoreError::InvalidConfig {
                            key: qualified_key,
                            message: format!(
                                "prompt_args entry cannot contain ASCII control characters (line {line_number})"
                            ),
                        });
                    }
                }
                self.prompt_args = Some(raw_args);
            }
            "skip_permissions_flag" => {
                let raw_flag = parse_toml_string(raw_value, &qualified_key, line_number)?;
                if raw_flag.bytes().any(|byte| byte.is_ascii_control()) {
                    return Err(CoreError::InvalidConfig {
                        key: qualified_key,
                        message: format!(
                            "skip_permissions_flag cannot contain ASCII control characters (line {line_number})"
                        ),
                    });
                }
                let trimmed = raw_flag.trim();
                if trimmed.is_empty() {
                    self.skip_permissions_flag = Some(None);
                } else if is_valid_skip_permissions_flag(trimmed) {
                    self.skip_permissions_flag = Some(Some(trimmed.to_string()));
                } else {
                    return Err(CoreError::InvalidConfig {
                        key: qualified_key,
                        message: format!(
                            "skip_permissions_flag `{trimmed}` cannot contain whitespace or control characters (line {line_number})"
                        ),
                    });
                }
            }
            "scrub_env" => {
                let raw_vars = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
                let mut deduped = Vec::with_capacity(raw_vars.len());
                for var in raw_vars {
                    if var.bytes().any(|byte| byte.is_ascii_control()) {
                        return Err(CoreError::InvalidConfig {
                            key: qualified_key,
                            message: format!(
                                "scrub_env entry cannot contain ASCII control characters (line {line_number})"
                            ),
                        });
                    }
                    let trimmed = var.trim();
                    if !is_valid_env_var_name(trimmed) {
                        return Err(CoreError::InvalidConfig {
                            key: qualified_key,
                            message: format!(
                                "invalid environment variable name `{trimmed}` in scrub_env (line {line_number})"
                            ),
                        });
                    }
                    if !deduped.iter().any(|existing| existing == trimmed) {
                        deduped.push(trimmed.to_string());
                    }
                }
                self.scrub_env = Some(deduped);
            }
            "telemetry_keywords" => {
                let raw_keywords = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
                let mut deduped = Vec::with_capacity(raw_keywords.len());
                for keyword in raw_keywords {
                    if keyword.bytes().any(|byte| byte.is_ascii_control()) {
                        return Err(CoreError::InvalidConfig {
                            key: qualified_key,
                            message: format!(
                                "telemetry_keywords entries cannot contain ASCII control characters (line {line_number})"
                            ),
                        });
                    }
                    let trimmed = keyword.trim();
                    if trimmed.is_empty() {
                        return Err(CoreError::InvalidConfig {
                            key: qualified_key,
                            message: format!(
                                "telemetry_keywords entries must be non-empty (line {line_number})"
                            ),
                        });
                    }
                    let lowered = trimmed.to_ascii_lowercase();
                    if !deduped.contains(&lowered) {
                        deduped.push(lowered);
                    }
                }
                self.telemetry_keywords = Some(deduped);
            }
            _ => {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!("unknown config key at line {line_number}"),
                });
            }
        }
        Ok(())
    }

    /// Merges explicitly provided fields onto an existing built-in `AgentProfile`, preserving omitted defaults.
    /// A replaced `command` also clears the built-in `--settings` status line and session-id flag, which a wrapper script may not accept.
    fn apply_override_to(self, target: &mut AgentProfile) {
        if let Some(command) = self.command {
            target.command = command;
            target.status_line = None;
            target.session_id_flag = None;
        }
        if let Some(prompt_args) = self.prompt_args {
            target.prompt_args = prompt_args;
        }
        if let Some(skip_permissions_flag) = self.skip_permissions_flag {
            target.skip_permissions_flag = skip_permissions_flag;
        }
        if let Some(scrub_env) = self.scrub_env {
            target.scrub_env = scrub_env;
        }
        if let Some(telemetry_keywords) = self.telemetry_keywords {
            target.telemetry_keywords = telemetry_keywords;
        }
    }

    /// Finalizes a brand-new user-defined custom profile, failing loudly if `command` was omitted (`PROG-075`).
    fn finish_custom(self, id: String) -> Result<AgentProfile, CoreError> {
        let Some(command) = self.command else {
            return Err(CoreError::InvalidConfig {
                key: format!("agents.{id}.command"),
                message: format!(
                    "missing required `command` for custom agent profile `{id}` at line {}",
                    self.header_line
                ),
            });
        };
        Ok(AgentProfile {
            id,
            command,
            prompt_args: self
                .prompt_args
                .unwrap_or_else(|| vec![PROMPT_PLACEHOLDER.to_string()]),
            skip_permissions_flag: self.skip_permissions_flag.flatten(),
            scrub_env: self.scrub_env.unwrap_or_default(),
            telemetry_keywords: self.telemetry_keywords.unwrap_or_default(),
            status_line: None,
            session_id_flag: None,
        })
    }
}

/// Constructs the 10 built-in declarative agent profiles in `BUILTIN_AGENT_IDS` order.
fn builtin_agent_profiles() -> Vec<AgentProfile> {
    vec![
        AgentProfile {
            id: "agy".to_string(),
            command: "agy".to_string(),
            prompt_args: vec!["-i".to_string(), PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: Some("--dangerously-skip-permissions".to_string()),
            scrub_env: Vec::new(),
            telemetry_keywords: vec![
                "agy".to_string(),
                "antigravity".to_string(),
                "gemini".to_string(),
            ],
            status_line: Some(StatusLineHook {
                settings_flag: "--settings".to_string(),
                user_settings_files: vec![".gemini/antigravity-cli/settings.json".to_string()],
                project_settings_files: Vec::new(),
                passthrough_subcommands: Vec::new(),
            }),
            session_id_flag: None,
        },
        AgentProfile {
            id: "claude".to_string(),
            command: "claude".to_string(),
            prompt_args: vec![PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: Some("--dangerously-skip-permissions".to_string()),
            scrub_env: vec!["CLAUDECODE".to_string()],
            telemetry_keywords: vec![
                "claude".to_string(),
                "opus".to_string(),
                "sonnet".to_string(),
                "haiku".to_string(),
            ],
            status_line: Some(StatusLineHook {
                settings_flag: "--settings".to_string(),
                user_settings_files: vec![".claude/settings.json".to_string()],
                project_settings_files: vec![
                    ".claude/settings.json".to_string(),
                    ".claude/settings.local.json".to_string(),
                ],
                passthrough_subcommands: CLAUDE_SUBCOMMANDS.map(str::to_string).to_vec(),
            }),
            session_id_flag: Some("--session-id".to_string()),
        },
        AgentProfile {
            id: "codex".to_string(),
            command: "codex".to_string(),
            prompt_args: vec![PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: Some("--dangerously-bypass-approvals-and-sandbox".to_string()),
            scrub_env: Vec::new(),
            telemetry_keywords: vec![
                "codex".to_string(),
                "openai".to_string(),
                "gpt-".to_string(),
                "o4-mini".to_string(),
                "o3-mini".to_string(),
            ],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "grok".to_string(),
            command: "grok".to_string(),
            prompt_args: vec![PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: Some("--yolo".to_string()),
            scrub_env: Vec::new(),
            telemetry_keywords: vec!["grok".to_string(), "grok-build".to_string()],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "kimi".to_string(),
            command: "kimi".to_string(),
            prompt_args: vec!["--prompt".to_string(), PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: Some("--yolo".to_string()),
            scrub_env: Vec::new(),
            telemetry_keywords: vec![
                "kimi".to_string(),
                "kimi-cli".to_string(),
                "kimi-".to_string(),
            ],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "opencode".to_string(),
            command: "opencode".to_string(),
            prompt_args: vec!["--prompt".to_string(), PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: None,
            scrub_env: Vec::new(),
            telemetry_keywords: vec!["opencode".to_string()],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "goose".to_string(),
            command: "goose".to_string(),
            prompt_args: vec![
                "run".to_string(),
                "--interactive".to_string(),
                "-t".to_string(),
                PROMPT_PLACEHOLDER.to_string(),
            ],
            skip_permissions_flag: None,
            scrub_env: Vec::new(),
            telemetry_keywords: vec!["goose".to_string()],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "crush".to_string(),
            command: "crush".to_string(),
            prompt_args: vec![PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: None,
            scrub_env: Vec::new(),
            telemetry_keywords: vec!["crush".to_string()],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "aider".to_string(),
            command: "aider".to_string(),
            prompt_args: vec!["--message".to_string(), PROMPT_PLACEHOLDER.to_string()],
            skip_permissions_flag: None,
            scrub_env: Vec::new(),
            telemetry_keywords: vec!["aider".to_string()],
            status_line: None,
            session_id_flag: None,
        },
        AgentProfile {
            id: "zsh".to_string(),
            command: "zsh".to_string(),
            prompt_args: Vec::new(),
            skip_permissions_flag: None,
            scrub_env: Vec::new(),
            telemetry_keywords: Vec::new(),
            status_line: None,
            session_id_flag: None,
        },
    ]
}

/// Resolves `$GROK_HOME` (expanding leading `~/`) or defaults to `<home>/.grok`.
pub(crate) fn resolve_grok_home_dir(home: &Path, grok_home_env: Option<&str>) -> PathBuf {
    let Some(raw) = grok_home_env.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return home.join(".grok");
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

/// Returns `Some(GROK_STATUS_LINE_CONFIG_OVERLAY)` when launching Grok Build without an existing
/// `GROK_CONFIG` / `GROK_CONFIG_PATH` override and without a user-configured `[ui.status_line]` in
/// `$GROK_HOME/config.toml` (default `~/.grok/config.toml`) (`#486`).
pub fn grok_status_line_config_overlay(
    existing_grok_config: Option<&str>,
    existing_grok_config_path: Option<&str>,
    home: &Path,
    grok_home_env: Option<&str>,
    read_config: impl Fn(&Path) -> io::Result<String>,
) -> Option<&'static str> {
    if existing_grok_config.is_some_and(|raw| !raw.trim().is_empty())
        || existing_grok_config_path.is_some_and(|raw| !raw.trim().is_empty())
    {
        return None;
    }
    let grok_home = resolve_grok_home_dir(home, grok_home_env);
    let config_path = grok_home.join("config.toml");
    match read_config(&config_path) {
        Ok(raw) if toml_declares_grok_status_line(&raw) => None,
        Ok(_) => Some(GROK_STATUS_LINE_CONFIG_OVERLAY),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(GROK_STATUS_LINE_CONFIG_OVERLAY),
        Err(_) => None,
    }
}

/// Returns `true` when a Grok Build `config.toml` declares `[ui.status_line]`, `status_line` / `status_line.*`
/// under `[ui]`, or top-level dotted `ui.status_line` / `ui.status_line.*`.
fn toml_declares_grok_status_line(raw: &str) -> bool {
    let mut in_ui_table = false;
    let mut in_root = true;
    for line in raw.lines() {
        let stripped = strip_toml_comment(line).trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(after_open) = stripped.strip_prefix('[') {
            if let Some(section) = after_open.strip_suffix(']') {
                let normalized: String = section
                    .chars()
                    .filter(|ch| !ch.is_ascii_whitespace())
                    .collect();
                if normalized.eq_ignore_ascii_case("ui.status_line")
                    || normalized.eq_ignore_ascii_case("ui.\"status_line\"")
                    || normalized.eq_ignore_ascii_case("ui.'status_line'")
                {
                    return true;
                }
                in_root = false;
                in_ui_table = normalized.eq_ignore_ascii_case("ui");
            }
            continue;
        }
        if let Some((raw_key, _)) = split_toml_key_value(stripped) {
            let key: String = raw_key
                .chars()
                .filter(|ch| !ch.is_ascii_whitespace() && !matches!(ch, '"' | '\''))
                .collect();
            if in_ui_table && (key == "status_line" || key.starts_with("status_line.")) {
                return true;
            }
            if in_root && (key == "ui.status_line" || key.starts_with("ui.status_line.")) {
                return true;
            }
        }
    }
    false
}

/// Formats 16 random bytes as an RFC 4122 version-4 UUID string (version and variant bits forced).
pub fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}
