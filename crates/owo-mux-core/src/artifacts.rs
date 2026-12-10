use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::domain::ArtifactTarget;
use crate::selection::is_safe_openable_url;

/// Default entry HTML filename required for local HTML folders and Rust → WASM directories.
pub const DEFAULT_ENTRY_FILENAME: &str = "index.html";
/// Maximum recursion depth when scanning a local artifact directory for WASM binaries or hot-reload changes.
const MAX_DIRECTORY_SCAN_DEPTH: usize = 8;
/// Maximum total directory entries (files, directories, and symlinks) visited per scan to bound work.
const MAX_SCANNED_ENTRIES: usize = 2048;
/// Minimum valid WebView logical extent in pixels (prevents 0x0 or negative AppKit frame mutations).
const MIN_WEBVIEW_EXTENT_PX: f32 = 1.0;
/// Maximum valid WebView logical dimension in pixels to clamp pathological window geometry.
const MAX_WEBVIEW_DIMENSION_PX: f32 = 16_384.0;
/// Directories skipped during recursive artifact scanning because they contain build/VCS noise, not web assets.
const SKIPPED_DIRECTORY_NAMES: &[&str] = &[".git", "target", "node_modules"];
/// Non-filesystem URL schemes recognized even without `://` so they are rejected cleanly instead of treated as paths.
const EXPLICIT_NON_HTTP_SCHEMES: &[&str] = &[
    "javascript",
    "data",
    "file",
    "about",
    "blob",
    "mailto",
    "tel",
];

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
    /// URL was missing a valid host, port, or contained illegal characters.
    InvalidUrl { reason: String },
    /// Referenced local file or directory does not exist on disk.
    PathNotFound { path: PathBuf },
    /// Referenced local file is not a supported renderable artifact document (`.html`, `.htm`, `.svg`, image, `.pdf`, or `.md`).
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
                    "unsupported artifact file type (expected .html, .htm, .svg, .png, .jpg, .jpeg, .webp, .gif, .pdf, or .md): {}",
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
    /// Single local renderable file (`.html`, `.htm`, `.svg`, image, `.pdf`, or `.md`); serves and hot-reloads only that single file.
    LocalFile {
        root_dir: PathBuf,
        entry_relative_path: String,
    },
    /// Local directory containing `index.html` and relative CSS/JS/SVG/image assets.
    LocalDirectory {
        root_dir: PathBuf,
        entry_relative_path: String,
    },
    /// Local directory containing `index.html` and at least one Rust → WASM `.wasm` binary.
    WasmModule {
        root_dir: PathBuf,
        entry_relative_path: String,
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

    /// Returns a concise type badge label reflecting the resolved file format (`URL`, `HTML`, `SVG`, `IMG`, `PDF`, `MD`, `HTML Dir`, or `WASM`).
    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::Url { .. } => "URL",
            Self::LocalFile {
                entry_relative_path,
                ..
            } => badge_label_for_filename(entry_relative_path),
            Self::LocalDirectory { .. } => "HTML Dir",
            Self::WasmModule { .. } => "WASM",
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

/// Where an `open_artifact` target is shown: local artifacts in the app, web URLs only in the default browser (`#388`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactOpenRoute {
    /// Local file, directory, or WASM bundle served to the in-app webview from its canonical root.
    InApp(ResolvedArtifact),
    /// Validated `http(s)` URL; never loaded in an app webview, so remote pages get no OwO chrome or app cookies.
    DefaultBrowser(String),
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

/// Deterministic per-file fingerprint record stored inside `DirectoryFingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FileFingerprintEntry {
    /// Forward-slash relative path from the Artifact root directory.
    relative_path: String,
    /// File length in bytes at scan time.
    byte_len: u64,
    /// File modification timestamp in nanoseconds since `UNIX_EPOCH`, if available.
    modified_nanos: Option<u128>,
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

        if let Some(scheme) = extract_url_scheme_for_input(trimmed) {
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                return Ok(ArtifactTarget::Url(trimmed.to_string()));
            }
            return Err(ArtifactError::UnsupportedUrlScheme {
                scheme: scheme.to_ascii_lowercase(),
            });
        }

        let path = expand_tilde_path(trimmed)?;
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
            if directory_contains_wasm(&canonical_dir)? {
                return Ok(ArtifactTarget::WasmModuleDirectory(trimmed.to_string()));
            }
            return Ok(ArtifactTarget::LocalHtmlDirectory(trimmed.to_string()));
        }

        Err(ArtifactError::UnsupportedFileType { path })
    }

    /// Parses and resolves user input directly in a single filesystem pass.
    pub fn resolve_user_input(raw: &str) -> Result<ResolvedArtifact, ArtifactError> {
        let trimmed = strip_matching_quotes(raw.trim());
        if trimmed.is_empty() {
            return Err(ArtifactError::EmptyInput);
        }

        if let Some(scheme) = extract_url_scheme_for_input(trimmed) {
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                return resolve_url(trimmed);
            }
            return Err(ArtifactError::UnsupportedUrlScheme {
                scheme: scheme.to_ascii_lowercase(),
            });
        }

        let path = expand_tilde_path(trimmed)?;
        let canonical_path = canonicalize_path(&path)?;
        if canonical_path.is_file() {
            return resolve_canonical_html_file(canonical_path);
        }
        if canonical_path.is_dir() {
            validate_index_inside_directory(&canonical_path)?;
            if directory_contains_wasm(&canonical_path)? {
                return Ok(ResolvedArtifact::WasmModule {
                    root_dir: canonical_path,
                    entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
                });
            }
            return Ok(ResolvedArtifact::LocalDirectory {
                root_dir: canonical_path,
                entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
            });
        }

        Err(ArtifactError::UnsupportedFileType {
            path: canonical_path,
        })
    }

    /// Resolves raw `open_artifact` input and decides where it may open; the trust-boundary check for control/MCP callers (`#388`).
    pub fn route_open_target(raw: &str) -> Result<ArtifactOpenRoute, ArtifactError> {
        match Self::resolve_user_input(raw)? {
            ResolvedArtifact::Url { url } if is_safe_openable_url(&url) => {
                Ok(ArtifactOpenRoute::DefaultBrowser(url))
            }
            ResolvedArtifact::Url { .. } => Err(ArtifactError::InvalidUrl {
                reason: "URL contains characters unsafe to hand to the default browser".into(),
            }),
            local => Ok(ArtifactOpenRoute::InApp(local)),
        }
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
    /// outside the Artifact's canonical root directory. For `ResolvedArtifact::LocalFile`, only
    /// the single opened file itself is accessible (sibling files in the parent folder are
    /// never exposed).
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
        let mut normalized_segments: Vec<String> = Vec::new();
        for component in Path::new(trimmed).components() {
            match component {
                Component::Normal(segment) => {
                    let segment_str = segment.to_string_lossy();
                    if segment_str == "." || segment_str == ".." || segment_str.contains(':') {
                        return Err(ArtifactError::PathTraversal {
                            requested_path: request_path.to_string(),
                        });
                    }
                    normalized_segments.push(segment_str.into_owned());
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ArtifactError::PathTraversal {
                        requested_path: request_path.to_string(),
                    });
                }
            }
        }

        // Single local renderable files only serve their own file (never sibling files in e.g. ~/Downloads).
        if matches!(artifact, ResolvedArtifact::LocalFile { .. }) {
            let is_entry_request = normalized_segments.is_empty()
                || (normalized_segments.len() == 1
                    && normalized_segments[0] == entry_relative_path);
            if !is_entry_request {
                return Err(ArtifactError::AssetNotFound {
                    requested_path: request_path.to_string(),
                });
            }
            let entry_candidate = root_dir.join(entry_relative_path);
            let canonical_entry = canonicalize_asset(&entry_candidate, request_path)?;
            if !canonical_entry.starts_with(root_dir) {
                return Err(ArtifactError::PathTraversal {
                    requested_path: request_path.to_string(),
                });
            }
            if !canonical_entry.is_file() {
                return Err(ArtifactError::AssetNotFound {
                    requested_path: request_path.to_string(),
                });
            }
            let content_type = mime_type_for_path(&canonical_entry);
            return Ok(ResolvedAsset {
                path: canonical_entry,
                content_type,
            });
        }

        let mut candidate = root_dir.to_path_buf();
        if normalized_segments.is_empty() {
            candidate.push(entry_relative_path);
        } else {
            for segment in &normalized_segments {
                candidate.push(segment);
            }
        }

        let canonical_candidate = canonicalize_asset(&candidate, request_path)?;
        if !canonical_candidate.starts_with(root_dir) {
            return Err(ArtifactError::PathTraversal {
                requested_path: request_path.to_string(),
            });
        }

        let resolved_file = if canonical_candidate.is_dir() {
            let nested_index = canonical_candidate.join(DEFAULT_ENTRY_FILENAME);
            let canonical_index = canonicalize_asset(&nested_index, request_path)?;
            if !canonical_index.starts_with(root_dir) {
                return Err(ArtifactError::PathTraversal {
                    requested_path: request_path.to_string(),
                });
            }
            if !canonical_index.is_file() {
                return Err(ArtifactError::AssetNotFound {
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

/// Returns `true` when `raw_url` is permitted for `WKWebView` navigation (`http://`, `https://`, or `about:blank`).
pub fn is_allowed_navigation_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    resolve_url(trimmed).is_ok()
}

/// Percent-encodes each `/`-separated path segment using RFC 3986 unreserved characters.
///
/// Ensures local HTML filenames containing spaces, `#`, `?`, or `%` form valid loopback URLs.
pub fn encode_url_path_segments(relative_path: &str) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(relative_path.len());
    for (segment_index, segment) in relative_path.split('/').enumerate() {
        if segment_index > 0 {
            encoded.push('/');
        }
        for &byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(char::from(byte));
            } else {
                encoded.push('%');
                encoded.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX_DIGITS[usize::from(byte & 0x0F)]));
            }
        }
    }
    encoded
}

