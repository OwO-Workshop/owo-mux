//! One-click Artifact sharing: direct clipboard copy for Claude artifact URLs and secret
//! (unlisted) GitHub Gist publishing (`gh gist create`, never `--public`) for HTML artifacts.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use owo_mux_core::{DiscoveredArtifact, DiscoveredArtifactTarget, is_html_artifact_file};

use crate::gh_tickets::GhCommandRunner;

/// Base URL used to render a secret GitHub Gist's HTML file in a browser.
const GIST_PREVIEW_BASE_URL: &str = "https://gistpreview.github.io/?";

/// Maximum HTML artifact size in bytes allowed for secret Gist publishing (`16 MiB`).
const MAX_SHARED_ARTIFACT_BYTES: u64 = 16 * 1024 * 1024;

/// Fallback Gist description when an artifact has an empty or whitespace-only title.
const DEFAULT_GIST_DESCRIPTION: &str = "OwO Mux Artifact";

/// Share strategy derived from a discovered artifact's target and originating Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactShareDispatch {
    /// Copy an external artifact URL (e.g. `https://claude.ai/artifact/<id>`) directly to clipboard.
    CopyUrl(String),
    /// Publish a local HTML artifact file as a secret GitHub Gist and copy its preview link.
    PublishLocalHtml { raw_path: String },
    /// Pull a remote SSH HTML artifact locally first, then publish it as a secret GitHub Gist.
    PublishRemoteHtml,
}

/// Typed failure surfaced via toast when sharing an HTML artifact via `gh gist create` fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactShareError {
    UnsupportedFileType(PathBuf),
    EmptyFile(PathBuf),
    FileTooLarge { path: PathBuf, size_bytes: u64 },
    Io { path: PathBuf, message: String },
    InvalidPath(String),
    GhMissing(String),
    GhNotAuthenticated,
    GhFailed(String),
    InvalidGistUrl(String),
}

impl fmt::Display for ArtifactShareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFileType(path) => {
                write!(
                    f,
                    "Only HTML artifacts can be shared as a secret Gist ({})",
                    path.display()
                )
            }
            Self::EmptyFile(path) => {
                write!(f, "Cannot share empty artifact file ({})", path.display())
            }
            Self::FileTooLarge { path, size_bytes } => {
                write!(
                    f,
                    "Artifact file {} is too large to share ({size_bytes} bytes; max 16 MiB)",
                    path.display()
                )
            }
            Self::Io { path, message } => {
                write!(f, "Failed to read artifact {}: {message}", path.display())
            }
            Self::InvalidPath(message) => write!(f, "Invalid artifact path: {message}"),
            Self::GhMissing(detail) => {
                write!(
                    f,
                    "GitHub CLI (gh) unavailable — install gh and run `gh auth login` ({detail})"
                )
            }
            Self::GhNotAuthenticated => {
                write!(
                    f,
                    "GitHub CLI not authenticated — run `gh auth login -h github.com`"
                )
            }
            Self::GhFailed(detail) => write!(f, "Failed to publish secret Gist: {detail}"),
            Self::InvalidGistUrl(raw) => {
                write!(f, "Unexpected Gist URL from GitHub CLI: {raw}")
            }
        }
    }
}

impl std::error::Error for ArtifactShareError {}

/// Returns `true` when `item` supports one-click sharing (Claude artifact URLs or HTML artifacts).
pub fn is_shareable_discovered_artifact(item: &DiscoveredArtifact) -> bool {
    plan_discovered_artifact_share(item).is_some()
}

/// Determines how a discovered artifact should be shared, or `None` for non-HTML binary files.
pub fn plan_discovered_artifact_share(item: &DiscoveredArtifact) -> Option<ArtifactShareDispatch> {
    match &item.target {
        DiscoveredArtifactTarget::Url(url) => Some(ArtifactShareDispatch::CopyUrl(url.clone())),
        DiscoveredArtifactTarget::RemotePull { .. } => {
            Some(ArtifactShareDispatch::PublishRemoteHtml)
        }
        DiscoveredArtifactTarget::FilePath(path) => {
            if !is_html_artifact_file(Path::new(path)) {
                return None;
            }
            if item.is_remote_file {
                Some(ArtifactShareDispatch::PublishRemoteHtml)
            } else {
                Some(ArtifactShareDispatch::PublishLocalHtml {
                    raw_path: path.clone(),
                })
            }
        }
    }
}

/// Stable in-flight deduplication key for a Right Drawer discovered artifact row.
pub fn discovered_artifact_share_key(item: &DiscoveredArtifact) -> String {
    format!("discovered:{}:{}", item.session_id.raw(), item.dedup_key)
}

