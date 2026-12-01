use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use code_buddy_app::file_drop::{
    FileDropError, build_local_tar_args, build_remote_staging_script,
    build_remote_staging_ssh_args, build_staged_remote_paths, format_staging_status_banner,
    next_drop_id, parse_remote_staging_dir, plan_drop_entries, stage_dropped_paths_with_executor,
};
use code_buddy_core::{
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS, HostId, RemoteHostConfig, default_control_socket_path,
};

fn make_temp_test_dir(tag: &str) -> Result<PathBuf, std::io::Error> {
    let base = Path::new("/Volumes/Tabletop/.tmp");
    let root = if base.is_dir() {
        base.join("code-buddy-tests")
    } else {
        std::env::temp_dir().join("code-buddy-tests")
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = root.join(format!("file-drop-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn plans_drop_entries_preserving_basenames_and_avoiding_duplicate_collisions()
-> Result<(), FileDropError> {
    assert_eq!(plan_drop_entries(&[]), Err(FileDropError::EmptyDrop));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("/")]),
        Err(FileDropError::InvalidPath { .. })
    ));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("/tmp/bad\0file")]),
        Err(FileDropError::InvalidPath { .. })
    ));

    let entries = plan_drop_entries(&[
        PathBuf::from("/a/report.pdf"),
        PathBuf::from("/b/2"),
        PathBuf::from("/c/report.pdf"),
        PathBuf::from("/d/folder/"),
    ])?;

    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].basename, "report.pdf");
    assert_eq!(entries[0].slot_subdir, None);
    assert_eq!(entries[1].basename, "2");
    assert_eq!(entries[1].slot_subdir, None);
    assert_eq!(entries[2].basename, "report.pdf");
    assert_eq!(entries[2].slot_subdir.as_deref(), Some("3"));
    assert_eq!(entries[3].basename, "folder");
    assert_eq!(entries[3].slot_subdir, None);

    let remote_paths =
        build_staged_remote_paths("/Volumes/Tabletop/.tmp/code-buddy-drops/d1", &entries)?;
    assert_eq!(
        remote_paths,
        vec![
            "/Volumes/Tabletop/.tmp/code-buddy-drops/d1/report.pdf",
            "/Volumes/Tabletop/.tmp/code-buddy-drops/d1/2",
            "/Volumes/Tabletop/.tmp/code-buddy-drops/d1/3/report.pdf",
            "/Volumes/Tabletop/.tmp/code-buddy-drops/d1/folder",
        ]
    );

    let refs: Vec<_> = entries.iter().take(2).collect();
    let tar_args = build_local_tar_args(&refs);
    assert_eq!(
        tar_args,
        vec![
            "-H",
            "-cf",
            "-",
            "-C",
            "/a",
            "./report.pdf",
            "-C",
            "/b",
            "./2"
        ]
    );
    Ok(())
}

#[test]
fn builds_remote_staging_script_ssh_control_persist_args_and_parses_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let default_script = build_remote_staging_script("drop-42", None)?;
    assert!(default_script.contains("if [ -d '/Volumes/Tabletop/.tmp' ]"));
    assert!(default_script.contains("/Volumes/Tabletop/.tmp/code-buddy-drops"));
    assert!(default_script.contains("${TMPDIR:-/tmp}"));
    assert!(default_script.contains("/code-buddy-drops"));
    assert!(default_script.contains("drop-42"));
    assert!(default_script.contains("tar -xf - -C"));
    assert!(default_script.contains("CB_DROP_DIR:"));

    let custom_script =
        build_remote_staging_script("drop-99", Some("/Users/alice/My Drops/staging"))?;
    assert!(!custom_script.contains("if [ -d '/Volumes/Tabletop/.tmp' ]"));
    assert!(custom_script.contains("'/Users/alice/My Drops/staging'"));

    assert!(matches!(
        build_remote_staging_script("../escape", None),
        Err(FileDropError::InvalidDropId(_))
    ));
    assert!(matches!(
        build_remote_staging_script("drop-1", Some("relative/dir")),
        Err(FileDropError::InvalidPath { .. })
    ));

    let host = RemoteHostConfig::new(HostId::new("mini"), "Mac Mini", "mini")?;
    let expected_sock = default_control_socket_path(&host)
        .to_string_lossy()
        .into_owned();
    let args = build_remote_staging_ssh_args("mini", Some(&host), &default_script);
    assert_eq!(args[0], "-T");
    assert!(args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(args.windows(2).any(|w| {
        w == [
            "-o",
            &format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        ]
    }));
    assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", &format!("ControlPath={expected_sock}")])
    );
    assert!(args.windows(2).any(|w| w == ["--", "mini"]));
    assert_eq!(
        args.last().map(String::as_str),
        Some(default_script.as_str())
    );

    assert_eq!(
        parse_remote_staging_dir(
            "motd noise\nCB_DROP_DIR:/Volumes/Tabletop/.tmp/code-buddy-drops/drop-42\n"
        ),
        Some("/Volumes/Tabletop/.tmp/code-buddy-drops/drop-42".to_string())
    );
    assert_eq!(
        parse_remote_staging_dir("CB_DROP_DIR:relative/path\n"),
        None
    );
    assert_eq!(parse_remote_staging_dir("no marker here\n"), None);

    assert_eq!(
        format_staging_status_banner("mini", 1),
        "Staging dropped file(s) to mini..."
    );
    assert_eq!(
        format_staging_status_banner("mini", 3),
        "Staging dropped file(s) to mini (3 active)..."
    );

    let id_one = next_drop_id(1);
    let id_two = next_drop_id(2);
    assert_ne!(id_one, id_two);
    assert!(build_remote_staging_script(&id_one, None).is_ok());
    Ok(())
}

