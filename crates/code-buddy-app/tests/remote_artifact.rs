use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use code_buddy_app::remote_artifact::{
    MAX_REMOTE_ARTIFACT_BYTES, RemoteArtifactCache, RemoteArtifactError,
    RemoteArtifactFetchTracker, RemoteArtifactRequest, build_remote_artifact_fetch_command,
    build_remote_artifact_ssh_args, fetch_remote_artifact_with_executor,
    resolve_allowlisted_remote_host, select_auto_open_candidate,
};
use code_buddy_core::{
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
            "code-buddy-remote-artifact-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn configured_hosts() -> Result<HashMap<HostId, RemoteHostConfig>, Box<dyn std::error::Error>> {
    let mut configs = HashMap::new();
    let mini = RemoteHostConfig::new(HostId::new("mini"), "Mac mini", "mini-tailscale")?;
    configs.insert(mini.id.clone(), mini);
    Ok(configs)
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
        host_id: HostId::new("mini"),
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

    let by_id = resolve_allowlisted_remote_host("mini", &configs)?;
    assert_eq!(by_id.ssh_alias, "mini-tailscale");

    let by_alias = resolve_allowlisted_remote_host("mini-tailscale", &configs)?;
    assert_eq!(by_alias.id, HostId::new("mini"));

    let by_case = resolve_allowlisted_remote_host("MINI", &configs)?;
    assert_eq!(by_case.ssh_alias, "mini-tailscale");

    let cache = RemoteArtifactCache::new()?;
    for untrusted in [
        "evil.example.com",
        "-oProxyCommand=id",
        "localhost",
        "mbp",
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
    Ok(())
}

#[test]
fn ssh_args_and_path_quoting_use_control_persist_and_reject_unsafe_or_non_renderable_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let configs = configured_hosts()?;
    let mini = resolve_allowlisted_remote_host("mini", &configs)?;

    let plan = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
        host: "mini".into(),
        remote_path: "~/my docs/it's $(id) `uname`;report.html".into(),
    })?;
    assert!(plan.remote_command.contains("\"$HOME\"/"));
    assert!(
        plan.remote_command
            .contains("'my docs/it'\\''s $(id) `uname`;report.html'")
    );
    assert!(plan.local_filename.ends_with(".html"));

    let ssh_args = build_remote_artifact_ssh_args(mini, &plan.remote_command);
    assert!(ssh_args.contains(&"ControlMaster=no".to_string()));
    assert!(ssh_args.iter().any(|arg| arg.starts_with("ControlPath=")));
    assert!(ssh_args.contains(&"BatchMode=yes".to_string()));
    let sep_idx = ssh_args
        .iter()
        .position(|arg| arg == "--")
        .ok_or("missing -- separator in ssh args")?;
    assert_eq!(
        ssh_args.get(sep_idx + 1).map(String::as_str),
        Some("mini-tailscale")
    );
    assert_eq!(
        ssh_args.get(sep_idx + 2).map(String::as_str),
        Some(plan.remote_command.as_str())
    );

    for bad_path in [
        "",
        "relative/report.html",
        "~otheruser/report.html",
        "~//etc/report.html",
        "/Users/dev/.ssh/id_rsa",
        "/etc/passwd",
        "/Volumes/Tabletop/src/main.rs",
        "/Volumes/Tabletop/bad\nname.html",
    ] {
        let err = build_remote_artifact_fetch_command(&RemoteArtifactRequest::RemoteFile {
            host: "mini".into(),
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
fn artifact_pull_prefers_safe_name_falls_back_to_latest_and_handles_missing_files()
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
    let home_path = fake_home.path.clone();
    let run_remote_sh = move |_cfg: &RemoteHostConfig, ssh_args: &[String]| {
        let remote_cmd = ssh_args.last().cloned().unwrap_or_default();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(remote_cmd).env("HOME", &home_path);
        cmd
    };

    let named = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "mini".into(),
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
            host: "mini".into(),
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

    fs::remove_file(artifact_dir.join("latest.html"))?;
    let missing = fetch_remote_artifact_with_executor(
        &RemoteArtifactRequest::ArtifactPull {
            host: "mini".into(),
            title: Some("Still Missing".into()),
        },
        &configs,
        &cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        run_remote_sh,
    );
    assert!(matches!(
        missing,
        Err(RemoteArtifactError::RemoteNotFound { .. })
    ));
    Ok(())
}

#[test]
fn remote_file_pull_enforces_size_cap_boundaries_0700_permissions_injection_safety_and_drop_cleanup()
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

        let home_path = fake_home.path.clone();
        let run_remote_sh = move |_cfg: &RemoteHostConfig, ssh_args: &[String]| {
            let remote_cmd = ssh_args.last().cloned().unwrap_or_default();
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(remote_cmd).env("HOME", &home_path);
            cmd
        };

        let fetched_svg = fetch_remote_artifact_with_executor(
            &RemoteArtifactRequest::RemoteFile {
                host: "mini".into(),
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
                host: "mini".into(),
                remote_path: exact_limit_pdf.to_string_lossy().into_owned(),
            },
            &configs,
            &cache,
            test_limit,
            run_remote_sh.clone(),
        )?;
        assert_eq!(fetched_exact.bytes_fetched, test_limit);
        assert_eq!(fetched_exact.resolved_artifact.badge_label(), "PDF");

        let over_err = fetch_remote_artifact_with_executor(
            &RemoteArtifactRequest::RemoteFile {
                host: "mini".into(),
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
                host: "mini".into(),
                limit_bytes: test_limit,
            })
        );
    }

    assert!(
        !cache_root.exists(),
        "RemoteArtifactCache::drop must delete its 0700 temp directory"
    );
    Ok(())
}

#[test]
fn fetch_tracker_suppresses_stale_completions_and_clears_loading_on_invalidate() {
    let mut tracker = RemoteArtifactFetchTracker::new();
    assert_eq!(tracker.in_flight_label(), None);

    let gen1 = tracker.begin_fetch("Fetching 'Audit' from mini...");
    assert_eq!(
        tracker.in_flight_label(),
        Some("Fetching 'Audit' from mini...")
    );

    let gen2 = tracker.begin_fetch("Fetching 'Diagram' from mini...");
    assert!(gen2 > gen1);
    assert!(!tracker.finish_if_current(gen1));
    assert_eq!(
        tracker.in_flight_label(),
        Some("Fetching 'Diagram' from mini...")
    );

    assert!(tracker.finish_if_current(gen2));
    assert_eq!(tracker.in_flight_label(), None);

    let gen3 = tracker.begin_fetch("Fetching 'Report' from mini...");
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
            host: "mini".into(),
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
            host: "mini".into(),
        },
    );
    let hidden_block = make_discovered_artifact(
        5,
        DiscoveredArtifactSource::ArtifactBlock,
        "Hidden Report",
        DiscoveredArtifactTarget::RemotePull {
            host: "mini".into(),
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
