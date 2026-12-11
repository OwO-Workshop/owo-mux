use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use owo_mux_app::remote_artifact::{
    MAX_REMOTE_ARTIFACT_BYTES, MAX_REMOTE_ARTIFACT_PATH_BYTES, REMOTE_PROBE_DONE_MARKER,
    RemoteArtifactCache, RemoteArtifactError, RemoteArtifactExistence, RemoteArtifactFetchTracker,
    RemoteArtifactRequest, build_remote_artifact_existence_probe_command,
    build_remote_artifact_fetch_command, build_remote_artifact_ssh_args,
    fetch_remote_artifact_with_executor, parse_remote_artifact_existence_probe_output,
    probe_remote_artifacts_existence_with_executor, resolve_allowlisted_remote_host,
    resolve_remote_artifact_request, select_auto_open_candidate,
};
use owo_mux_core::{
    ArtifactKind, DiscoveredArtifact, DiscoveredArtifactKind, DiscoveredArtifactSource,
    DiscoveredArtifactTarget, HostId, RemoteHostConfig, SessionId,
};

static NEXT_FAKE_HOME_ID: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_FAKE_HOME_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-remote-artifact-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.path)
            && err.kind() != ErrorKind::NotFound
        {
            eprintln!(
                "temp fixture cleanup failed for {}: {err}",
                self.path.display()
            );
        }
    }
}

fn configured_hosts() -> Result<HashMap<HostId, RemoteHostConfig>, Box<dyn std::error::Error>> {
    let mut configs = HashMap::new();
    let devbox = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox-ssh")?;
    configs.insert(devbox.id.clone(), devbox);
    Ok(configs)
}

fn local_sh_executor(
    home_path: PathBuf,
) -> impl Fn(&RemoteHostConfig, &[String]) -> Command + Clone {
    move |_cfg: &RemoteHostConfig, ssh_args: &[String]| {
        let remote_cmd = ssh_args.last().cloned().unwrap_or_default();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(remote_cmd).env("HOME", &home_path);
        cmd
    }
}

fn count_dir_entries(dir: &Path) -> Result<usize, std::io::Error> {
    let mut count = 0usize;
    for entry in fs::read_dir(dir)? {
        let _ = entry?;
        count += 1;
    }
    Ok(count)
}

fn make_discovered_artifact(
    seq: u64,
    source: DiscoveredArtifactSource,
    title: &str,
    target: DiscoveredArtifactTarget,
) -> DiscoveredArtifact {
    let (kind, is_remote_file) = match &target {
        DiscoveredArtifactTarget::Url(_) => (DiscoveredArtifactKind::Url, false),
        DiscoveredArtifactTarget::FilePath(_) => (DiscoveredArtifactKind::Html, true),
        DiscoveredArtifactTarget::RemotePull { .. } => (DiscoveredArtifactKind::RemotePull, true),
    };
    DiscoveredArtifact {
        dedup_key: format!("key-{seq}"),
        session_id: SessionId::new(1),
        host_id: HostId::new("devbox"),
        is_remote_file,
        kind,
        source,
        title: title.to_string(),
        target,
        last_seen_seq: seq,
    }
}

#[test]
fn host_allowlist_resolves_configured_hosts_and_rejects_untrusted_hosts_without_spawning_ssh()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;

    let by_id = resolve_allowlisted_remote_host("devbox", &configs)?;
    assert_eq!(by_id.ssh_alias, "devbox-ssh");

    let by_alias = resolve_allowlisted_remote_host("devbox-ssh", &configs)?;
    assert_eq!(by_alias.id, HostId::new("devbox"));

    let by_case = resolve_allowlisted_remote_host("DEVBOX", &configs)?;
    assert_eq!(by_case.ssh_alias, "devbox-ssh");

    let cache = RemoteArtifactCache::new()?;
    for untrusted in [
        "evil.example.com",
        "-oProxyCommand=id",
        "localhost",
        "local",
        "",
    ] {
        let spawned = AtomicBool::new(false);
        let request = RemoteArtifactRequest::ArtifactPull {
            host: untrusted.to_string(),
            title: Some("Audit Report".into()),
        };
        let result = fetch_remote_artifact_with_executor(
            &request,
            &configs,
            &cache,
            MAX_REMOTE_ARTIFACT_BYTES,
            |_, _| {
                spawned.store(true, Ordering::SeqCst);
                Command::new("false")
            },
        );
        assert_eq!(
            result,
            Err(RemoteArtifactError::UnconfiguredHost {
                host: untrusted.to_string()
            })
        );
        assert!(
            !spawned.load(Ordering::SeqCst),
            "ssh executor must never run for untrusted host {untrusted:?}"
        );
    }
    assert_eq!(count_dir_entries(cache.root_dir())?, 0);
    Ok(())
}