/// Stable in-flight deduplication key for a Center Stage local HTML artifact path.
pub fn center_artifact_share_key(path: &Path) -> String {
    format!("center:{}", path.display())
}

/// Builds `gh gist create` arguments for a **secret** (non-public) GitHub Gist.
///
/// Never passes `--public` or `-p`; uses `--` before `file_path` so filenames starting with `-`
/// cannot be parsed as flags or stdin.
pub fn build_gist_create_args(
    file_path: &Path,
    title: &str,
) -> Result<Vec<String>, ArtifactShareError> {
    let path_str = file_path.to_str().ok_or_else(|| {
        ArtifactShareError::InvalidPath(format!("{} is not valid UTF-8", file_path.display()))
    })?;
    if path_str.trim().is_empty() || path_str == "-" {
        return Err(ArtifactShareError::InvalidPath(
            "artifact path must be a concrete file path".into(),
        ));
    }
    let description = sanitize_gist_description(title, file_path);
    Ok(vec![
        "gist".into(),
        "create".into(),
        "--desc".into(),
        description,
        "--".into(),
        path_str.into(),
    ])
}

fn sanitize_gist_description(title: &str, file_path: &Path) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    file_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_GIST_DESCRIPTION)
        .to_string()
}

/// Extracts the Gist ID from `gh gist create` stdout and converts it to a `gistpreview.github.io` URL.
pub fn parse_gist_preview_url(gh_stdout: &str) -> Result<String, ArtifactShareError> {
    let prefix = "https://gist.github.com/";
    for raw_line in gh_stdout.lines().rev() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(head) = line.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let rest = &line[prefix.len()..];
        let without_suffix = rest
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        let segments: Vec<&str> = without_suffix.split('/').collect();
        if !(1..=2).contains(&segments.len()) || segments.iter().any(|seg| seg.is_empty()) {
            return Err(ArtifactShareError::InvalidGistUrl(line.to_string()));
        }
        let gist_id = segments[segments.len() - 1];
        if !gist_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ArtifactShareError::InvalidGistUrl(line.to_string()));
        }
        return Ok(format!("{GIST_PREVIEW_BASE_URL}{gist_id}"));
    }
    Err(ArtifactShareError::InvalidGistUrl(
        gh_stdout.trim().to_string(),
    ))
}

fn looks_like_gh_auth_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("gh auth login")
        || lower.contains("not logged into")
        || lower.contains("authentication")
        || lower.contains("http 401")
        || lower.contains("bad credentials")
        || lower.contains("missing required scopes")
        || lower.contains("gist scope")
}

