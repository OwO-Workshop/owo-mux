use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use owo_mux_app::file_drop::{
    DEFAULT_REMOTE_DROP_TRANSFER_TIMEOUT, FileDropError, MAX_REMOTE_DROP_TRANSFER_BYTES,
    build_local_tar_args, build_remote_staging_script, build_remote_staging_ssh_args,
    build_remote_subdir_extract_script, build_staged_remote_paths,
    cleanup_materialized_drop_paths, create_per_drop_cache_subdir, ensure_drop_cache_dir,
    format_staging_status_banner, materialize_dropped_image_png, next_drop_id,
    parse_remote_staging_dir, plan_drop_entries, prune_stale_drop_cache_entries,
    stage_dropped_paths_with_executor, stage_dropped_paths_with_executor_timeout,
    validate_local_drop_total_bytes,
};
use owo_mux_core::{
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS, HostId, RemoteHostConfig, command_control_socket_path_checked,
};

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn create(tag: &str) -> Result<Self, std::io::Error> {
        let root = std::env::temp_dir().join("owo-mux-tests");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = root.join(format!("file-drop-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn plans_drop_entries_preserving_basenames_and_avoiding_case_and_duplicate_collisions()
-> Result<(), FileDropError> {
    assert_eq!(plan_drop_entries(&[]), Err(FileDropError::EmptyDrop));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("/")]),
        Err(FileDropError::InvalidPath { .. })
    ));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("relative/file.txt")]),
        Err(FileDropError::InvalidPath { .. })
    ));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("/tmp/bad\0file")]),
        Err(FileDropError::InvalidPath { .. })
    ));
    assert!(matches!(
        plan_drop_entries(&[PathBuf::from("/tmp/bad\nfile")]),
        Err(FileDropError::InvalidPath { .. })
    ));

    let entries = plan_drop_entries(&[
        PathBuf::from("/a/Report.pdf"),
        PathBuf::from("/b/2"),
        PathBuf::from("/c/report.pdf"),
        PathBuf::from("/d/folder/"),
    ])?;

    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].basename, "Report.pdf");
    assert_eq!(entries[0].slot_subdir, None);
    assert_eq!(entries[1].basename, "2");
    assert_eq!(entries[1].slot_subdir, None);
    assert_eq!(entries[2].basename, "report.pdf");
    assert_eq!(entries[2].slot_subdir.as_deref(), Some("3"));
    assert_eq!(entries[3].basename, "folder");
    assert_eq!(entries[3].slot_subdir, None);

    let remote_paths = build_staged_remote_paths("/workspace/.tmp/owo-mux-drops/d1", &entries)?;
    assert_eq!(
        remote_paths,
        vec![
            "/workspace/.tmp/owo-mux-drops/d1/Report.pdf",
            "/workspace/.tmp/owo-mux-drops/d1/2",
            "/workspace/.tmp/owo-mux-drops/d1/3/report.pdf",
            "/workspace/.tmp/owo-mux-drops/d1/folder",
        ]
    );

    let refs: Vec<_> = entries.iter().take(2).collect();
    let tar_args = build_local_tar_args(&refs);
    let mut expected_tar_args = Vec::new();
    #[cfg(target_os = "macos")]
    expected_tar_args.push("--no-xattrs");
    expected_tar_args.extend(["-H", "-cf", "-", "-C", "/a", "./Report.pdf", "-C", "/b", "./2"]);
    assert_eq!(tar_args, expected_tar_args);
    Ok(())
}

