use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::domain::ArtifactTarget;

/// Default entry HTML filename required for local HTML folders and Rust → WASM directories.
pub const DEFAULT_ENTRY_FILENAME: &str = "index.html";
/// Maximum recursion depth when scanning a local artifact directory for WASM binaries or hot-reload changes.
const MAX_DIRECTORY_SCAN_DEPTH: usize = 8;
/// Maximum number of files indexed during directory scanning so pathological trees cannot hang polling.
const MAX_SCANNED_FILES: usize = 2048;
/// Minimum valid WebView logical extent in pixels (prevents 0x0 or negative AppKit frame mutations).
const MIN_WEBVIEW_EXTENT_PX: f32 = 1.0;
/// Maximum valid WebView logical dimension in pixels to clamp pathological window geometry.
const MAX_WEBVIEW_DIMENSION_PX: f32 = 16_384.0;

/// Classification of a validated Artifact rendered inside the docked Artifact Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    LiveUrl,
    LocalHtmlFile,
    LocalHtmlDirectory,
    WasmModuleDirectory,
}

impl ArtifactKind {
    /// Short badge label shown in the docked Artifact Panel header bar.
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::LiveUrl => "URL",
            Self::LocalHtmlFile => "HTML",
            Self::LocalHtmlDirectory => "HTML Dir",
            Self::WasmModuleDirectory => "WASM",
        }
    }
}

/// Typed domain errors returned while validating or resolving Artifacts and relative assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    /// Input URL or filesystem path was empty or whitespace-only.
    EmptyInput,
    /// URL used a scheme outside the allowed `http` / `https` set.
    UnsupportedUrlScheme { scheme: String },
    /// URL was missing a valid host or contained illegal characters.
    InvalidUrl { reason: String },
    /// Referenced local file or directory does not exist on disk.
    PathNotFound { path: PathBuf },
    /// Referenced local file is not a supported `.html` / `.htm` document.
    UnsupportedFileType { path: PathBuf },
    /// Local directory did not contain its required entry HTML document (`index.html`).
    MissingEntryPoint {
        directory: PathBuf,
        expected: String,
    },
    /// Rust → WASM visualization directory did not contain any `.wasm` binary.
    MissingWasmModule { directory: PathBuf },
    /// Requested asset attempted directory traversal, null-byte injection, or symlink escape.
    PathTraversal { requested_path: String },
    /// Requested relative asset does not exist inside the Artifact root.
    AssetNotFound { requested_path: String },
    /// Filesystem I/O failed while inspecting or canonicalizing an Artifact.
    Io { context: String, message: String },
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "artifact URL or path cannot be empty"),
            Self::UnsupportedUrlScheme { scheme } => {
                write!(
                    f,
                    "unsupported artifact URL scheme '{scheme}': only http and https are allowed"
                )
            }
            Self::InvalidUrl { reason } => write!(f, "invalid artifact URL: {reason}"),
            Self::PathNotFound { path } => {
                write!(f, "artifact path not found: {}", path.display())
            }
            Self::UnsupportedFileType { path } => {
                write!(
                    f,
                    "unsupported artifact file type (expected .html or .htm): {}",
                    path.display()
                )
            }
            Self::MissingEntryPoint {
                directory,
                expected,
            } => {
                write!(
                    f,
                    "artifact directory {} is missing required entry file {expected}",
                    directory.display()
                )
            }
            Self::MissingWasmModule { directory } => {
                write!(
                    f,
                    "WASM artifact directory {} contains no .wasm binary",
                    directory.display()
                )
            }
            Self::PathTraversal { requested_path } => {
                write!(f, "blocked path traversal attempt: {requested_path}")
            }
            Self::AssetNotFound { requested_path } => {
                write!(f, "artifact asset not found: {requested_path}")
            }
            Self::Io { context, message } => write!(f, "{context}: {message}"),
        }
    }
}

impl std::error::Error for ArtifactError {}

/// Canonicalized, validated Artifact ready to be displayed or served by the local asset server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedArtifact {
    /// Live remote or localhost `http://` / `https://` URL loaded directly in `WKWebView`.
    Url { url: String },
    /// Single local `.html` / `.htm` file served from its canonical parent directory.
    LocalFile {
        root_dir: PathBuf,
        entry_file: PathBuf,
        entry_relative_path: String,
    },
    /// Local directory containing `index.html` and relative CSS/JS/SVG/image assets.
    LocalDirectory {
        root_dir: PathBuf,
        entry_file: PathBuf,
        entry_relative_path: String,
    },
    /// Local directory containing `index.html` and one or more Rust → WASM `.wasm` binaries.
    WasmModule {
        root_dir: PathBuf,
        entry_file: PathBuf,
        entry_relative_path: String,
        wasm_files: Vec<String>,
    },
}

