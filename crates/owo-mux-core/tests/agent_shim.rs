use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AgentRegistry, enable_status_line_in_settings_file, find_real_agent_binary,
    insert_status_line_into_settings, parse_json, resolve_harness_status_line_script,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(prefix: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "owo-mux-agent-shim-{prefix}-{}-{seq}",
        std::process::id()
    ));
    match fs::remove_dir_all(&dir) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn write_file(path: &Path, body: &str) -> TestResult {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, body)?;
    Ok(())
}

fn write_executable(path: &Path) -> TestResult {
    write_file(path, "#!/bin/sh\n")?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn plugin_script(home: &Path, version: &str) -> PathBuf {
    home.join(format!(
        ".claude/plugins/cache/owo-harness/owo-harness/{version}/tools/statusline/statusline.py"
    ))
}

#[test]
fn resolves_the_newest_installed_harness_version_numerically() -> TestResult {
    let home = make_temp_dir("newest")?;
    for version in ["0.2.0", "0.2.3", "0.2.10", "0.10.0-rc", "latest"] {
        write_file(&plugin_script(&home, version), "")?;
    }
    // A newer version dir without the script, or one Claude Code marked orphaned, never wins.
    fs::create_dir_all(home.join(".claude/plugins/cache/owo-harness/owo-harness/9.9.9"))?;
    write_file(&plugin_script(&home, "0.3.0"), "")?;
    write_file(
        &home.join(".claude/plugins/cache/owo-harness/owo-harness/0.3.0/.orphaned_at"),
        "",
    )?;
    assert_eq!(
        resolve_harness_status_line_script(&home, None),
        Some(plugin_script(&home, "0.2.10"))
    );
    fs::remove_dir_all(&home)?;
    Ok(())
}

#[test]
fn falls_back_to_the_owo_home_harness_clone_then_none() -> TestResult {
    let home = make_temp_dir("fallback")?;
    assert_eq!(resolve_harness_status_line_script(&home, None), None);
    let clone = home.join("context/harness/tools/statusline/statusline.py");
    write_file(&clone, "")?;
    assert_eq!(resolve_harness_status_line_script(&home, None), Some(clone));
    write_file(&plugin_script(&home, "0.2.1"), "")?;
    assert_eq!(
        resolve_harness_status_line_script(&home, None),
        Some(plugin_script(&home, "0.2.1"))
    );
    fs::remove_dir_all(&home)?;
    Ok(())
}

#[test]
fn real_binary_lookup_skips_the_shim_dir_and_its_symlinks() -> TestResult {
    let root = make_temp_dir("lookup")?;
    let shim = root.join("shim/bin");
    let real = root.join("real/bin");
    let other = root.join("other/bin");
    write_executable(&shim.join("claude"))?;
    write_executable(&real.join("claude"))?;
    fs::create_dir_all(&other)?;
    std::os::unix::fs::symlink(shim.join("claude"), other.join("claude"))?;
    write_file(&root.join("plain/bin/claude"), "not executable")?;

    let path_var: OsString = std::env::join_paths([
        shim.clone(),
        other.clone(),
        root.join("plain/bin"),
        real.clone(),
    ])?;
    assert_eq!(
        find_real_agent_binary("claude", &path_var, &shim),
        Some(real.join("claude"))
    );

    let only_shim: OsString = std::env::join_paths([shim.clone(), other])?;
    assert_eq!(find_real_agent_binary("claude", &only_shim, &shim), None);
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn wrapper_args_pass_subcommands_and_explicit_settings_through() {
    let registry = AgentRegistry::builtin();
    let no_files = |_: &Path| Err(io::Error::from(io::ErrorKind::NotFound));
    let wrap = |args: &[&str]| {
        registry.apply_status_line_settings(
            "claude",
            args.iter().map(|arg| (*arg).to_string()).collect(),
            Path::new("/h/statusline.py"),
            Path::new("/h"),
            Some(Path::new("/w")),
            no_files,
        )
    };
    for passthrough in [
        vec!["mcp", "list"],
        vec!["config", "get"],
        vec!["update"],
        vec!["--settings", "{}"],
    ] {
        assert_eq!(
            wrap(&passthrough),
            passthrough
                .iter()
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(
        wrap(&["fix the bug"]).first().map(String::as_str),
        Some("--settings")
    );
    assert_eq!(wrap(&[]).first().map(String::as_str), Some("--settings"));
}

#[test]
fn settings_insert_keeps_every_other_key_and_is_a_noop_when_present() -> TestResult {
    let script = Path::new("/h/statusline.py");
    let raw = "{\n  \"model\": \"opus\",\n  \"permissions\": {\"allow\": [\"Bash(ls)\"]}\n}\n";
    let Some(edited) = insert_status_line_into_settings(raw, script)? else {
        return Err("expected an edit".into());
    };
    assert!(edited.starts_with("{\n  \"model\": \"opus\",\n  \"permissions\""));
    let parsed = parse_json(&edited)?;
    assert_eq!(
        parsed.get("model").and_then(|value| value.as_str()),
        Some("opus")
    );
    assert!(parsed.get("permissions").is_some());
    assert_eq!(
        parsed
            .get("statusLine")
            .and_then(|line| line.get("command"))
            .and_then(|command| command.as_str()),
        Some("'/h/statusline.py'")
    );

    assert_eq!(insert_status_line_into_settings(&edited, script)?, None);
    let empty_line = r#"{"statusLine":{}}"#;
    assert_eq!(insert_status_line_into_settings(empty_line, script)?, None);

    let Some(from_empty) = insert_status_line_into_settings("{ }", script)? else {
        return Err("expected an edit".into());
    };
    assert!(parse_json(&from_empty)?.get("statusLine").is_some());

    assert!(insert_status_line_into_settings(" \n", script)?.is_some());
    assert!(insert_status_line_into_settings("// c\n{}", script).is_err());
    assert!(insert_status_line_into_settings("[1]", script).is_err());
    Ok(())
}

#[test]
fn enabling_writes_through_symlinks_and_creates_a_missing_file() -> TestResult {
    let home = make_temp_dir("enable")?;
    let script = Path::new("/h/statusline.py");
    let target = home.join("dotfiles/claude-settings.json");
    write_file(&target, r#"{"theme":"dark"}"#)?;
    let settings = home.join(".claude/settings.json");
    fs::create_dir_all(home.join(".claude"))?;
    std::os::unix::fs::symlink(&target, &settings)?;

    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
    assert!(enable_status_line_in_settings_file(&settings, script)?);
    assert!(fs::symlink_metadata(&settings)?.file_type().is_symlink());
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o644);
    let parsed = parse_json(&fs::read_to_string(&target)?)?;
    assert_eq!(
        parsed.get("theme").and_then(|value| value.as_str()),
        Some("dark")
    );
    assert!(parsed.get("statusLine").is_some());
    assert!(!enable_status_line_in_settings_file(&settings, script)?);

    let fresh = home.join("fresh/.claude/settings.json");
    assert!(enable_status_line_in_settings_file(&fresh, script)?);
    assert!(
        parse_json(&fs::read_to_string(&fresh)?)?
            .get("statusLine")
            .is_some()
    );
    fs::remove_dir_all(&home)?;
    Ok(())
}

#[test]
fn offer_target_is_none_when_any_statusline_exists() {
    let registry = AgentRegistry::builtin();
    let home = Path::new("/h");
    let files = |body: &'static str| {
        move |path: &Path| {
            if path == Path::new("/h/.claude/settings.json") {
                Ok(body.to_string())
            } else {
                Err(io::Error::from(io::ErrorKind::NotFound))
            }
        }
    };
    assert_eq!(
        registry.status_line_enable_target("claude", home, files(r#"{"model":"opus"}"#)),
        Some(PathBuf::from("/h/.claude/settings.json"))
    );
    assert_eq!(
        registry.status_line_enable_target(
            "claude",
            home,
            files(r#"{"statusLine":{"type":"command","command":"x"}}"#)
        ),
        None
    );
    assert_eq!(
        registry.status_line_enable_target("claude", home, files(r#"{"statusLine":{}}"#)),
        None
    );
    assert_eq!(
        registry.status_line_enable_target("claude", home, files("not json")),
        None
    );
    assert_eq!(
        registry.status_line_enable_target("codex", home, files("{}")),
        None
    );
}