#[test]
fn builds_remote_staging_script_ssh_control_persist_args_and_parses_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let default_script = build_remote_staging_script("drop-42", None)?;
    assert!(default_script.starts_with("sh -c '"));
    assert!(default_script.contains("umask 077;"));
    assert!(!default_script.contains("/Volumes/"));
    assert!(default_script.contains("${TMPDIR:-/tmp}"));
    assert!(default_script.contains("/owo-mux-drops"));
    assert!(default_script.contains("drop-42"));
    assert!(default_script.contains("tar -xf - -C"));
    assert!(default_script.contains("OWO_MUX_DROP_DIR:"));

    let custom_script =
        build_remote_staging_script("drop-99", Some("/home/user/My Drops/staging///"))?;
    assert!(custom_script.starts_with("sh -c '"));
    assert!(!custom_script.contains("/Volumes/"));
    assert!(!custom_script.contains("${TMPDIR:-/tmp}"));
    assert!(custom_script.contains("/home/user/My Drops/staging"));
    assert!(!custom_script.contains("staging/"));

    let subdir_script = build_remote_subdir_extract_script("/tmp/owo-mux-drops/drop-42", "2")?;
    assert!(subdir_script.starts_with("sh -c '"));
    assert!(subdir_script.contains("umask 077;"));
    assert!(subdir_script.contains("/tmp/owo-mux-drops/drop-42/2"));

    assert!(matches!(
        build_remote_staging_script("../escape", None),
        Err(FileDropError::InvalidDropId(_))
    ));
    assert!(matches!(
        build_remote_staging_script("drop-1", Some("relative/dir")),
        Err(FileDropError::InvalidPath { .. })
    ));
    assert!(matches!(
        build_remote_staging_script("drop-1", Some("/tmp/bad\tdrop")),
        Err(FileDropError::InvalidPath { .. })
    ));

    let host = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")?;
    let expected_sock = command_control_socket_path_checked(&host)?
        .to_string_lossy()
        .into_owned();
    let args = build_remote_staging_ssh_args("devbox", Some(&host), &default_script);
    assert_eq!(args[0], "-T");
    assert!(args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(args.windows(2).any(|w| {
        w == [
            "-o",
            &format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        ]
    }));
    assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-o", &format!("ControlPath={expected_sock}")])
    );
    assert!(args.windows(2).any(|w| w == ["--", "devbox"]));
    assert_eq!(
        args.last().map(String::as_str),
        Some(default_script.as_str())
    );

    assert_eq!(
        parse_remote_staging_dir(
            "motd noise\nOWO_MUX_DROP_DIR:/workspace/.tmp/owo-mux-drops/drop-42\n"
        ),
        Some("/workspace/.tmp/owo-mux-drops/drop-42".to_string())
    );
    assert_eq!(
        parse_remote_staging_dir("OWO_MUX_DROP_DIR:relative/path\n"),
        None
    );
    assert_eq!(
        parse_remote_staging_dir("OWO_MUX_DROP_DIR:/tmp/bad\tdir\n"),
        None
    );
    assert_eq!(parse_remote_staging_dir("no marker here\n"), None);

    assert_eq!(format_staging_status_banner(&[]), None);
    assert_eq!(
        format_staging_status_banner(&["devbox"]).as_deref(),
        Some("Staging dropped file(s) to devbox...")
    );
    assert_eq!(
        format_staging_status_banner(&["devbox", "devbox", "devbox"]).as_deref(),
        Some("Staging dropped file(s) to devbox (3 active)...")
    );
    assert_eq!(
        format_staging_status_banner(&["devbox", "buildbox"]).as_deref(),
        Some("Staging dropped file(s) (2 active)...")
    );

    let id_one = next_drop_id(1);
    let id_two = next_drop_id(2);
    assert_ne!(id_one, id_two);
    assert!(build_remote_staging_script(&id_one, None).is_ok());
    Ok(())
}