/// Validates `file_path` is a non-empty HTML file, publishes it as a secret GitHub Gist via `runner`, and returns its `gistpreview.github.io` URL.
pub fn publish_html_artifact_gist(
    runner: &dyn GhCommandRunner,
    file_path: &Path,
    title: &str,
) -> Result<String, ArtifactShareError> {
    if !is_html_artifact_file(file_path) {
        return Err(ArtifactShareError::UnsupportedFileType(
            file_path.to_path_buf(),
        ));
    }
    let meta = fs::metadata(file_path).map_err(|err| ArtifactShareError::Io {
        path: file_path.to_path_buf(),
        message: err.to_string(),
    })?;
    if !meta.is_file() {
        return Err(ArtifactShareError::Io {
            path: file_path.to_path_buf(),
            message: "path is not a regular file".into(),
        });
    }
    if meta.len() == 0 {
        return Err(ArtifactShareError::EmptyFile(file_path.to_path_buf()));
    }
    if meta.len() > MAX_SHARED_ARTIFACT_BYTES {
        return Err(ArtifactShareError::FileTooLarge {
            path: file_path.to_path_buf(),
            size_bytes: meta.len(),
        });
    }

    let args = build_gist_create_args(file_path, title)?;
    let output = runner
        .run(&args, None)
        .map_err(|err| ArtifactShareError::GhMissing(err.to_string()))?;

    if output.exit_code != Some(0) {
        let stderr = output.stderr.trim();
        let stdout = output.stdout.trim();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            "gh gist create exited with an error"
        };
        if looks_like_gh_auth_error(detail) {
            return Err(ArtifactShareError::GhNotAuthenticated);
        }
        return Err(ArtifactShareError::GhFailed(detail.to_string()));
    }

    parse_gist_preview_url(&output.stdout)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use owo_mux_core::{
        CoreError, DiscoveredArtifactKind, DiscoveredArtifactSource, HostId, SessionId,
    };

    use super::*;
    use crate::gh_tickets::CommandOutput;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TempHtmlFile {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempHtmlFile {
        fn new(name: &str, contents: &str) -> Result<Self, std::io::Error> {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "owo-mux-artifact-share-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir)?;
            let path = dir.join(name);
            fs::write(&path, contents)?;
            Ok(Self { dir, path })
        }
    }

    impl Drop for TempHtmlFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    struct MockGhRunner {
        recorded_args: Mutex<Vec<Vec<String>>>,
        response: Result<CommandOutput, CoreError>,
    }

    impl MockGhRunner {
        fn ok(stdout: &str) -> Self {
            Self {
                recorded_args: Mutex::new(Vec::new()),
                response: Ok(CommandOutput {
                    exit_code: Some(0),
                    stdout: stdout.into(),
                    stderr: String::new(),
                }),
            }
        }

        fn exit_err(code: i32, stderr: &str) -> Self {
            Self {
                recorded_args: Mutex::new(Vec::new()),
                response: Ok(CommandOutput {
                    exit_code: Some(code),
                    stdout: String::new(),
                    stderr: stderr.into(),
                }),
            }
        }

        fn spawn_err(msg: &str) -> Self {
            Self {
                recorded_args: Mutex::new(Vec::new()),
                response: Err(CoreError::backend("spawn gh", msg)),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            match self.recorded_args.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            }
        }
    }

    impl GhCommandRunner for MockGhRunner {
        fn run(&self, args: &[String], _stdin: Option<&str>) -> Result<CommandOutput, CoreError> {
            match self.recorded_args.lock() {
                Ok(mut guard) => guard.push(args.to_vec()),
                Err(poisoned) => poisoned.into_inner().push(args.to_vec()),
            }
            self.response.clone()
        }
    }

    fn sample_discovered(
        host_id: &str,
        is_remote_file: bool,
        target: DiscoveredArtifactTarget,
    ) -> DiscoveredArtifact {
        DiscoveredArtifact {
            session_id: SessionId::new(7),
            host_id: HostId::new(host_id),
            title: "Plan".into(),
            target,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            is_remote_file,
            dedup_key: "key-1".into(),
            last_seen_seq: 1,
        }
    }

    #[test]
    fn parse_gist_preview_url_handles_owner_and_bare_urls()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            parse_gist_preview_url(
                "https://gist.github.com/constdecimalserrno/a1b2c3d4e5f60718293a\n"
            )?,
            "https://gistpreview.github.io/?a1b2c3d4e5f60718293a"
        );
        assert_eq!(
            parse_gist_preview_url("https://gist.github.com/deadbeef1234567890/")?,
            "https://gistpreview.github.io/?deadbeef1234567890"
        );
        assert_eq!(
            parse_gist_preview_url(
                "Creating gist...\nhttps://gist.github.com/alice/ABCDEF0123456789?foo=1#bar\n"
            )?,
            "https://gistpreview.github.io/?ABCDEF0123456789"
        );
        Ok(())
    }

    #[test]
    fn parse_gist_preview_url_rejects_invalid_or_non_hex_urls() {
        assert!(matches!(
            parse_gist_preview_url("http://gist.github.com/alice/deadbeef"),
            Err(ArtifactShareError::InvalidGistUrl(_))
        ));
        assert!(matches!(
            parse_gist_preview_url("https://evil.example/alice/deadbeef"),
            Err(ArtifactShareError::InvalidGistUrl(_))
        ));
        assert!(matches!(
            parse_gist_preview_url("https://gist.github.com/alice/not-hex-id!"),
            Err(ArtifactShareError::InvalidGistUrl(_))
        ));
        assert!(matches!(
            parse_gist_preview_url("https://gist.github.com/alice/extra/deadbeef"),
            Err(ArtifactShareError::InvalidGistUrl(_))
        ));
        assert!(matches!(
            parse_gist_preview_url(""),
            Err(ArtifactShareError::InvalidGistUrl(_))
        ));
    }

    #[test]
    fn build_gist_create_args_is_always_secret_and_guards_filenames()
    -> Result<(), Box<dyn std::error::Error>> {
        let args = build_gist_create_args(Path::new("/tmp/-weird.html"), "My\nReport")?;
        assert_eq!(
            args,
            vec![
                "gist",
                "create",
                "--desc",
                "My Report",
                "--",
                "/tmp/-weird.html",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--public" || arg == "-p"));
        assert!(matches!(
            build_gist_create_args(Path::new("-"), "Stdin Trap"),
            Err(ArtifactShareError::InvalidPath(_))
        ));
        Ok(())
    }

    #[test]
    fn build_gist_create_args_falls_back_to_filename_when_title_blank()
    -> Result<(), Box<dyn std::error::Error>> {
        let args = build_gist_create_args(Path::new("/tmp/dashboard.html"), "   \n\t ")?;
        assert_eq!(args[3], "dashboard.html");
        Ok(())
    }

    #[test]
    fn publish_html_artifact_gist_succeeds_and_never_passes_public()
    -> Result<(), Box<dyn std::error::Error>> {
        let file = TempHtmlFile::new("report.html", "<h1>Hello</h1>")?;
        let runner = MockGhRunner::ok("https://gist.github.com/cde/0123456789abcdef0123\n");

        let preview = publish_html_artifact_gist(&runner, &file.path, "Weekly Report")?;
        assert_eq!(preview, "https://gistpreview.github.io/?0123456789abcdef0123");

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][0], "gist");
        assert_eq!(calls[0][1], "create");
        assert!(!calls[0].iter().any(|arg| arg == "--public" || arg == "-p"));
        Ok(())
    }

    #[test]
    fn publish_html_artifact_gist_classifies_missing_empty_and_gh_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let missing_runner = MockGhRunner::ok("https://gist.github.com/cde/abcdef");
        assert!(matches!(
            publish_html_artifact_gist(
                &missing_runner,
                Path::new("/nonexistent/owo-mux-missing.html"),
                "Missing",
            ),
            Err(ArtifactShareError::Io { .. })
        ));
        assert!(missing_runner.calls().is_empty());

        let empty_file = TempHtmlFile::new("empty.html", "")?;
        assert!(matches!(
            publish_html_artifact_gist(&missing_runner, &empty_file.path, "Empty"),
            Err(ArtifactShareError::EmptyFile(_))
        ));
        assert!(missing_runner.calls().is_empty());

        let binary_file = TempHtmlFile::new("diagram.png", "PNG")?;
        assert!(matches!(
            publish_html_artifact_gist(&missing_runner, &binary_file.path, "Diagram"),
            Err(ArtifactShareError::UnsupportedFileType(_))
        ));
        assert!(missing_runner.calls().is_empty());

        let valid_file = TempHtmlFile::new("ok.html", "<p>ok</p>")?;

        let auth_runner = MockGhRunner::exit_err(
            1,
            "To get started with GitHub CLI, please run:  gh auth login",
        );
        assert_eq!(
            publish_html_artifact_gist(&auth_runner, &valid_file.path, "Ok"),
            Err(ArtifactShareError::GhNotAuthenticated)
        );

        let spawn_runner = MockGhRunner::spawn_err("No such file or directory");
        assert!(matches!(
            publish_html_artifact_gist(&spawn_runner, &valid_file.path, "Ok"),
            Err(ArtifactShareError::GhMissing(_))
        ));

        let generic_runner = MockGhRunner::exit_err(1, "HTTP 502 Bad Gateway");
        assert_eq!(
            publish_html_artifact_gist(&generic_runner, &valid_file.path, "Ok"),
            Err(ArtifactShareError::GhFailed("HTTP 502 Bad Gateway".into()))
        );
        Ok(())
    }

    #[test]
    fn plan_discovered_artifact_share_routes_urls_local_and_remote_files() {
        let claude_url = sample_discovered(
            "remote-box",
            true,
            DiscoveredArtifactTarget::Url("https://claude.ai/artifact/abc-123".into()),
        );
        assert_eq!(
            plan_discovered_artifact_share(&claude_url),
            Some(ArtifactShareDispatch::CopyUrl(
                "https://claude.ai/artifact/abc-123".into()
            ))
        );

        let local_html = sample_discovered(
            "local",
            false,
            DiscoveredArtifactTarget::FilePath("/tmp/a.html".into()),
        );
        assert_eq!(
            plan_discovered_artifact_share(&local_html),
            Some(ArtifactShareDispatch::PublishLocalHtml {
                raw_path: "/tmp/a.html".into(),
            })
        );

        let remote_html = sample_discovered(
            "mbp",
            true,
            DiscoveredArtifactTarget::FilePath("/Users/me/a.html".into()),
        );
        assert_eq!(
            plan_discovered_artifact_share(&remote_html),
            Some(ArtifactShareDispatch::PublishRemoteHtml)
        );

        let remote_pull = sample_discovered(
            "mbp",
            true,
            DiscoveredArtifactTarget::RemotePull { host: "mbp".into() },
        );
        assert_eq!(
            plan_discovered_artifact_share(&remote_pull),
            Some(ArtifactShareDispatch::PublishRemoteHtml)
        );

        let binary_png = sample_discovered(
            "local",
            false,
            DiscoveredArtifactTarget::FilePath("/tmp/screenshot.png".into()),
        );
        assert_eq!(plan_discovered_artifact_share(&binary_png), None);
        assert!(!is_shareable_discovered_artifact(&binary_png));
    }
}