/// Maps a local file's extension to its HTTP `Content-Type` header value.
pub fn mime_type_for_path(path: &Path) -> &'static str {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return "application/octet-stream";
    };

    if extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("wasm") {
        "application/wasm"
    } else if extension.eq_ignore_ascii_case("js") || extension.eq_ignore_ascii_case("mjs") {
        "text/javascript; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("css") {
        "text/css; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("svg") {
        "image/svg+xml"
    } else if extension.eq_ignore_ascii_case("json") {
        "application/json; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("png") {
        "image/png"
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if extension.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else if extension.eq_ignore_ascii_case("webp") {
        "image/webp"
    } else if extension.eq_ignore_ascii_case("ico") {
        "image/x-icon"
    } else if extension.eq_ignore_ascii_case("pdf") {
        "application/pdf"
    } else if extension.eq_ignore_ascii_case("txt") || extension.eq_ignore_ascii_case("md") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// Computes a deterministic metadata fingerprint across a local/WASM Artifact for hot-reload polling.
///
/// For `ResolvedArtifact::LocalFile`, only the single opened file is inspected (never its parent folder).
pub fn compute_artifact_fingerprint(
    artifact: &ResolvedArtifact,
) -> Result<DirectoryFingerprint, ArtifactError> {
    match artifact {
        ResolvedArtifact::Url { .. } => Ok(DirectoryFingerprint {
            entries: Vec::new(),
        }),
        ResolvedArtifact::LocalFile {
            root_dir,
            entry_relative_path,
        } => {
            let file_path = root_dir.join(entry_relative_path);
            let metadata = fs::metadata(&file_path).map_err(|err| ArtifactError::Io {
                context: format!("fingerprint file {}", file_path.display()),
                message: err.to_string(),
            })?;
            let modified_nanos = extract_modified_nanos(&metadata);
            Ok(DirectoryFingerprint {
                entries: vec![FileFingerprintEntry {
                    relative_path: entry_relative_path.clone(),
                    byte_len: metadata.len(),
                    modified_nanos,
                }],
            })
        }
        ResolvedArtifact::LocalDirectory { root_dir, .. }
        | ResolvedArtifact::WasmModule { root_dir, .. } => {
            let mut entries = Vec::new();
            let mut visited_count = 0usize;
            walk_directory_files(
                root_dir,
                root_dir,
                0,
                &mut visited_count,
                &mut |relative_path, file_path| {
                    let metadata = match fs::metadata(file_path) {
                        Ok(meta) => meta,
                        // Skip transient build/atomic-save files that vanish mid-scan.
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            return Ok(WalkControl::Continue);
                        }
                        Err(err) => {
                            return Err(ArtifactError::Io {
                                context: format!("read metadata for {}", file_path.display()),
                                message: err.to_string(),
                            });
                        }
                    };
                    entries.push(FileFingerprintEntry {
                        relative_path,
                        byte_len: metadata.len(),
                        modified_nanos: extract_modified_nanos(&metadata),
                    });
                    Ok(WalkControl::Continue)
                },
            )?;
            entries.sort();
            Ok(DirectoryFingerprint { entries })
        }
    }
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

/// Control-flow signal returned by `walk_directory_files` visitor callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkControl {
    /// Keep descending through remaining entries.
    Continue,
    /// Stop traversal immediately and unwind back to the caller.
    Stop,
}