#[test]
fn stages_files_directories_case_collisions_and_handles_large_early_failure_without_deadlock()
-> Result<(), Box<dyn std::error::Error>> {
    let sandbox_guard = TempTestDir::create("roundtrip")?;
    let sandbox = sandbox_guard.path();
    let src_a = sandbox.join("src-a");
    let src_b = sandbox.join("src-b");
    let nested_dir = src_a.join("my folder");
    let staging_root = sandbox.join("remote staging");
    fs::create_dir_all(nested_dir.join("sub"))?;
    fs::create_dir_all(&src_b)?;
    fs::create_dir_all(&staging_root)?;

    let file_with_quote = src_a.join("Bob's note.txt");
    let dash_file = src_a.join("-leading.txt");
    let dup_file_a = src_a.join("Same.txt");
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

    let staging_root_with_slashes = format!("{staging_root_str}///");
    let staged = stage_dropped_paths_with_executor(
        &[
            file_with_quote,
            dash_file,
            nested_dir,
            dup_file_a,
            dup_file_b,
        ],
        "devbox",
        "drop-e2e-1",
        Some(&staging_root_with_slashes),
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
    assert!(staged.formatted_paste.contains("Bob'\\''s note.txt"));

    let missing = sandbox.join("does-not-exist.txt");
    let missing_err = stage_dropped_paths_with_executor(
        &[missing],
        "devbox",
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

    #[cfg(unix)]
    {
        let device_err = stage_dropped_paths_with_executor(
            &[PathBuf::from("/dev/null")],
            "devbox",
            "drop-e2e-device",
            Some(staging_root_str),
            |_remote_script| {
                let mut cmd = Command::new("/bin/sh");
                cmd.arg("-c").arg("exit 99");
                cmd
            },
        );
        assert!(matches!(
            device_err,
            Err(FileDropError::LocalSourceUnavailable { .. })
        ));
    }

    let large_file = src_a.join("large-screenshot.bin");
    fs::write(&large_file, vec![b'A'; 256 * 1024])?;
    let remote_fail = stage_dropped_paths_with_executor(
        &[large_file],
        "devbox",
        "drop-e2e-fail-large",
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
            if host == "devbox" && message.contains("host offline")
    ));

    Ok(())
}

#[test]
fn materializes_dropped_images_with_private_permissions_and_rejects_symlink_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempTestDir::create("drop-cache")?;
    let cache_dir = temp.path().join("drops");
    ensure_drop_cache_dir(&cache_dir)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir_mode = fs::metadata(&cache_dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let symlink_cache = temp.path().join("drops-link");
        symlink(&cache_dir, &symlink_cache)?;
        assert!(matches!(
            ensure_drop_cache_dir(&symlink_cache),
            Err(FileDropError::LocalSourceUnavailable { .. })
        ));
    }

    assert_eq!(
        materialize_dropped_image_png(&cache_dir, &[], 1),
        Err(FileDropError::EmptyDrop)
    );

    let png_magic = b"\x89PNG\r\n\x1a\nfake-screenshot-payload";
    let first = materialize_dropped_image_png(&cache_dir, png_magic, 1)?;
    let second = materialize_dropped_image_png(&cache_dir, png_magic, 2)?;
    assert_ne!(first, second);
    assert_eq!(fs::read(&first)?, png_magic);
    assert!(
        first
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("screenshot-") && name.ends_with(".png"))
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::metadata(&first)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    Ok(())
}

