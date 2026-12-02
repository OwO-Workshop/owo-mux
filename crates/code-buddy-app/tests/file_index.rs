use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use code_buddy_app::file_index::{
    FALLBACK_WALK_MAX_DEPTH, FILE_INDEX_CACHE_TTL, FileCacheStatus, FileIndexCache,
    MAX_INDEX_OUTPUT_BYTES, MAX_INDEXED_FILES, WorkspaceFileIndex, build_remote_file_index_command,
    build_remote_file_index_ssh_args, index_local_workspace, index_remote_workspace,
    is_local_artifact_previewable, join_workspace_path, parse_nul_delimited_paths,
    walk_local_directory_bounded,
};
use code_buddy_core::{HostId, RemoteHostConfig};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TempWorkspaceDir {
    path: PathBuf,
}

impl TempWorkspaceDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "code-buddy-file-index-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempWorkspaceDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn parse_nul_delimited_paths_strips_dot_slash_respects_file_cap_and_drops_partial_tail() {
    let raw = b"./src/main.rs\0crates/core/src/lib.rs\0\0README.md\0";
    let parsed = parse_nul_delimited_paths(raw, MAX_INDEXED_FILES, false);
    assert_eq!(
        parsed.files,
        vec![
            "src/main.rs".to_string(),
            "crates/core/src/lib.rs".to_string(),
            "README.md".to_string(),
        ]
    );
    assert!(!parsed.truncated);

    let capped = parse_nul_delimited_paths(raw, 2, false);
    assert_eq!(capped.files.len(), 2);
    assert!(capped.truncated);

    let cut_mid_path = b"a.rs\0b.rs\0src/incompl";
    let truncated = parse_nul_delimited_paths(cut_mid_path, MAX_INDEXED_FILES, true);
    assert_eq!(
        truncated.files,
        vec!["a.rs".to_string(), "b.rs".to_string()]
    );
    assert!(truncated.truncated);

    const {
        assert!(MAX_INDEXED_FILES == 10_000);
        assert!(MAX_INDEX_OUTPUT_BYTES == 1_048_576);
        assert!(FALLBACK_WALK_MAX_DEPTH == 4);
    }
}

#[test]
fn walk_local_directory_bounded_skips_ignored_dirs_and_enforces_depth_and_count_limits()
-> TestResult {
    let workspace = TempWorkspaceDir::new("non-git-walk")?;
    fs::write(workspace.path.join("README.md"), "root")?;
    fs::create_dir_all(workspace.path.join("a/b/c"))?;
    fs::write(workspace.path.join("a/b/c/depth4.txt"), "ok")?;
    fs::create_dir_all(workspace.path.join("a/b/c/d"))?;
    fs::write(workspace.path.join("a/b/c/d/depth5.txt"), "too-deep")?;

    for skipped in [".git", "target", "node_modules"] {
        fs::create_dir_all(workspace.path.join(skipped))?;
        fs::write(workspace.path.join(skipped).join("ignored.txt"), "skip")?;
    }

    let walked =
        walk_local_directory_bounded(&workspace.path, FALLBACK_WALK_MAX_DEPTH, MAX_INDEXED_FILES)
            .map_err(std::io::Error::other)?;

    assert!(!walked.truncated);
    assert!(walked.files.contains(&"README.md".to_string()));
    assert!(walked.files.contains(&"a/b/c/depth4.txt".to_string()));
    assert!(!walked.files.contains(&"a/b/c/d/depth5.txt".to_string()));
    assert!(walked.files.iter().all(|path| !path.starts_with(".git/")
        && !path.starts_with("target/")
        && !path.starts_with("node_modules/")));

    let capped = walk_local_directory_bounded(&workspace.path, FALLBACK_WALK_MAX_DEPTH, 1)
        .map_err(std::io::Error::other)?;
    assert_eq!(capped.files.len(), 1);
    assert!(capped.truncated);

    let via_local_indexer =
        index_local_workspace(&workspace.path).map_err(std::io::Error::other)?;
    assert!(via_local_indexer.files.contains(&"README.md".to_string()));
    assert!(
        via_local_indexer
            .files
            .contains(&"a/b/c/depth4.txt".to_string())
    );
    Ok(())
}