/// Validates and resolves a raw `http://` or `https://` URL into `ResolvedArtifact::Url`.
/// Fails with `EmptyInput`, `UnsupportedUrlScheme`, or `InvalidUrl` when malformed or containing control/whitespace/backslash characters.
fn resolve_url(raw_url: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let trimmed = strip_matching_quotes(raw_url.trim());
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
    if authority.contains('\\') {
        return Err(ArtifactError::InvalidUrl {
            reason: "URL authority cannot contain backslashes".into(),
        });
    }

    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, right)| right);
    validate_host_port(host_port)?;

    Ok(ResolvedArtifact::Url {
        url: trimmed.to_string(),
    })
}

/// Validates the `host[:port]` authority segment (including bracketed IPv6 literals); fails with `InvalidUrl`.
fn validate_host_port(host_port: &str) -> Result<(), ArtifactError> {
    if host_port.is_empty() {
        return Err(ArtifactError::InvalidUrl {
            reason: "missing URL host".into(),
        });
    }

    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((ipv6_host, after_close)) = after_open.split_once(']') else {
            return Err(ArtifactError::InvalidUrl {
                reason: "unclosed IPv6 host bracket".into(),
            });
        };
        if ipv6_host.is_empty()
            || !ipv6_host
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'))
        {
            return Err(ArtifactError::InvalidUrl {
                reason: "invalid IPv6 host literal".into(),
            });
        }
        if !after_close.is_empty() {
            let Some(port_str) = after_close.strip_prefix(':') else {
                return Err(ArtifactError::InvalidUrl {
                    reason: "unexpected characters after IPv6 host bracket".into(),
                });
            };
            validate_port(port_str)?;
        }
        return Ok(());
    }

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };

    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(ArtifactError::InvalidUrl {
            reason: "invalid URL host".into(),
        });
    }

    if let Some(port_str) = port {
        validate_port(port_str)?;
    }

    Ok(())
}