#[test]
fn ssh_args_and_path_quoting_use_control_persist_and_reject_unsafe_or_non_renderable_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let devbox = resolve_allowlisted_remote_host("devbox", &configs)?;

    let plan = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
        host: "devbox".into(),
        remote_path: "~/my docs/it's $(id) `uname`;report.html".into(),
    })?;
    assert!(plan.remote_command.contains("\"$HOME\"/"));
    assert!(
        plan.remote_command
            .contains("'my docs/it'\\''s $(id) `uname`;report.html'")
    );
    assert!(plan.local_filename.ends_with(".html"));

    let ssh_args = build_remote_artifact_ssh_args(devbox, &plan.remote_command);
    assert!(ssh_args.contains(&"ControlMaster=auto".to_string()));
    assert!(ssh_args.iter().any(|arg| arg.starts_with("ControlPath=")));
    assert!(ssh_args.contains(&"BatchMode=yes".to_string()));
    let sep_idx = ssh_args
        .iter()
        .position(|arg| arg == "--")
        .ok_or("missing -- separator in ssh args")?;
    assert_eq!(
        ssh_args.get(sep_idx + 1).map(String::as_str),
        Some("devbox-ssh")
    );
    assert_eq!(
        ssh_args.get(sep_idx + 2).map(String::as_str),
        Some(plan.remote_command.as_str())
    );

    let suffix = ".html";
    let exact_max_path = format!(
        "/{}",
        "a".repeat(MAX_REMOTE_ARTIFACT_PATH_BYTES - 1 - suffix.len())
    ) + suffix;
    assert_eq!(exact_max_path.len(), MAX_REMOTE_ARTIFACT_PATH_BYTES);
    assert!(
        build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: exact_max_path,
        })
        .is_ok()
    );
    let over_max_path = format!(
        "/{}",
        "a".repeat(MAX_REMOTE_ARTIFACT_PATH_BYTES - suffix.len())
    ) + suffix;
    assert_eq!(over_max_path.len(), MAX_REMOTE_ARTIFACT_PATH_BYTES + 1);
    assert!(matches!(
        build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: over_max_path,
        }),
        Err(RemoteArtifactError::InvalidRemotePath { .. })
    ));

    for bad_path in [
        "",
        "relative/report.html",
        "/tmp/dir.html/",
        "~otheruser/report.html",
        "~//etc/report.html",
        "/home/user/.ssh/id_rsa",
        "/etc/passwd",
        "/workspace/src/main.rs",
        "/workspace/bad\nname.html",
    ] {
        let err = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: bad_path.to_string(),
        })
        .err();
        assert!(
            matches!(err, Some(RemoteArtifactError::InvalidRemotePath { .. })),
            "expected InvalidRemotePath for {bad_path:?}, got {err:?}"
        );
    }
    Ok(())
}