#[test]
fn index_local_workspace_uses_git_ls_files_and_respects_gitignore() -> TestResult {
    let workspace = TempWorkspaceDir::new("git-repo")?;
    let init_status = Command::new("git")
        .arg("-C")
        .arg(&workspace.path)
        .arg("init")
        .arg("-q")
        .stdin(Stdio::null())
        .status()?;
    assert!(init_status.success());

    fs::write(workspace.path.join(".gitignore"), "*.log\nignored_dir/\n")?;
    fs::create_dir_all(workspace.path.join("src"))?;
    fs::write(workspace.path.join("src/app.rs"), "fn main() {}")?;
    fs::write(workspace.path.join("debug.log"), "secret")?;
    fs::create_dir_all(workspace.path.join("ignored_dir"))?;
    fs::write(workspace.path.join("ignored_dir/nope.txt"), "skip")?;

    let indexed = index_local_workspace(&workspace.path).map_err(std::io::Error::other)?;
    assert!(!indexed.truncated);
    assert!(indexed.files.contains(&"src/app.rs".to_string()));
    assert!(indexed.files.contains(&".gitignore".to_string()));
    assert!(!indexed.files.contains(&"debug.log".to_string()));
    assert!(!indexed.files.contains(&"ignored_dir/nope.txt".to_string()));
    Ok(())
}

#[test]
fn remote_file_index_command_quotes_root_bounds_bytes_and_reuses_control_master() -> TestResult {
    let remote_root = "/Volumes/Tabletop/Office/my'repo";
    let cmd = build_remote_file_index_command(remote_root);
    assert!(cmd.contains(&code_buddy_core::shell_single_quote(remote_root)));
    assert!(cmd.contains("'/Volumes/Tabletop/Office/my'\\''repo'"));
    assert!(cmd.contains("git ls-files --cached --others --exclude-standard -z"));
    assert!(cmd.contains("find . -maxdepth 4"));
    assert!(cmd.contains("head -c 1048576"));

    let config = RemoteHostConfig::new(HostId::new("mini"), "Mac mini", "mini")?;
    let ssh_args = build_remote_file_index_ssh_args("mini", Some(&config), remote_root);
    assert!(ssh_args.contains(&"ControlMaster=no".to_string()));
    assert!(ssh_args.iter().any(|arg| arg.starts_with("ControlPath=")));
    assert!(ssh_args.contains(&"BatchMode=yes".to_string()));
    assert_eq!(ssh_args.last().map(String::as_str), Some(cmd.as_str()));
    Ok(())
}

#[test]
fn file_index_cache_enforces_30s_ttl_stale_while_revalidate_and_generation_cancellation() {
    let mut cache = FileIndexCache::new();
    let key = (HostId::new("mbp"), "/repo".to_string());
    let start = Instant::now();

    assert_eq!(cache.lookup(&key, start), (FileCacheStatus::Miss, None));

    let gen1 = cache.bump_generation();
    let gen2 = cache.bump_generation();
    assert_ne!(gen1, gen2);

    let sample = WorkspaceFileIndex {
        files: vec!["src/lib.rs".into()],
        truncated: false,
    };
    assert!(
        !cache.insert_if_generation_matches(gen1, key.clone(), sample.clone(), start),
        "stale generation result must be discarded"
    );
    assert_eq!(cache.lookup(&key, start), (FileCacheStatus::Miss, None));

    assert!(cache.insert_if_generation_matches(gen2, key.clone(), sample.clone(), start));

    let before_ttl = start + FILE_INDEX_CACHE_TTL - Duration::from_secs(1);
    assert_eq!(
        cache.lookup(&key, before_ttl),
        (FileCacheStatus::Fresh, Some(&sample))
    );

    let at_ttl = start + FILE_INDEX_CACHE_TTL;
    assert_eq!(
        cache.lookup(&key, at_ttl),
        (FileCacheStatus::Stale, Some(&sample))
    );
}

#[test]
fn path_join_and_artifact_preview_extensions_handle_edge_cases() {
    assert_eq!(
        join_workspace_path("/Volumes/Tabletop/Office/code-buddy", "src/lib.rs"),
        "/Volumes/Tabletop/Office/code-buddy/src/lib.rs"
    );
    assert_eq!(
        join_workspace_path("/Volumes/Tabletop/Office/code-buddy/", "./src/lib.rs"),
        "/Volumes/Tabletop/Office/code-buddy/src/lib.rs"
    );
    assert_eq!(join_workspace_path("/", "etc/hosts"), "/etc/hosts");

    assert!(is_local_artifact_previewable("dist/index.html"));
    assert!(is_local_artifact_previewable("page.HTM"));
    assert!(is_local_artifact_previewable("icons/logo.svg"));
    assert!(is_local_artifact_previewable("pkg/module.wasm"));
    assert!(!is_local_artifact_previewable("src/main.rs"));
    assert!(!is_local_artifact_previewable("README.md"));
}

#[test]
fn indexers_reject_missing_local_dirs_and_invalid_remote_paths() {
    let missing_local = std::env::temp_dir().join(format!(
        "code-buddy-nonexistent-workspace-{}",
        std::process::id()
    ));
    assert!(index_local_workspace(&missing_local).is_err());

    assert!(index_remote_workspace("mini", None, "relative/path").is_err());
    assert!(index_remote_workspace("mini", None, "/tmp/bad\npath").is_err());
    assert!(index_remote_workspace("mini", None, "/tmp/bad\0path").is_err());
}