#[test]
fn per_drop_cache_subdir_avoids_collisions_and_cleanup_only_deletes_cache_entries()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempTestDir::create("per-drop-cache")?;
    let cache_dir = temp.path().join("drops");
    let external_dir = temp.path().join("desktop");
    fs::create_dir_all(&external_dir)?;
    let external_file = external_dir.join("keep-me.png");
    fs::write(&external_file, b"user-owned")?;

    let drop_a = create_per_drop_cache_subdir(&cache_dir, "drop-100-1")?;
    let drop_b = create_per_drop_cache_subdir(&cache_dir, "drop-100-2")?;
    assert_ne!(drop_a, drop_b);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&drop_a)?.permissions().mode() & 0o777, 0o700);
    }

    // Reusing the exact same drop id fails rather than colliding.
    assert!(matches!(
        create_per_drop_cache_subdir(&cache_dir, "drop-100-1"),
        Err(FileDropError::LocalSourceUnavailable { .. })
    ));
    assert!(matches!(
        create_per_drop_cache_subdir(&cache_dir, "../escape"),
        Err(FileDropError::InvalidDropId(_))
    ));

    // Repeated filename ("Screenshot.png") in distinct per-drop subdirs never collides.
    let promised_a = drop_a.join("Screenshot.png");
    let promised_b = drop_b.join("Screenshot.png");
    fs::write(&promised_a, b"first")?;
    fs::write(&promised_b, b"second")?;
    let direct_png = materialize_dropped_image_png(&cache_dir, b"\x89PNGdirect", 1)?;

    cleanup_materialized_drop_paths(&[promised_a.clone(), direct_png.clone(), external_file.clone()], &cache_dir);
    assert!(!promised_a.exists());
    assert!(!drop_a.exists(), "empty per-drop subdir should be removed");
    assert!(!direct_png.exists());
    assert!(promised_b.exists(), "unreferenced drop subdir must remain");
    assert!(external_file.exists(), "files outside drop cache must never be deleted");

    // Zero-duration TTL prunes remaining entries; large TTL keeps fresh entries.
    prune_stale_drop_cache_entries(&cache_dir, Duration::from_secs(3600));
    assert!(promised_b.exists());
    prune_stale_drop_cache_entries(&cache_dir, Duration::ZERO);
    assert!(!drop_b.exists());
    assert!(external_file.exists());
    Ok(())
}

#[test]
fn remote_transfer_size_guard_enforces_limit_across_files_and_nested_directories()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(MAX_REMOTE_DROP_TRANSFER_BYTES, 256 * 1024 * 1024);

    let temp = TempTestDir::create("size-guard")?;
    let nested = temp.path().join("folder/sub");
    fs::create_dir_all(&nested)?;
    let file_a = temp.path().join("a.bin");
    let file_b = nested.join("b.bin");
    fs::write(&file_a, vec![1u8; 40])?;
    fs::write(&file_b, vec![2u8; 30])?;

    let total = validate_local_drop_total_bytes(&[file_a.clone(), temp.path().join("folder")], 100)?;
    assert_eq!(total, 70);

    let err = validate_local_drop_total_bytes(&[file_a, temp.path().join("folder")], 64);
    assert!(matches!(
        err,
        Err(FileDropError::TransferTooLarge {
            size_bytes: 70,
            max_bytes: 64
        })
    ));
    Ok(())
}

#[test]
fn remote_transfer_wall_clock_timeout_kills_wedged_receiver_and_returns_error()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(DEFAULT_REMOTE_DROP_TRANSFER_TIMEOUT >= Duration::from_secs(30));

    let temp = TempTestDir::create("transfer-timeout")?;
    let file = temp.path().join("payload.txt");
    fs::write(&file, b"stuck-transfer-payload")?;
    let staging_root = temp.path().join("staging");
    fs::create_dir_all(&staging_root)?;
    let staging_root_str = staging_root
        .to_str()
        .ok_or("test staging path must be UTF-8")?;

    let started = Instant::now();
    let result = stage_dropped_paths_with_executor_timeout(
        &[file],
        "wedged-host",
        "drop-timeout-1",
        Some(staging_root_str),
        Duration::from_millis(150),
        |_remote_script| {
            let mut cmd = Command::new("/bin/sh");
            // Trailing `; true` forces a forked grandchild (`sleep`) holding stdout/stderr open.
            cmd.arg("-c").arg("sleep 30; true");
            cmd
        },
    );
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(5),
        "wedged transfer should fail promptly after timeout, took {elapsed:?}"
    );
    assert!(
        matches!(
            result,
            Err(FileDropError::TransferFailed { ref host, ref message })
                if host == "wedged-host" && message.contains("timed out")
        ),
        "expected TransferFailed timeout error, got {result:?}"
    );
    Ok(())
}