#[test]
fn artifact_pull_prefers_safe_name_falls_back_to_latest_and_handles_missing_and_error_states()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let fake_home = TempDirGuard::new("pull-home")?;
    let artifact_dir = fake_home.path.join("context/artifacts");
    fs::create_dir_all(&artifact_dir)?;
    fs::write(
        artifact_dir.join("q4-audit.html"),
        b"<html><body>Q4 Audit Named</body></html>",
    )?;
    fs::write(
        artifact_dir.join("latest.html"),
        b"<html><body>Latest Pointer</body></html>",
    )?;

    let cache = RemoteArtifactCache::new()?;
    let run_remote_sh = local_sh_executor(fake_home.path.clone());

    let named = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Q4 Audit!".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(named.resolved_artifact.kind(), ArtifactKind::LocalHtmlFile);
    assert_eq!(
        fs::read_to_string(&named.local_path)?,
        "<html><body>Q4 Audit Named</body></html>"
    );

    let fallback = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Older Missing Title".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(
        fs::read_to_string(&fallback.local_path)?,
        "<html><body>Latest Pointer</body></html>"
    );

    let entries_before_failures = count_dir_entries(cache.root_dir())?;
    assert_eq!(entries_before_failures, 2);

    fs::remove_file(artifact_dir.join("latest.html"))?;
    let missing = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Still Missing".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    );
    assert_eq!(
        missing,
        Err(RemoteArtifactError::RemoteNotFound {
            host: "devbox".into(),
            target: "devbox:~/.owo/artifacts/still-missing.html".into(),
        })
    );

    fs::write(artifact_dir.join("empty.html"), b"")?;
    let empty_err = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Empty".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh,
    );
    assert!(matches!(
        empty_err,
        Err(RemoteArtifactError::InvalidFetchedArtifact { .. })
    ));

    let ssh_fail = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Boom".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        |_cfg, _args| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg("echo 'Permission denied' >&2; exit 255");
            cmd
        },
    );
    assert_eq!(
        ssh_fail,
        Err(RemoteArtifactError::SshFailed {
            host: "devbox".into(),
            stderr: "Permission denied".into(),
        })
    );
    assert_eq!(
        count_dir_entries(cache.root_dir())?,
        entries_before_failures,
        "failed fetches must not leak fetch-* directories"
    );
    Ok(())
}

#[test]
fn remote_file_pull_enforces_size_cap_boundaries_0700_permissions_injection_safety_and_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(MAX_REMOTE_ARTIFACT_BYTES, 32 * 1024 * 1024);
    let configs = configured_hosts()?;
    let fake_home = TempDirGuard::new("file-home")?;
    let tricky_dir = fake_home.path.join("dir with spaces");
    fs::create_dir_all(&tricky_dir)?;
    let tricky_svg = tricky_dir.join("it's $(touch pwned).svg");
    fs::write(
        &tricky_svg,
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><text>ok</text></svg>",
    )?;

    let exact_limit_pdf = fake_home.path.join("exact.pdf");
    let over_limit_pdf = fake_home.path.join("over.pdf");
    let test_limit: usize = 2048;
    let mut exact_bytes = b"%PDF-1.7\n".to_vec();
    exact_bytes.resize(test_limit, b'A');
    fs::write(&exact_limit_pdf, &exact_bytes)?;
    let mut over_bytes = exact_bytes.clone();
    over_bytes.push(b'Z');
    fs::write(&over_limit_pdf, &over_bytes)?;

    let cache_root: PathBuf;
    {
        let cache = RemoteArtifactCache::new()?;
        cache_root = cache.root_dir().to_path_buf();
        let dir_mode = fs::metadata(&cache_root)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let run_remote_sh = local_sh_executor(fake_home.path.clone());

        let fetched_svg = fetch_remote_artifact_with_executor(
            &RemoteArtifactRequest::RemoteFile {
                host: "devbox".into(),
                remote_path: "~/dir with spaces/it's $(touch pwned).svg".into(),
            },
            &configs,
            &cache,
            test_limit,
            run_remote_sh.clone(),
        )?;
        assert_eq!(fetched_svg.resolved_artifact.badge_label(), "SVG");
        let file_mode = fs::metadata(&fetched_svg.local_path)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert!(
            !fake_home.path.join("pwned").exists(),
            "shell metacharacters in remote filename must never execute"
        );

        let fetched_exact = fetch_remote_artifact_with_executor(
            &RemoteArtifactRequest::RemoteFile {
                host: "devbox".into(),
                remote_path: exact_limit_pdf.to_string_lossy().into_owned(),
            },
            &configs,
            &cache,
            test_limit,
            run_remote_sh.clone(),
        )?;
        assert_eq!(fetched_exact.bytes_fetched, test_limit);
        assert_eq!(fetched_exact.resolved_artifact.badge_label(), "PDF");

        let count_before_over = count_dir_entries(&cache_root)?;
        let over_err = fetch_remote_artifact_with_executor(
            &RemoteArtifactRequest::RemoteFile {
                host: "devbox".into(),
                remote_path: over_limit_pdf.to_string_lossy().into_owned(),
            },
            &configs,
            &cache,
            test_limit,
            run_remote_sh,
        );
        assert_eq!(
            over_err,
            Err(RemoteArtifactError::TransferLimitExceeded {
                host: "devbox".into(),
                limit_bytes: test_limit,
            })
        );
        assert_eq!(count_dir_entries(&cache_root)?, count_before_over);
    }

    assert!(
        !cache_root.exists(),
        "RemoteArtifactCache::drop must delete its 0700 temp directory"
    );

    let explicit_cache = RemoteArtifactCache::new()?;
    let explicit_root = explicit_cache.root_dir().to_path_buf();
    assert!(explicit_root.exists());
    explicit_cache.cleanup();
    assert!(
        !explicit_root.exists(),
        "RemoteArtifactCache::cleanup must delete its 0700 temp directory immediately"
    );
    Ok(())
}