/// Validates a numeric non-zero TCP port in `1..=65535`; fails with `InvalidUrl`.
fn validate_port(port_str: &str) -> Result<(), ArtifactError> {
    if port_str.is_empty() || !port_str.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ArtifactError::InvalidUrl {
            reason: "invalid URL port".into(),
        });
    }
    let port: u16 = port_str.parse().map_err(|_| ArtifactError::InvalidUrl {
        reason: "URL port out of range".into(),
    })?;
    if port == 0 {
        return Err(ArtifactError::InvalidUrl {
            reason: "URL port must be non-zero".into(),
        });
    }
    Ok(())
}

/// Expands `~/` and canonicalizes a single local renderable file path; fails with `EmptyInput`, `PathTraversal`, `PathNotFound`, `UnsupportedFileType`, or `Io`.
fn resolve_local_html_file(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let trimmed = strip_matching_quotes(raw_path.trim());
    if trimmed.is_empty() {
        return Err(ArtifactError::EmptyInput);
    }

    let path = expand_tilde_path(trimmed)?;
    let canonical_file = canonicalize_path(&path)?;
    resolve_canonical_html_file(canonical_file)
}

/// Builds a `ResolvedArtifact::LocalFile` from an already-canonicalized renderable file path; fails with `UnsupportedFileType` or `Io`.
fn resolve_canonical_html_file(canonical_file: PathBuf) -> Result<ResolvedArtifact, ArtifactError> {
    if !canonical_file.is_file() || !is_renderable_artifact_file(&canonical_file) {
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
        entry_relative_path,
    })
}

/// Validates a local directory containing `index.html` and returns `ResolvedArtifact::LocalDirectory`.
fn resolve_local_html_directory(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let root_dir = validate_directory_with_index(raw_path)?;
    Ok(ResolvedArtifact::LocalDirectory {
        root_dir,
        entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
    })
}