impl ResolvedArtifact {
    /// Returns the classification of this resolved Artifact.
    pub const fn kind(&self) -> ArtifactKind {
        match self {
            Self::Url { .. } => ArtifactKind::LiveUrl,
            Self::LocalFile { .. } => ArtifactKind::LocalHtmlFile,
            Self::LocalDirectory { .. } => ArtifactKind::LocalHtmlDirectory,
            Self::WasmModule { .. } => ArtifactKind::WasmModuleDirectory,
        }
    }

    /// Returns the canonical root directory for local/WASM Artifacts, or `None` for URLs.
    pub fn root_dir(&self) -> Option<&Path> {
        match self {
            Self::Url { .. } => None,
            Self::LocalFile { root_dir, .. }
            | Self::LocalDirectory { root_dir, .. }
            | Self::WasmModule { root_dir, .. } => Some(root_dir.as_path()),
        }
    }

    /// Returns the entry path relative to `root_dir` for local/WASM Artifacts.
    pub fn entry_relative_path(&self) -> Option<&str> {
        match self {
            Self::Url { .. } => None,
            Self::LocalFile {
                entry_relative_path,
                ..
            }
            | Self::LocalDirectory {
                entry_relative_path,
                ..
            }
            | Self::WasmModule {
                entry_relative_path,
                ..
            } => Some(entry_relative_path.as_str()),
        }
    }

    /// Returns a concise human-readable title for the Artifact Panel header.
    pub fn display_label(&self) -> String {
        match self {
            Self::Url { url } => url.clone(),
            Self::LocalFile {
                entry_relative_path,
                ..
            } => entry_relative_path.clone(),
            Self::LocalDirectory { root_dir, .. } | Self::WasmModule { root_dir, .. } => root_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map_or_else(|| root_dir.display().to_string(), ToOwned::to_owned),
        }
    }
}

/// A validated local file resolved beneath an Artifact's canonical root directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAsset {
    pub path: PathBuf,
    pub content_type: &'static str,
}

/// Deterministic file metadata snapshot used to detect local HTML/WASM changes for hot-reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryFingerprint {
    entries: Vec<FileFingerprintEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FileFingerprintEntry {
    relative_path: String,
    byte_len: u64,
    modified_nanos: u128,
}

/// Pure-Rust validator and safe asset resolver for URL, HTML, and Rust → WASM Artifacts.
pub struct ArtifactResolver;

impl ArtifactResolver {
    /// Parses a raw user-provided URL or local filesystem path into an `ArtifactTarget`.
    pub fn parse_user_input(raw: &str) -> Result<ArtifactTarget, ArtifactError> {
        let trimmed = strip_matching_quotes(raw.trim());
        if trimmed.is_empty() {
            return Err(ArtifactError::EmptyInput);
        }

        if let Some(scheme) = extract_url_scheme(trimmed) {
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                return Ok(ArtifactTarget::Url(trimmed.to_string()));
            }
            return Err(ArtifactError::UnsupportedUrlScheme {
                scheme: scheme.to_ascii_lowercase(),
            });
        }