#[test]
fn fetch_tracker_suppresses_stale_completions_and_clears_loading_on_invalidate() {
    let mut tracker = RemoteArtifactFetchTracker::new();
    assert_eq!(tracker.in_flight_label(), None);

    let gen1 = tracker.begin_fetch("Pulling 'Audit' from devbox…");
    assert_eq!(
        tracker.in_flight_label(),
        Some("Pulling 'Audit' from devbox…")
    );

    let gen2 = tracker.begin_fetch("Pulling 'Diagram' from devbox…");
    assert!(gen2 > gen1);
    assert!(!tracker.finish_if_current(gen1));
    assert_eq!(
        tracker.in_flight_label(),
        Some("Pulling 'Diagram' from devbox…")
    );

    assert!(tracker.finish_if_current(gen2));
    assert_eq!(tracker.in_flight_label(), None);

    let gen3 = tracker.begin_fetch("Pulling 'Report' from devbox…");
    tracker.invalidate();
    assert_eq!(tracker.in_flight_label(), None);
    assert!(!tracker.finish_if_current(gen3));
}

#[test]
fn auto_open_watermark_requires_enabled_visible_explicit_block_and_ignores_prior_items() {
    let old_block = make_discovered_artifact(
        2,
        DiscoveredArtifactSource::ArtifactBlock,
        "Old Audit",
        DiscoveredArtifactTarget::RemotePull {
            host: "devbox".into(),
        },
    );
    let plain_url = make_discovered_artifact(
        3,
        DiscoveredArtifactSource::Text,
        "example.com",
        DiscoveredArtifactTarget::Url("https://example.com".into()),
    );
    let new_block = make_discovered_artifact(
        4,
        DiscoveredArtifactSource::ArtifactBlock,
        "Fresh Report",
        DiscoveredArtifactTarget::RemotePull {
            host: "devbox".into(),
        },
    );
    let hidden_block = make_discovered_artifact(
        5,
        DiscoveredArtifactSource::ArtifactBlock,
        "Hidden Report",
        DiscoveredArtifactTarget::RemotePull {
            host: "devbox".into(),
        },
    );

    let mut watermark = 0u64;
    assert_eq!(
        select_auto_open_candidate(
            false,
            true,
            &mut watermark,
            2,
            std::slice::from_ref(&old_block)
        ),
        None
    );
    assert_eq!(watermark, 2);

    assert_eq!(
        select_auto_open_candidate(
            true,
            true,
            &mut watermark,
            2,
            std::slice::from_ref(&old_block)
        ),
        None
    );

    assert_eq!(
        select_auto_open_candidate(
            true,
            true,
            &mut watermark,
            3,
            &[plain_url.clone(), old_block.clone()]
        ),
        None
    );
    assert_eq!(watermark, 3);

    let visible_items = [new_block.clone(), plain_url, old_block];
    let picked = select_auto_open_candidate(true, true, &mut watermark, 4, &visible_items);
    assert_eq!(picked.map(|item| item.title.as_str()), Some("Fresh Report"));
    assert_eq!(watermark, 4);

    assert_eq!(
        select_auto_open_candidate(
            true,
            false,
            &mut watermark,
            5,
            std::slice::from_ref(&hidden_block)
        ),
        None
    );
    assert_eq!(watermark, 5);

    assert_eq!(
        select_auto_open_candidate(true, true, &mut watermark, 5, &[hidden_block]),
        None
    );
}