/// Validates a Rust -> WASM Artifact directory containing `index.html` and at least one `.wasm` binary; fails with `MissingWasmModule` if absent.
fn resolve_wasm_directory(raw_path: &str) -> Result<ResolvedArtifact, ArtifactError> {
    let root_dir = validate_directory_with_index(raw_path)?;
    if !directory_contains_wasm(&root_dir)? {
        return Err(ArtifactError::MissingWasmModule {
            directory: root_dir,
        });
    }
    Ok(ResolvedArtifact::WasmModule {
        root_dir,
        entry_relative_path: DEFAULT_ENTRY_FILENAME.to_string(),
    })
}

/// Expands `~/`, canonicalizes a directory path, and verifies `index.html` exists inside it without symlink escape.
fn validate_directory_with_index(raw_path: &str) -> Result<PathBuf, ArtifactError> {
    let trimmed = strip_matching_quotes(raw_path.trim());
    if trimmed.is_empty() {
        return Err(ArtifactError::EmptyInput);
    }

    let path = expand_tilde_path(trimmed)?;
    let canonical_dir = canonicalize_path(&path)?;
    validate_index_inside_directory(&canonical_dir)?;
    Ok(canonical_dir)
}

/// Verifies `DEFAULT_ENTRY_FILENAME` exists as a regular file inside `canonical_dir` and rejects symlink escapes with `PathTraversal`.
fn validate_index_inside_directory(canonical_dir: &Path) -> Result<(), ArtifactError> {
    if !canonical_dir.is_dir() {
        return Err(ArtifactError::MissingEntryPoint {
            directory: canonical_dir.to_path_buf(),
            expected: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    let index_candidate = canonical_dir.join(DEFAULT_ENTRY_FILENAME);
    let canonical_index = fs::canonicalize(&index_candidate).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ArtifactError::MissingEntryPoint {
                directory: canonical_dir.to_path_buf(),
                expected: DEFAULT_ENTRY_FILENAME.to_string(),
            }
        } else {
            ArtifactError::Io {
                context: format!("inspect entry file {}", index_candidate.display()),
                message: err.to_string(),
            }
        }
    })?;

    if !canonical_index.starts_with(canonical_dir) {
        return Err(ArtifactError::PathTraversal {
            requested_path: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    if !canonical_index.is_file() {
        return Err(ArtifactError::MissingEntryPoint {
            directory: canonical_dir.to_path_buf(),
            expected: DEFAULT_ENTRY_FILENAME.to_string(),
        });
    }

    Ok(())
}

/// Canonicalizes a user-supplied filesystem path, mapping `NotFound` to `ArtifactError::PathNotFound`.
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

/// Canonicalizes a loopback asset path under an Artifact root, mapping `NotFound` to `ArtifactError::AssetNotFound`.
fn canonicalize_asset(candidate: &Path, request_path: &str) -> Result<PathBuf, ArtifactError> {
    fs::canonicalize(candidate).map_err(|err| {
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
    })
}

/// Canonical format category for single-file local Artifacts renderable inside `WKWebView` (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderableFileCategory {
    /// HTML document (`.html`, `.htm`).
    Html,
    /// Scalable Vector Graphics image (`.svg`).
    Svg,
    /// Raster image (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`).
    Image,
    /// Portable Document Format (`.pdf`).
    Pdf,
    /// Markdown document (`.md`).
    Markdown,
}

impl RenderableFileCategory {
    /// Short uppercase badge label displayed in the Artifact Panel header and list.
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Svg => "SVG",
            Self::Image => "IMG",
            Self::Pdf => "PDF",
            Self::Markdown => "MD",
        }
    }
}

/// Canonical allowlist of single-file extensions renderable via loopback `ArtifactServer` (`RULE-027`).
pub const RENDERABLE_FILE_EXTENSIONS: &[(&str, RenderableFileCategory)] = &[
    ("html", RenderableFileCategory::Html),
    ("htm", RenderableFileCategory::Html),
    ("svg", RenderableFileCategory::Svg),
    ("png", RenderableFileCategory::Image),
    ("jpg", RenderableFileCategory::Image),
    ("jpeg", RenderableFileCategory::Image),
    ("webp", RenderableFileCategory::Image),
    ("gif", RenderableFileCategory::Image),
    ("pdf", RenderableFileCategory::Pdf),
    ("md", RenderableFileCategory::Markdown),
];