        let path = PathBuf::from(trimmed);
        let metadata = fs::metadata(&path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ArtifactError::PathNotFound { path: path.clone() }
            } else {
                ArtifactError::Io {
                    context: format!("inspect artifact path {}", path.display()),
                    message: err.to_string(),
                }
            }
        })?;

        if metadata.is_file() {
            return Ok(ArtifactTarget::LocalHtmlFile(trimmed.to_string()));
        }

        if metadata.is_dir() {
            let canonical_dir = canonicalize_path(&path)?;
            let wasm_files = collect_wasm_files(&canonical_dir)?;
            if !wasm_files.is_empty() {
                return Ok(ArtifactTarget::WasmModuleDirectory(trimmed.to_string()));
            }
            return Ok(ArtifactTarget::LocalHtmlDirectory(trimmed.to_string()));
        }

        Err(ArtifactError::UnsupportedFileType { path })
    }

    /// Validates an `ArtifactTarget` and maps it to a canonical `ResolvedArtifact`.
    pub fn resolve_target(target: &ArtifactTarget) -> Result<ResolvedArtifact, ArtifactError> {
        match target {
            ArtifactTarget::Url(raw_url) => resolve_url(raw_url),
            ArtifactTarget::LocalHtmlFile(raw_path) => resolve_local_html_file(raw_path),
            ArtifactTarget::LocalHtmlDirectory(raw_path) => resolve_local_html_directory(raw_path),
            ArtifactTarget::WasmModuleDirectory(raw_path) => resolve_wasm_directory(raw_path),
        }
    }

    /// Safely resolves an HTTP request path against a local/WASM Artifact's canonical root.
    ///
    /// Rejects `..`, URL-encoded dot segments, backslashes, null bytes, and symlinks pointing
    /// outside the Artifact's canonical root directory.
    pub fn resolve_asset(
        artifact: &ResolvedArtifact,
        request_path: &str,
    ) -> Result<ResolvedAsset, ArtifactError> {
        let (Some(root_dir), Some(entry_relative_path)) =
            (artifact.root_dir(), artifact.entry_relative_path())
        else {
            return Err(ArtifactError::AssetNotFound {
                requested_path: request_path.to_string(),
            });
        };

        let path_without_query = request_path
            .split(['?', '#'])
            .next()
            .unwrap_or(request_path);

        let decoded = percent_decode_path(path_without_query, request_path)?;
        if decoded.contains('\0') || decoded.contains('\\') {
            return Err(ArtifactError::PathTraversal {
                requested_path: request_path.to_string(),
            });
        }

        let trimmed = decoded.trim_start_matches('/');
        let relative_str = if trimmed.is_empty() {
            entry_relative_path
        } else {
            trimmed
        };

        let mut candidate = root_dir.to_path_buf();
        for component in Path::new(relative_str).components() {
            match component {
                Component::Normal(segment) => {
                    let segment_str = segment.to_string_lossy();
                    if segment_str == "." || segment_str == ".." || segment_str.contains(':') {
                        return Err(ArtifactError::PathTraversal {
                            requested_path: request_path.to_string(),
                        });
                    }
                    candidate.push(segment);
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ArtifactError::PathTraversal {
                        requested_path: request_path.to_string(),
                    });
                }
            }
        }

        let canonical_candidate = fs::canonicalize(&candidate).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ArtifactError::AssetNotFound {
                    requested_path: request_path.to_string(),
                }
            } else {
                ArtifactError::Io {
                    context: format!("canonicalize asset {request_path}"),
                    message: err.to_string(),
                }
            }
        })?;

        if !canonical_candidate.starts_with(root_dir) {
            return Err(ArtifactError::PathTraversal {
                requested_path: request_path.to_string(),
            });
        }

        let resolved_file = if canonical_candidate.is_dir() {
            let nested_index = canonical_candidate.join(DEFAULT_ENTRY_FILENAME);
            let canonical_index = fs::canonicalize(&nested_index).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    ArtifactError::AssetNotFound {
                        requested_path: request_path.to_string(),
                    }
                } else {
                    ArtifactError::Io {
                        context: format!("canonicalize directory index for {request_path}"),
                        message: err.to_string(),
                    }
                }
            })?;
            if !canonical_index.starts_with(root_dir) || !canonical_index.is_file() {
                return Err(ArtifactError::PathTraversal {
                    requested_path: request_path.to_string(),
                });
            }
            canonical_index
        } else if canonical_candidate.is_file() {
            canonical_candidate
        } else {
            return Err(ArtifactError::AssetNotFound {
                requested_path: request_path.to_string(),
            });
        };

        let content_type = mime_type_for_path(&resolved_file);
        Ok(ResolvedAsset {
            path: resolved_file,
            content_type,
        })
    }
}