#[test]
fn stages_files_directories_special_names_and_duplicates_end_to_end_and_surfaces_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let sandbox = make_temp_test_dir("roundtrip")?;
    let src_a = sandbox.join("src-a");
    let src_b = sandbox.join("src-b");
    let nested_dir = src_a.join("my folder");
    let staging_root = sandbox.join("remote staging");
    fs::create_dir_all(nested_dir.join("sub"))?;
    fs::create_dir_all(&src_b)?;
    fs::create_dir_all(&staging_root)?;

    let file_with_quote = src_a.join("Bob's note.txt");
    let dash_file = src_a.join("-leading.txt");
    let dup_file_a = src_a.join("same.txt");
    let dup_file_b = src_b.join("same.txt");
    let nested_child = nested_dir.join("sub").join("deep.txt");

    fs::write(&file_with_quote, "hello quote")?;
    fs::write(&dash_file, "hello dash")?;
    fs::write(&dup_file_a, "first version")?;
    fs::write(&dup_file_b, "second version")?;
    fs::write(&nested_child, "nested payload")?;

    let staging_root_str = staging_root
        .to_str()
        .ok_or("test staging path must be UTF-8")?;

    let staging_root_with_slash = format!("{staging_root_str}/");
    let staged = stage_dropped_paths_with_executor(
        &[
            file_with_quote,
            dash_file,
            nested_dir,
            dup_file_a,
            dup_file_b,
        ],
        "mini",
        "drop-e2e-1",
        Some(&staging_root_with_slash),
        |remote_script| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(remote_script);
            cmd
        },
    )?;

    assert!(!staged.remote_drop_dir.contains("//"));
    assert_eq!(staged.remote_paths.len(), 5);
    assert_eq!(fs::read_to_string(&staged.remote_paths[0])?, "hello quote");
    assert_eq!(fs::read_to_string(&staged.remote_paths[1])?, "hello dash");
    assert_eq!(
        fs::read_to_string(Path::new(&staged.remote_paths[2]).join("sub/deep.txt"))?,
        "nested payload"
    );
    assert_eq!(
        fs::read_to_string(&staged.remote_paths[3])?,
        "first version"
    );
    assert_eq!(
        fs::read_to_string(&staged.remote_paths[4])?,
        "second version"
    );
    assert!(staged.formatted_paste.contains("'"));
    assert!(staged.formatted_paste.contains("Bob'\\''s note.txt"));

    let missing = sandbox.join("does-not-exist.txt");
    let missing_err = stage_dropped_paths_with_executor(
        &[missing],
        "mini",
        "drop-e2e-missing",
        Some(staging_root_str),
        |_remote_script| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg("exit 99");
            cmd
        },
    );
    assert!(matches!(
        missing_err,
        Err(FileDropError::LocalSourceUnavailable { .. })
    ));

    let valid_file = src_a.join("ok.txt");
    fs::write(&valid_file, "ok")?;
    let remote_fail = stage_dropped_paths_with_executor(
        &[valid_file],
        "mini",
        "drop-e2e-fail",
        Some(staging_root_str),
        |_remote_script| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg("echo 'ssh: host offline' >&2; exit 255");
            cmd
        },
    );
    assert!(matches!(
        remote_fail,
        Err(FileDropError::TransferFailed { ref host, ref message })
            if host == "mini" && message.contains("host offline")
    ));

    let _ = fs::remove_dir_all(&sandbox);
    Ok(())
}