/// Expands a leading `~/` (or bare `~`) path against `$HOME`, rejecting `~otheruser/` and `~//` paths (`RULE-027`).
pub fn expand_tilde_path(raw: &str) -> Result<PathBuf, ArtifactError> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    expand_tilde_path_with_home(raw, home.as_deref())
}

/// Pure testable seam expanding leading `~/` against `home` while rejecting `~otheruser/` and `~//` escapes (`PROG-039`).
pub fn expand_tilde_path_with_home(
    raw: &str,
    home: Option<&Path>,
) -> Result<PathBuf, ArtifactError> {
    if raw == "~" {
        let Some(home_dir) = home.filter(|dir| !dir.as_os_str().is_empty()) else {
            return Err(ArtifactError::Io {
                context: "expand home directory".into(),
                message: "HOME environment variable is not set".into(),
            });
        };
        return Ok(home_dir.to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if rest.starts_with('/') {
            return Err(ArtifactError::PathTraversal {
                requested_path: raw.to_string(),
            });
        }
        let Some(home_dir) = home.filter(|dir| !dir.as_os_str().is_empty()) else {
            return Err(ArtifactError::Io {
                context: "expand home directory".into(),
                message: "HOME environment variable is not set".into(),
            });
        };
        return Ok(home_dir.join(rest));
    }
    if raw.starts_with('~') {
        return Err(ArtifactError::PathTraversal {
            requested_path: raw.to_string(),
        });
    }
    Ok(PathBuf::from(raw))
}

/// Classifies `extension` against `RENDERABLE_FILE_EXTENSIONS` case-insensitively (`RULE-027`).
pub fn classify_renderable_extension(extension: &str) -> Option<RenderableFileCategory> {
    RENDERABLE_FILE_EXTENSIONS
        .iter()
        .find(|(known, _)| extension.eq_ignore_ascii_case(known))
        .map(|(_, category)| *category)
}

/// Returns `true` when `extension` is a single-file format renderable inside the docked Artifact `WKWebView` (`RULE-027`).
pub fn is_renderable_file_extension(extension: &str) -> bool {
    classify_renderable_extension(extension).is_some()
}

/// Returns `true` when `path` carries a single-file extension renderable via loopback `ArtifactServer`.
pub fn is_renderable_artifact_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(is_renderable_file_extension)
}

/// Maps a local Artifact filename's extension to its short header badge label.
fn badge_label_for_filename(filename: &str) -> &'static str {
    Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .and_then(classify_renderable_extension)
        .map_or("HTML", RenderableFileCategory::badge_label)
}

/// Scans `root_dir` within scan limits and returns `true` if any non-symlink `.wasm` file is found.
fn directory_contains_wasm(root_dir: &Path) -> Result<bool, ArtifactError> {
    let mut found = false;
    let mut visited_count = 0usize;
    walk_directory_files(
        root_dir,
        root_dir,
        0,
        &mut visited_count,
        &mut |_relative_path, file_path| {
            let is_wasm = file_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("wasm"));
            if is_wasm {
                found = true;
                return Ok(WalkControl::Stop);
            }
            Ok(WalkControl::Continue)
        },
    )?;
    Ok(found)
}