#[test]
fn remote_file_normalizes_home_env_vars_and_artifact_pull_resolves_symlinks_and_keeps_multi_open_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let fake_home = TempDirGuard::new("symlink-home")?;
    let artifact_dir = fake_home.path.join("context/artifacts");
    fs::create_dir_all(&artifact_dir)?;
    fs::write(
        artifact_dir.join("first-audit.html"),
        b"<html><body>First Audit</body></html>",
    )?;
    fs::write(
        artifact_dir.join("second-plan.html"),
        b"<html><body>Second Plan</body></html>",
    )?;
    std::os::unix::fs::symlink("second-plan.html", artifact_dir.join("latest.html"))?;

    let home_plan = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
        host: "devbox".into(),
        remote_path: "$HOME/context/artifacts/first-audit.html".into(),
    })?;
    assert!(
        home_plan
            .remote_command
            .contains("\"$HOME\"/'context/artifacts/first-audit.html'")
    );
    assert_eq!(
        home_plan.display_target,
        "devbox:~/context/artifacts/first-audit.html"
    );

    let braced_plan = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
        host: "devbox".into(),
        remote_path: "${HOME}/context/artifacts/second-plan.html".into(),
    })?;
    assert!(
        braced_plan
            .remote_command
            .contains("\"$HOME\"/'context/artifacts/second-plan.html'")
    );

    let cache = RemoteArtifactCache::new()?;
    let run_remote_sh = local_sh_executor(fake_home.path.clone());

    let first = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: "$HOME/context/artifacts/first-audit.html".into(),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    let second = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Unmatched Title Uses Symlink Latest".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;

    assert_eq!(
        fs::read_to_string(&first.local_path)?,
        "<html><body>First Audit</body></html>"
    );
    assert_eq!(
        fs::read_to_string(&second.local_path)?,
        "<html><body>Second Plan</body></html>"
    );
    assert!(first.local_path.exists());
    assert!(second.local_path.exists());
    assert_ne!(first.fetch_dir, second.fetch_dir);

    fs::remove_file(artifact_dir.join("second-plan.html"))?;
    let dangling = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: None,
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh,
    );
    assert_eq!(
        dangling,
        Err(RemoteArtifactError::RemoteNotFound {
            host: "devbox".into(),
            target: "devbox:~/.owo/artifacts/latest.html".into(),
        })
    );

    let root = cache.root_dir().to_path_buf();
    cache.cleanup();
    assert!(!root.exists());
    Ok(())
}

