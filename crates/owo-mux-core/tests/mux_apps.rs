use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use owo_mux_core::{
    CockpitController, ConfiguredMuxApp, ExternalAppTarget, Host, HostId,
    find_matching_session_for_configured_app, load_configured_mux_apps_from_path,
    parse_mux_apps_toml, resolve_launch_invocation, validate_mux_app_id,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn unique_test_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let base = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = base.join(format!(
        "owo-mux-apps-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn parse_mux_apps_toml_extracts_sorted_entries_and_ignores_foreign_tables() -> TestResult {
    let toml = r#"
[local]
id = "local"
label = "Local"

[agents.custom_cli]
command = "my-agent"

[mux.apps.z_viewer]
title = "Beta Viewer"
command = "/Applications/BetaViewer.app"
args = ["--profile", "compact"]
bundle_id = "com.example.betaviewer"
app_name = "Beta Viewer"
folder = "Tools"
dock = false

[mux.apps.alpha_tool]
title = "Alpha Tool"
command = "~/bin/alpha-tool"
args = [
  "--mode",
  "dock",
]
folder = "Companions"

[mux.apps.alpha_dup_title]
title = "Alpha Tool"
command = "/usr/local/bin/alpha-alt"
"#;

    let apps = parse_mux_apps_toml(toml)?;
    assert_eq!(apps.len(), 3);
    assert_eq!(apps[0].id, "alpha_dup_title");
    assert_eq!(apps[0].title, "Alpha Tool");
    assert!(apps[0].dock);
    assert!(apps[0].args.is_empty());

    assert_eq!(apps[1].id, "alpha_tool");
    assert_eq!(apps[1].title, "Alpha Tool");
    assert_eq!(apps[1].command, "~/bin/alpha-tool");
    assert_eq!(apps[1].args, vec!["--mode", "dock"]);
    assert_eq!(apps[1].folder.as_deref(), Some("Companions"));
    assert!(apps[1].dock);

    assert_eq!(apps[2].id, "z_viewer");
    assert_eq!(apps[2].title, "Beta Viewer");
    assert_eq!(apps[2].bundle_id.as_deref(), Some("com.example.betaviewer"));
    assert_eq!(apps[2].app_name.as_deref(), Some("Beta Viewer"));
    assert_eq!(apps[2].folder.as_deref(), Some("Tools"));
    assert!(!apps[2].dock);
    Ok(())
}

#[test]
fn parse_mux_apps_toml_rejects_invalid_ids_missing_fields_and_duplicates() -> TestResult {
    for bad_id in [
        "",
        "UpperCase",
        "-leading-dash",
        "has.dot",
        "a/b",
        &"a".repeat(49),
    ] {
        assert!(
            validate_mux_app_id(bad_id).is_err(),
            "expected invalid id `{bad_id}` to fail"
        );
    }

    let missing_title = r#"
[mux.apps.demo]
command = "/usr/bin/true"
"#;
    assert!(parse_mux_apps_toml(missing_title).is_err());

    let missing_command = r#"
[mux.apps.demo]
title = "Demo"
"#;
    assert!(parse_mux_apps_toml(missing_command).is_err());

    let duplicate_section = r#"
[mux.apps.demo]
title = "Demo One"
command = "/usr/bin/true"

[mux.apps.demo]
title = "Demo Two"
command = "/usr/bin/true"
"#;
    assert!(parse_mux_apps_toml(duplicate_section).is_err());

    let unknown_key = r#"
[mux.apps.demo]
title = "Demo"
command = "/usr/bin/true"
shell = true
"#;
    assert!(parse_mux_apps_toml(unknown_key).is_err());

    let array_table = r#"
[[mux.apps.demo]]
title = "Demo"
command = "/usr/bin/true"
"#;
    assert!(parse_mux_apps_toml(array_table).is_err());

    let bad_bool = r#"
[mux.apps.demo]
title = "Demo"
command = "/usr/bin/true"
dock = "yes"
"#;
    assert!(parse_mux_apps_toml(bad_bool).is_err());
    Ok(())
}

#[test]
fn parse_mux_apps_toml_rejects_shell_snippets_metachars_relative_paths_and_dash_c() -> TestResult {
    let rejected_configs = [
        r#"
[mux.apps.rel]
title = "Relative"
command = "my-tool"
"#,
        r#"
[mux.apps.dot_rel]
title = "Dot Relative"
command = "./my-tool"
"#,
        r#"
[mux.apps.traversal]
title = "Traversal"
command = "/usr/local/../bin/tool"
"#,
        r#"
[mux.apps.metachar]
title = "Metachar"
command = "/usr/bin/tool;echo"
"#,
        r#"
[mux.apps.pipe]
title = "Pipe"
command = "/usr/bin/tool|cat"
"#,
        r#"
[mux.apps.spaces]
title = "Spaces"
command = "/usr/bin/tool --flag"
"#,
        r#"
[mux.apps.sh_c]
title = "Shell Dash C"
command = "/bin/sh"
args = ["-c", "echo hi"]
"#,
        r#"
[mux.apps.zsh_lc]
title = "Zsh Dash LC"
command = "/bin/zsh"
args = ["-lc", "echo hi"]
"#,
        r#"
[mux.apps.env_bash_c]
title = "Env Bash Dash C"
command = "/usr/bin/env"
args = ["bash", "-c", "echo hi"]
"#,
        r#"
[mux.apps.nul_arg]
title = "Nul Arg"
command = "/usr/bin/true"
args = ["ok\u0000bad"]
"#,
        r#"
[mux.apps.ctrl_title]
title = "Line\nBreak"
command = "/usr/bin/true"
"#,
    ];

    for source in rejected_configs {
        assert!(
            parse_mux_apps_toml(source).is_err(),
            "expected config to be rejected:\n{source}"
        );
    }
    Ok(())
}

#[test]
fn resolve_launch_invocation_expands_tilde_and_wraps_app_bundles_with_open_argv() -> TestResult {
    let home = Path::new("/Users/tester");

    let direct_app = ConfiguredMuxApp {
        id: "cli_tool".into(),
        title: "CLI Tool".into(),
        command: "~/bin/sample-tool".into(),
        args: vec!["--port".into(), "8080".into()],
        bundle_id: None,
        app_name: None,
        folder: None,
        dock: true,
    };
    let (program, args) = resolve_launch_invocation(&direct_app, Some(home))?;
    assert_eq!(program, PathBuf::from("/Users/tester/bin/sample-tool"));
    assert_eq!(args, vec!["--port", "8080"]);

    let bundle_no_args = ConfiguredMuxApp {
        id: "viewer".into(),
        title: "Sample Viewer".into(),
        command: "/Applications/Sample Viewer.app".into(),
        args: Vec::new(),
        bundle_id: Some("com.example.viewer".into()),
        app_name: Some("Sample Viewer".into()),
        folder: Some("Apps".into()),
        dock: true,
    };
    let (program, args) = resolve_launch_invocation(&bundle_no_args, Some(home))?;
    assert_eq!(program, PathBuf::from("/usr/bin/open"));
    assert_eq!(args, vec!["-a", "/Applications/Sample Viewer.app"]);

    let bundle_with_args = ConfiguredMuxApp {
        id: "studio".into(),
        title: "Studio".into(),
        command: "~/Applications/Studio.app".into(),
        args: vec!["--workspace".into(), "demo".into()],
        bundle_id: None,
        app_name: None,
        folder: None,
        dock: true,
    };
    let (program, args) = resolve_launch_invocation(&bundle_with_args, Some(home))?;
    assert_eq!(program, PathBuf::from("/usr/bin/open"));
    assert_eq!(
        args,
        vec![
            "-a",
            "/Users/tester/Applications/Studio.app",
            "--args",
            "--workspace",
            "demo"
        ]
    );

    assert!(resolve_launch_invocation(&direct_app, None).is_err());
    Ok(())
}

#[test]
fn load_configured_mux_apps_handles_missing_file_and_rejects_symlinks_and_world_writable()
-> TestResult {
    let dir = unique_test_dir("fs-checks")?;
    let missing = dir.join("missing.toml");
    assert!(load_configured_mux_apps_from_path(&missing)?.is_empty());

    let valid_path = dir.join("mux.toml");
    fs::write(
        &valid_path,
        "[mux.apps.sample]\ntitle = \"Sample App\"\ncommand = \"/Applications/Sample.app\"\n",
    )?;
    #[cfg(unix)]
    fs::set_permissions(&valid_path, fs::Permissions::from_mode(0o600))?;

    let loaded = load_configured_mux_apps_from_path(&valid_path)?;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "sample");

    #[cfg(unix)]
    {
        let link_path = dir.join("mux-link.toml");
        symlink(&valid_path, &link_path)?;
        assert!(
            load_configured_mux_apps_from_path(&link_path).is_err(),
            "symlink config must be rejected"
        );

        fs::set_permissions(&valid_path, fs::Permissions::from_mode(0o666))?;
        assert!(
            load_configured_mux_apps_from_path(&valid_path).is_err(),
            "world-writable config must be rejected"
        );
        fs::set_permissions(&valid_path, fs::Permissions::from_mode(0o600))?;
    }

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn find_matching_session_for_configured_app_matches_bundle_name_and_title() -> TestResult {
    let local_id = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "Local"));
    let target = ExternalAppTarget::new(
        Some("com.example.canvas".into()),
        Some("Canvas App".into()),
        Some(4242),
        None,
    )?;
    let session_id = controller.register_external_app_session(
        &local_id,
        "Canvas Studio".into(),
        target,
        Some("Tools"),
    )?;

    let by_bundle = ConfiguredMuxApp {
        id: "canvas".into(),
        title: "Different Title".into(),
        command: "/Applications/Canvas.app".into(),
        args: Vec::new(),
        bundle_id: Some("COM.EXAMPLE.CANVAS".into()),
        app_name: None,
        folder: None,
        dock: true,
    };
    assert_eq!(
        find_matching_session_for_configured_app(controller.sessions(), &by_bundle),
        Some(session_id)
    );

    let by_title = ConfiguredMuxApp {
        id: "canvas_title".into(),
        title: "canvas studio".into(),
        command: "/usr/local/bin/canvas".into(),
        args: Vec::new(),
        bundle_id: None,
        app_name: None,
        folder: None,
        dock: true,
    };
    assert_eq!(
        find_matching_session_for_configured_app(controller.sessions(), &by_title),
        Some(session_id)
    );
    Ok(())
}