/// Maps a local file's extension to its HTTP `Content-Type` header value.
pub fn mime_type_for_path(path: &Path) -> &'static str {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return "application/octet-stream";
    };

    if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("wasm") {
        "application/wasm"
    } else if ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs") {
        "text/javascript; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("css") {
        "text/css; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("svg") {
        "image/svg+xml"
    } else if ext.eq_ignore_ascii_case("json") {
        "application/json; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("png") {
        "image/png"
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if ext.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else if ext.eq_ignore_ascii_case("webp") {
        "image/webp"
    } else if ext.eq_ignore_ascii_case("ico") {
        "image/x-icon"
    } else if ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("md") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// Computes a deterministic metadata fingerprint across a local/WASM Artifact for hot-reload polling.
pub fn compute_artifact_fingerprint(
    artifact: &ResolvedArtifact,
) -> Result<DirectoryFingerprint, ArtifactError> {
    let Some(root_dir) = artifact.root_dir() else {
        return Ok(DirectoryFingerprint {
            entries: Vec::new(),
        });
    };

    let mut entries = Vec::new();
    collect_fingerprint_entries(root_dir, root_dir, 0, &mut entries)?;
    entries.sort();
    Ok(DirectoryFingerprint { entries })
}

/// Integer logical-pixel frame bounds synced to the docked `wry` (`WKWebView`) leaf slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebViewBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WebViewBounds {
    /// Converts floating-point logical GPUI layout bounds into validated integer `WebViewBounds`.
    ///
    /// Returns `None` when any coordinate is non-finite or the extent is smaller than 1 logical pixel.
    pub fn from_logical(x: f32, y: f32, width: f32, height: f32) -> Option<Self> {
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return None;
        }
        if width < MIN_WEBVIEW_EXTENT_PX || height < MIN_WEBVIEW_EXTENT_PX {
            return None;
        }
        let clamped_x =
            x.round()
                .clamp(-MAX_WEBVIEW_DIMENSION_PX, MAX_WEBVIEW_DIMENSION_PX) as i32;
        let clamped_y =
            y.round()
                .clamp(-MAX_WEBVIEW_DIMENSION_PX, MAX_WEBVIEW_DIMENSION_PX) as i32;
        let clamped_width = width
            .round()
            .clamp(MIN_WEBVIEW_EXTENT_PX, MAX_WEBVIEW_DIMENSION_PX)
            as u32;
        let clamped_height = height
            .round()
            .clamp(MIN_WEBVIEW_EXTENT_PX, MAX_WEBVIEW_DIMENSION_PX)
            as u32;
        Some(Self {
            x: clamped_x,
            y: clamped_y,
            width: clamped_width,
            height: clamped_height,
        })
    }
}

/// Pure-Rust lifecycle and bounds tracker enforcing lazy `WKWebView` mounting and teardown.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtifactWebViewPlan {
    panel_open: bool,
    active_artifact: Option<ResolvedArtifact>,
    synced_bounds: Option<WebViewBounds>,
}

impl ArtifactWebViewPlan {
    /// Creates an idle plan with the Artifact Panel closed and WebKit unmounted.
    pub const fn new() -> Self {
        Self {
            panel_open: false,
            active_artifact: None,
            synced_bounds: None,
        }
    }

    /// Returns whether the docked Artifact Panel slot is currently visible.
    pub const fn is_panel_open(&self) -> bool {
        self.panel_open
    }

    /// Returns `true` only when the panel is open AND an Artifact is loaded (lazy-mount invariant).
    pub const fn should_mount_webview(&self) -> bool {
        self.panel_open && self.active_artifact.is_some()
    }

    /// Returns the currently active resolved Artifact, if any.
    pub const fn active_artifact(&self) -> Option<&ResolvedArtifact> {
        self.active_artifact.as_ref()
    }

    /// Returns the most recently synced logical bounds, if any.
    pub const fn synced_bounds(&self) -> Option<WebViewBounds> {
        self.synced_bounds
    }

    /// Sets panel visibility; closing resets synced bounds so reopening forces a fresh sync.
    pub fn set_panel_open(&mut self, open: bool) {
        self.panel_open = open;
        if !open {
            self.synced_bounds = None;
        }
    }

    /// Marks the panel open with `artifact` active.
    pub fn open_artifact(&mut self, artifact: ResolvedArtifact) {
        self.panel_open = true;
        self.active_artifact = Some(artifact);
    }

    /// Records new synced bounds and returns `true` if the frame changed.
    pub fn update_bounds(&mut self, bounds: WebViewBounds) -> bool {
        if self.synced_bounds == Some(bounds) {
            return false;
        }
        self.synced_bounds = Some(bounds);
        true
    }

    /// Closes the Artifact Panel and clears synced bounds so WebKit is torn down cleanly.
    pub fn close(&mut self) {
        self.panel_open = false;
        self.active_artifact = None;
        self.synced_bounds = None;
    }
}