#[test]
fn batched_remote_existence_probe_quotes_metacharacters_parses_safely_and_executes_with_sh()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let fake_home = TempDirGuard::new("probe-home")?;
    let artifact_dir = fake_home.path.join("context/artifacts");
    let tricky_dir = fake_home.path.join("dir with spaces");
    fs::create_dir_all(&artifact_dir)?;
    fs::create_dir_all(&tricky_dir)?;

    let existing_named = artifact_dir.join("q4-audit.html");
    let latest_file = artifact_dir.join("latest.html");
    let tricky_file = tricky_dir.join("it's $(touch pwned) `uname`.html");
    let recreate_target = fake_home.path.join("recreated.html");
    fs::write(&existing_named, b"<html>Q4</html>")?;
    fs::write(&tricky_file, b"<html>Safe</html>")?;

    let requests = vec![
        RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: "~/dir with spaces/it's $(touch pwned) `uname`.html".into(),
        },
        RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: recreate_target.to_string_lossy().into_owned(),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Q4 Audit!".into()),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Other Missing Title".into()),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: None,
        },
    ];

    let script = build_remote_artifact_existence_probe_command(&requests)?;
    assert!(
        script.contains("'dir with spaces/it'\\''s $(touch pwned) `uname`.html'"),
        "probe script must POSIX-single-quote metacharacters: {script}"
    );
    assert!(script.contains(REMOTE_PROBE_DONE_MARKER));

    let invalid_err =
        build_remote_artifact_existence_probe_command(&[RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: "relative/unsafe.html".into(),
        }]);
    assert!(matches!(
        invalid_err,
        Err(RemoteArtifactError::InvalidRemotePath { .. })
    ));

    assert_eq!(
        parse_remote_artifact_existence_probe_output(
            &format!("0\tEXISTS\n1\tMISSING\n2\tGARBAGE\n{REMOTE_PROBE_DONE_MARKER}\n"),
            4,
        ),
        vec![
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Missing),
            None,
            None,
        ]
    );
    assert_eq!(
        parse_remote_artifact_existence_probe_output("0\tMISSING\n1\tEXISTS\n", 2),
        vec![None, None],
        "truncated output without done marker must never mark any target missing"
    );
    assert_eq!(
        parse_remote_artifact_existence_probe_output(
            &format!("0\tEXISTS\n0\tMISSING\n{REMOTE_PROBE_DONE_MARKER}\n"),
            1,
        ),
        vec![None],
        "conflicting duplicate index must never mark target missing"
    );
    assert_eq!(
        parse_remote_artifact_existence_probe_output("ssh: connect to host timed out\n", 2),
        vec![None, None]
    );

    let run_remote_sh = local_sh_executor(fake_home.path.clone());
    let first_probe = probe_remote_artifacts_existence_with_executor(
        "devbox",
        &requests,
        &configs,
        run_remote_sh.clone(),
    )?;
    assert!(
        !fake_home.path.join("pwned").exists(),
        "shell metacharacters in probe path must never execute"
    );
    assert_eq!(
        first_probe,
        vec![
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Missing),
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Missing),
            Some(RemoteArtifactExistence::Missing),
        ]
    );

    fs::write(&recreate_target, b"<html>Back again</html>")?;
    fs::write(&latest_file, b"<html>Latest</html>")?;
    let second_probe = probe_remote_artifacts_existence_with_executor(
        "devbox",
        &requests,
        &configs,
        run_remote_sh,
    )?;
    assert_eq!(
        second_probe,
        vec![
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Exists),
        ]
    );

    let ssh_fail = probe_remote_artifacts_existence_with_executor(
        "devbox",
        &requests,
        &configs,
        |_cfg, _args| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c")
                .arg("printf '0\\tMISSING\\n'; echo 'Connection refused' >&2; exit 255");
            cmd
        },
    );
    assert_eq!(
        ssh_fail,
        Err(RemoteArtifactError::SshFailed {
            host: "devbox".into(),
            stderr: "Connection refused".into(),
        })
    );

    let spawned_untrusted = AtomicBool::new(false);
    let untrusted_err = probe_remote_artifacts_existence_with_executor(
        "evil.example.com",
        &requests,
        &configs,
        |_, _| {
            spawned_untrusted.store(true, Ordering::SeqCst);
            Command::new("false")
        },
    );
    assert_eq!(
        untrusted_err,
        Err(RemoteArtifactError::UnconfiguredHost {
            host: "evil.example.com".into(),
        })
    );
    assert!(!spawned_untrusted.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn remote_pull_falls_back_to_session_allowlisted_host_when_alias_is_unconfigured()
-> Result<(), Box<dyn std::error::Error>> {
    let mut configs = configured_hosts()?;
    let prod = RemoteHostConfig::new(HostId::new("prod"), "Prod Box", "prod-ssh")?;
    configs.insert(prod.id.clone(), prod);

    let prod_request = RemoteArtifactRequest::ArtifactPull {
        host: "prod".into(),
        title: Some("Prod Report".into()),
    };
    let (primary_wins, primary_resolved) =
        resolve_remote_artifact_request(&prod_request, Some("devbox"), &configs)?;
    assert_eq!(primary_wins.id, HostId::new("prod"));
    assert_eq!(primary_wins.ssh_alias, "prod-ssh");
    assert_eq!(primary_resolved.requested_host(), "prod");

    let unknown_request = RemoteArtifactRequest::ArtifactPull {
        host: "unknown-box".into(),
        title: Some("Unknown".into()),
    };
    assert_eq!(
        resolve_remote_artifact_request(&unknown_request, Some("local"), &configs),
        Err(RemoteArtifactError::UnconfiguredHost {
            host: "unknown-box".into(),
        })
    );
    assert_eq!(
        resolve_remote_artifact_request(&unknown_request, None, &configs),
        Err(RemoteArtifactError::UnconfiguredHost {
            host: "unknown-box".into(),
        })
    );
    for rejected in ["", "   ", "-oProxyCommand=id"] {
        let bad_req = RemoteArtifactRequest::ArtifactPull {
            host: rejected.into(),
            title: Some("Rejected".into()),
        };
        assert_eq!(
            resolve_remote_artifact_request(&bad_req, Some("devbox"), &configs),
            Err(RemoteArtifactError::UnconfiguredHost {
                host: rejected.into(),
            })
        );
    }

    let raw_request = RemoteArtifactRequest::ArtifactPull {
        host: "devbox-hostname".into(),
        title: Some("owo-mux \u{2014} Audits".into()),
    };
    let (resolved_cfg, resolved_request) =
        resolve_remote_artifact_request(&raw_request, Some("devbox"), &configs)?;
    assert_eq!(resolved_cfg.id, HostId::new("devbox"));
    assert_eq!(resolved_cfg.ssh_alias, "devbox-ssh");
    assert_eq!(
        resolved_request,
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("owo-mux \u{2014} Audits".into()),
        }
    );

    let fake_home = TempDirGuard::new("fallback-pull-home")?;
    let artifact_dir = fake_home.path.join("context/artifacts");
    fs::create_dir_all(&artifact_dir)?;
    fs::write(
        artifact_dir.join("owo-mux-audits.html"),
        b"<html><body>Audits Via Session Fallback</body></html>",
    )?;

    let cache = RemoteArtifactCache::new()?;
    let run_remote_sh = local_sh_executor(fake_home.path.clone());
    let fetched = fetch_remote_artifact_with_executor(
        &resolved_request,
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        |cfg, ssh_args| {
            assert_eq!(cfg.ssh_alias, "devbox-ssh");
            assert!(ssh_args.contains(&"devbox-ssh".to_string()));
            run_remote_sh(cfg, ssh_args)
        },
    )?;
    assert_eq!(
        fs::read_to_string(&fetched.local_path)?,
        "<html><body>Audits Via Session Fallback</body></html>"
    );
    assert_eq!(
        fetched.display_target,
        "devbox:~/.owo/artifacts/owo-mux-audits.html"
    );
    Ok(())
}