/// Recursively visits non-symlink files under `current_dir` up to `MAX_DIRECTORY_SCAN_DEPTH` and `MAX_SCANNED_ENTRIES`, skipping build/VCS noise directories.
fn walk_directory_files<F>(
    root_dir: &Path,
    current_dir: &Path,
    depth: usize,
    visited_count: &mut usize,
    visit: &mut F,
) -> Result<WalkControl, ArtifactError>
where
    F: FnMut(String, &Path) -> Result<WalkControl, ArtifactError>,
{
    if depth > MAX_DIRECTORY_SCAN_DEPTH || *visited_count >= MAX_SCANNED_ENTRIES {
        return Ok(WalkControl::Continue);
    }

    let read_dir = match fs::read_dir(current_dir) {
        Ok(entries) => entries,
        // Transient directory removal during a rebuild should not abort fingerprinting.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(WalkControl::Continue),
        Err(err) => {
            return Err(ArtifactError::Io {
                context: format!("scan directory {}", current_dir.display()),
                message: err.to_string(),
            });
        }
    };

    for entry_result in read_dir {
        if *visited_count >= MAX_SCANNED_ENTRIES {
            break;
        }
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(ArtifactError::Io {
                    context: format!("read directory entry in {}", current_dir.display()),
                    message: err.to_string(),
                });
            }
        };
        // Clamp at usize::MAX because visited_count only enforces MAX_SCANNED_ENTRIES.
        *visited_count = visited_count.saturating_add(1);

        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(ArtifactError::Io {
                    context: format!("inspect file type {}", path.display()),
                    message: err.to_string(),
                });
            }
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if let Some(name) = path.file_name().and_then(|value| value.to_str())
                && SKIPPED_DIRECTORY_NAMES.contains(&name)
            {
                continue;
            }
            if walk_directory_files(root_dir, &path, depth + 1, visited_count, visit)?
                == WalkControl::Stop
            {
                return Ok(WalkControl::Stop);
            }
        } else if file_type.is_file()
            && let Ok(relative) = path.strip_prefix(root_dir)
        {
            let normalized = relative.to_string_lossy().replace('\\', "/");
            if visit(normalized, &path)? == WalkControl::Stop {
                return Ok(WalkControl::Stop);
            }
        }
    }

    Ok(WalkControl::Continue)
}

/// Extracts file modification time in nanoseconds since `UNIX_EPOCH`, returning `None` if unavailable or pre-epoch.
fn extract_modified_nanos(metadata: &fs::Metadata) -> Option<u128> {
    metadata
        .modified()
        .ok()
        .and_then(|timestamp| timestamp.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
}

/// Extracts a URL scheme from raw input only when followed by `//` or matching an explicit non-HTTP scheme blocklist.
fn extract_url_scheme_for_input(value: &str) -> Option<&str> {
    let scheme = extract_url_scheme(value)?;
    let rest = &value[scheme.len() + 1..];
    if rest.starts_with("//") {
        return Some(scheme);
    }
    if EXPLICIT_NON_HTTP_SCHEMES
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
    {
        return Some(scheme);
    }
    None
}

/// Extracts an RFC 3986 scheme prefix before `:`, returning `None` when absent or containing invalid scheme characters.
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

/// Strips matching outer single or double quotes and trims inner whitespace; leaves unquoted strings unchanged.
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

/// Percent-decodes a URL path segment into valid UTF-8, rejecting truncated escapes, invalid hex, NUL bytes, or invalid UTF-8 as `ArtifactError::PathTraversal`.
pub(crate) fn percent_decode_path(
    encoded: &str,
    original_request: &str,
) -> Result<String, ArtifactError> {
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

/// Converts an ASCII hexadecimal digit byte to its `0..=15` nibble value, returning `None` for non-hex bytes.
const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Reads the Unix epoch modification time (in whole seconds) for a local artifact path, resolving relative paths against `session_cwd`.
pub fn artifact_file_modified_epoch_secs(
    raw_path: &str,
    session_cwd: Option<&str>,
) -> Option<u64> {
    let resolved = crate::artifact_discovery::resolve_relative_artifact_path(raw_path, session_cwd);
    let expanded = expand_tilde_path(&resolved).ok()?;
    let metadata = fs::metadata(expanded).ok()?;
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

/// Formats the concise `Last updated` telemetry label rendered in the Artifacts drawer footer.
pub fn format_artifacts_last_updated_label(
    latest_epoch_secs: Option<u64>,
    now_epoch_secs: u64,
    total_count: usize,
    is_refreshing: bool,
) -> String {
    if is_refreshing {
        return "Refreshing\u{2026}".to_string();
    }
    if total_count == 0 {
        return "No artifacts yet".to_string();
    }
    let noun = if total_count == 1 {
        "artifact"
    } else {
        "artifacts"
    };
    match latest_epoch_secs {
        Some(epoch_secs) => {
            let age = crate::tickets::format_compact_relative_age(epoch_secs, now_epoch_secs);
            if age == "now" {
                format!("Last updated just now \u{00B7} {total_count} {noun}")
            } else {
                format!("Last updated {age} ago \u{00B7} {total_count} {noun}")
            }
        }
        None => format!("{total_count} {noun}"),
    }
}