fn resolve_url(raw_url: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(ArtifactError::EmptyInput);
    }

    let Some(scheme) = extract_url_scheme(trimmed) else {
        return Err(ArtifactError::InvalidUrl {
            reason: "URL must start with http:// or https://".into(),
        });
    };

    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(ArtifactError::UnsupportedUrlScheme {
            scheme: scheme.to_ascii_lowercase(),
        });
    }

    let after_colon = &trimmed[scheme.len() + 1..];
    let Some(after_slashes) = after_colon.strip_prefix("//") else {
        return Err(ArtifactError::InvalidUrl {
            reason: "missing '//' authority separator".into(),
        });
    };

    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ArtifactError::InvalidUrl {
            reason: "URL cannot contain whitespace or control characters".into(),
        });
    }

    let authority = after_slashes.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, right)| right);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return Err(ArtifactError::InvalidUrl {
            reason: "missing URL host".into(),
        });
    }

    Ok(ResolvedArtifact::Url {
        url: trimmed.to_string(),
    })
}

fn resolve_local_html_file(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let trimmed = strip_matching_quotes(raw_path.trim());
    if trimmed.is_empty() {
        return Err(ArtifactError::EmptyInput);
    }

    let path = PathBuf::from(trimmed);
    let canonical_file = canonicalize_path(&path)?;
    if !canonical_file.is_file() {
        return Err(ArtifactError::UnsupportedFileType {
            path: canonical_file,
        });
    }

    if !is_html_file(&canonical_file) {
        return Err(ArtifactError::UnsupportedFileType {
            path: canonical_file,
        });
    }

    let root_dir = canonical_file
        .parent()
        .ok_or_else(|| ArtifactError::Io {
            context: "resolve HTML parent directory".into(),
            message: format!("file {} has no parent directory", canonical_file.display()),
        })?
        .to_path_buf();

    let entry_relative_path = canonical_file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ArtifactError::Io {
            context: "resolve HTML filename".into(),
            message: format!("non-UTF-8 filename: {}", canonical_file.display()),
        })?
        .to_string();

    Ok(ResolvedArtifact::LocalFile {
        root_dir,
        entry_file: canonical_file,
        entry_relative_path,
    })
}

fn resolve_local_html_directory(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let (root_dir, entry_file) = validate_directory_with_index(raw_path)?;
    Ok(ResolvedArtifact::LocalDirectory {
        root_dir,
        entry_file,
        entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
    })
}

fn resolve_wasm_directory(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let (root_dir, entry_file) = validate_directory_with_index(raw_path)?;
    let wasm_files = collect_wasm_files(&root_dir)?;
    if wasm_files.is_empty() {
        return Err(ArtifactError::MissingWasmModule {
            directory: root_dir,
        });
    }
    Ok(ResolvedArtifact::WasmModule {
        root_dir,
        entry_file,
        entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
        wasm_files,
    })
}