#[test]
fn artifact_pull_prefers_owo_artifacts_over_legacy_context_artifacts_for_fetch_and_probe()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let fake_home = TempDirGuard::new("owo-precedence-home")?;
    let owo_dir = fake_home.path.join(".owo/artifacts");
    let legacy_dir = fake_home.path.join("context/artifacts");
    fs::create_dir_all(&owo_dir)?;
    fs::create_dir_all(&legacy_dir)?;

    fs::write(
        owo_dir.join("q4-audit.html"),
        b"<html><body>From Owo Store</body></html>",
    )?;
    fs::write(
        legacy_dir.join("q4-audit.html"),
        b"<html><body>From Legacy Store</body></html>",
    )?;
    fs::write(
        owo_dir.join("only-owo.html"),
        b"<html><body>Only Owo</body></html>",
    )?;
    fs::write(
        legacy_dir.join("only-legacy.html"),
        b"<html><body>Only Legacy</body></html>",
    )?;
    fs::write(
        owo_dir.join("latest.html"),
        b"<html><body>Latest Owo</body></html>",
    )?;
    fs::write(
        legacy_dir.join("latest.html"),
        b"<html><body>Latest Legacy</body></html>",
    )?;

    let cache = RemoteArtifactCache::new()?;
    let run_remote_sh = local_sh_executor(fake_home.path.clone());

    let preferred = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Q4 Audit".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(
        fs::read_to_string(&preferred.local_path)?,
        "<html><body>From Owo Store</body></html>"
    );
    assert_eq!(
        preferred.display_target,
        "devbox:~/.owo/artifacts/q4-audit.html"
    );

    let legacy_named = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Only Legacy".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(
        fs::read_to_string(&legacy_named.local_path)?,
        "<html><body>Only Legacy</body></html>"
    );

    let latest_owo = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: None,
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(
        fs::read_to_string(&latest_owo.local_path)?,
        "<html><body>Latest Owo</body></html>"
    );

    fs::remove_file(owo_dir.join("latest.html"))?;
    let latest_legacy = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: None,
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh.clone(),
    )?;
    assert_eq!(
        fs::read_to_string(&latest_legacy.local_path)?,
        "<html><body>Latest Legacy</body></html>"
    );

    fs::remove_file(legacy_dir.join("latest.html"))?;
    let probe_requests = vec![
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Only Owo".into()),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Only Legacy".into()),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: Some("Nowhere".into()),
        },
        RemoteArtifactRequest::ArtifactPull {
            host: "devbox".into(),
            title: None,
        },
    ];
    let statuses = probe_remote_artifacts_existence_with_executor(
        "devbox",
        &probe_requests,
        &configs,
        run_remote_sh,
    )?;
    assert_eq!(
        statuses,
        vec![
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Exists),
            Some(RemoteArtifactExistence::Missing),
            Some(RemoteArtifactExistence::Missing),
        ]
    );
    Ok(())
}