fn validate_directory_with_index(raw_path: &str) -> Result<(PathBuf, PathBuf), ArtifactError> {
    let trimmed = strip_matching_quotes(raw_path.trim());
    if trimmed.is_empty() {
        return Err(ArtifactError::EmptyInput);
    }

    let path = PathBuf::from(trimmed);
    let canonical_dir = canonicalize_path(&path)?;
    if !canonical_dir.is_dir() {
        return Err(ArtifactError::MissingEntryPoint {
            directory: canonical_dir,
            expected: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    let index_candidate = canonical_dir.join(DEFAULT_ENTRY_FILENAME);
    let canonical_index = fs::canonicalize(&index_candidate).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ArtifactError::MissingEntryPoint {
                directory: canonical_dir.clone(),
                expected: DEFAULT_ENTRY_FILENAME.to_string(),
            }
        } else {
            ArtifactError::Io {
                context: format!("inspect entry file {}", index_candidate.display()),
                message: err.to_string(),
            }
        }
    })?;

    if !canonical_index.starts_with(&canonical_dir) {
        return Err(ArtifactError::PathTraversal {
            requested_path: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    if !canonical_index.is_file() {
        return Err(ArtifactError::MissingEntryPoint {
            directory: canonical_dir,
            expected: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    Ok((canonical_dir, canonical_index))
}

fn canonicalize_path(path: &Path) -> Result<PathBuf, ArtifactError> {
    fs::canonicalize(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ArtifactError::PathNotFound {
                path: path.to_path_buf(),
            }
        } else {
            ArtifactError::Io {
                context: format!("canonicalize {}", path.display()),
                message: err.to_string(),
            }
        }
    })
}

fn is_html_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

fn collect_wasm_files(root_dir: &Path) -> Result<Vec<String>, ArtifactError> {
    let mut wasm_files = Vec::new();
    let mut visited_count = 0usize;
    walk_for_wasm(root_dir, root_dir, 0, &mut visited_count, &mut wasm_files)?;
    wasm_files.sort();
    Ok(wasm_files)
}

fn walk_for_wasm(
    root_dir: &Path,
    current_dir: &Path,
    depth: usize,
    visited_count: &mut usize,
    out: &mut Vec<String>,
) -> Result<(), ArtifactError> {
    if depth > MAX_DIRECTORY_SCAN_DEPTH || *visited_count >= MAX_SCANNED_FILES {
        return Ok(());
    }

    let read_dir = fs::read_dir(current_dir).map_err(|err| ArtifactError::Io {
        context: format!("scan directory {}", current_dir.display()),
        message: err.to_string(),
    })?;

    for entry_result in read_dir {
        if *visited_count >= MAX_SCANNED_FILES {
            break;
        }
        let entry = entry_result.map_err(|err| ArtifactError::Io {
            context: format!("read directory entry in {}", current_dir.display()),
            message: err.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| ArtifactError::Io {
            context: format!("inspect file type {}", path.display()),
            message: err.to_string(),
        })?;
        if file_type.is_symlink() {
            continue;
        }
        *visited_count = visited_count.saturating_add(1);
        if file_type.is_dir() {
            walk_for_wasm(root_dir, &path, depth + 1, visited_count, out)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wasm"))
            && let Ok(rel) = path.strip_prefix(root_dir)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

fn collect_fingerprint_entries(
    root_dir: &Path,
    current_dir: &Path,
    depth: usize,
    out: &mut Vec<FileFingerprintEntry>,
) -> Result<(), ArtifactError> {
    if depth > MAX_DIRECTORY_SCAN_DEPTH || out.len() >= MAX_SCANNED_FILES {
        return Ok(());
    }

    let read_dir = fs::read_dir(current_dir).map_err(|err| ArtifactError::Io {
        context: format!("fingerprint directory {}", current_dir.display()),
        message: err.to_string(),
    })?;

    for entry_result in read_dir {
        if out.len() >= MAX_SCANNED_FILES {
            break;
        }
        let entry = entry_result.map_err(|err| ArtifactError::Io {
            context: format!("read fingerprint entry in {}", current_dir.display()),
            message: err.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| ArtifactError::Io {
            context: format!("inspect fingerprint entry {}", path.display()),
            message: err.to_string(),
        })?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_fingerprint_entries(root_dir, &path, depth + 1, out)?;
        } else if file_type.is_file() {
            let metadata = entry.metadata().map_err(|err| ArtifactError::Io {
                context: format!("read metadata for {}", path.display()),
                message: err.to_string(),
            })?;
            let modified_nanos = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos());
            if let Ok(rel) = path.strip_prefix(root_dir) {
                out.push(FileFingerprintEntry {
                    relative_path: rel.to_string_lossy().replace('\\', "/"),
                    byte_len: metadata.len(),
                    modified_nanos,
                });
            }
        }
    }
    Ok(())
}

fn extract_url_scheme(value: &str) -> Option<&str> {
    let colon_index = value.find(':')?;
    let scheme = &value[..colon_index];
    if scheme.is_empty() {
        return None;
    }
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')) {
        return None;
    }
    Some(scheme)
}

fn strip_matching_quotes(value: &str) -> &str {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        let first = bytes[0];
        let last = bytes[value.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].trim();
        }
    }
    value
}

fn percent_decode_path(encoded: &str, original_request: &str) -> Result<String, ArtifactError> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(ArtifactError::PathTraversal {
                    requested_path: original_request.to_string(),
                });
            }
            let high =
                hex_nibble(bytes[index + 1]).ok_or_else(|| ArtifactError::PathTraversal {
                    requested_path: original_request.to_string(),
                })?;
            let low = hex_nibble(bytes[index + 2]).ok_or_else(|| ArtifactError::PathTraversal {
                requested_path: original_request.to_string(),
            })?;
            let value = (high << 4) | low;
            if value == 0 {
                return Err(ArtifactError::PathTraversal {
                    requested_path: original_request.to_string(),
                });
            }
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(decoded).map_err(|_| ArtifactError::PathTraversal {
        requested_path: original_request.to_string(),
    })
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
