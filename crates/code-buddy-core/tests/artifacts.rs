use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use code_buddy_core::{
    ArtifactError, ArtifactKind, ArtifactResolver, ArtifactTarget, ArtifactWebViewPlan,
    ResolvedArtifact, WebViewBounds, compute_artifact_fingerprint, mime_type_for_path,
};

static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(1);

struct TempFixtureDir {
    path: PathBuf,
}

impl TempFixtureDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "code-buddy-artifacts-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) -> Result<PathBuf, std::io::Error> {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&full, bytes)?;
        Ok(full)
    }
}

impl Drop for TempFixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn resolves_valid_http_and_https_url_artifacts() -> Result<(), Box<dyn std::error::Error>> {
    let http = ArtifactResolver::resolve_target(&ArtifactTarget::Url(
        "http://127.0.0.1:3000/preview?tab=1#top".into(),
    ))?;
    assert_eq!(http.kind(), ArtifactKind::LiveUrl);
    assert_eq!(
        http,
        ResolvedArtifact::Url {
            url: "http://127.0.0.1:3000/preview?tab=1#top".into()
        }
    );
    assert_eq!(http.root_dir(), None);

    let https = ArtifactResolver::resolve_target(&ArtifactTarget::Url(
        "  https://www.figma.com/board/abc123  ".into(),
    ))?;
    assert_eq!(https.kind(), ArtifactKind::LiveUrl);
    assert_eq!(
        https,
        ResolvedArtifact::Url {
            url: "https://www.figma.com/board/abc123".into()
        }
    );
    Ok(())
}

#[test]
fn rejects_disallowed_or_malformed_url_artifacts() {
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("   ".into())),
        Err(ArtifactError::EmptyInput)
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("javascript:alert(1)".into())),
        Err(ArtifactError::UnsupportedUrlScheme {
            scheme: "javascript".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("file:///etc/passwd".into())),
        Err(ArtifactError::UnsupportedUrlScheme {
            scheme: "file".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("data:text/html,<h1>x</h1>".into())),
        Err(ArtifactError::UnsupportedUrlScheme {
            scheme: "data".into()
        })
    );
    assert!(matches!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("https://".into())),
        Err(ArtifactError::InvalidUrl { .. })
    ));
    assert!(matches!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url(
            "https://example.com/has space".into()
        )),
        Err(ArtifactError::InvalidUrl { .. })
    ));
    assert!(matches!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http:///missing-host".into())),
        Err(ArtifactError::InvalidUrl { .. })
    ));
}

#[test]
fn resolves_single_local_html_file_and_sibling_assets() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("single-html")?;
    let html_path = fixture.write_file("diagram.html", b"<html><body>hi</body></html>")?;
    let css_path = fixture.write_file("theme.css", b"body { color: white; }")?;
    let note_path = fixture.write_file("notes.txt", b"plain text")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
        html_path.to_string_lossy().into_owned(),
    ))?;
    assert_eq!(resolved.kind(), ArtifactKind::LocalHtmlFile);
    assert_eq!(resolved.entry_relative_path(), Some("diagram.html"));

    let entry_asset = ArtifactResolver::resolve_asset(&resolved, "/")?;
    assert_eq!(entry_asset.path, fs::canonicalize(&html_path)?);
    assert_eq!(entry_asset.content_type, "text/html; charset=utf-8");

    let css_asset = ArtifactResolver::resolve_asset(&resolved, "/theme.css?v=2#main")?;
    assert_eq!(css_asset.path, fs::canonicalize(&css_path)?);
    assert_eq!(css_asset.content_type, "text/css; charset=utf-8");

    let non_html_err = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
        note_path.to_string_lossy().into_owned(),
    ));
    assert!(matches!(
        non_html_err,
        Err(ArtifactError::UnsupportedFileType { .. })
    ));

    let missing_err = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
        fixture
            .path()
            .join("missing.html")
            .to_string_lossy()
            .into_owned(),
    ));
    assert!(matches!(
        missing_err,
        Err(ArtifactError::PathNotFound { .. })
    ));
    Ok(())
}

#[test]
fn resolves_local_html_folder_and_nested_relative_assets() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = TempFixtureDir::new("html-dir")?;
    let index_path = fixture.write_file("index.html", b"<!doctype html>")?;
    let svg_path = fixture.write_file("assets/arch.svg", b"<svg></svg>")?;
    let js_path = fixture.write_file("assets/app.js", b"console.log(1);")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        fixture.path().to_string_lossy().into_owned(),
    ))?;
    assert_eq!(resolved.kind(), ArtifactKind::LocalHtmlDirectory);
    assert_eq!(resolved.entry_relative_path(), Some("index.html"));

    let root_asset = ArtifactResolver::resolve_asset(&resolved, "/")?;
    assert_eq!(root_asset.path, fs::canonicalize(&index_path)?);
    assert_eq!(root_asset.content_type, "text/html; charset=utf-8");

    let svg_asset = ArtifactResolver::resolve_asset(&resolved, "/assets/arch.svg")?;
    assert_eq!(svg_asset.path, fs::canonicalize(&svg_path)?);
    assert_eq!(svg_asset.content_type, "image/svg+xml");

    let js_asset = ArtifactResolver::resolve_asset(&resolved, "assets/app.js")?;
    assert_eq!(js_asset.path, fs::canonicalize(&js_path)?);
    assert_eq!(js_asset.content_type, "text/javascript; charset=utf-8");

    let missing = ArtifactResolver::resolve_asset(&resolved, "/assets/does-not-exist.png");
    assert_eq!(
        missing,
        Err(ArtifactError::AssetNotFound {
            requested_path: "/assets/does-not-exist.png".into()
        })
    );

    let empty_dir = TempFixtureDir::new("empty-html-dir")?;
    let no_index = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        empty_dir.path().to_string_lossy().into_owned(),
    ));
    assert!(matches!(
        no_index,
        Err(ArtifactError::MissingEntryPoint { .. })
    ));
    Ok(())
}

#[test]
fn resolves_wasm_module_directory_and_requires_index_and_wasm()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("wasm-dir")?;
    fixture.write_file("index.html", b"<canvas></canvas>")?;
    let wasm_path = fixture.write_file("pkg/viz.wasm", b"\0asm\x01\x00\x00\x00")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        fixture.path().to_string_lossy().into_owned(),
    ))?;
    assert_eq!(resolved.kind(), ArtifactKind::WasmModuleDirectory);
    if let ResolvedArtifact::WasmModule { wasm_files, .. } = &resolved {
        assert_eq!(wasm_files, &vec!["pkg/viz.wasm".to_string()]);
    } else {
        return Err("expected ResolvedArtifact::WasmModule".into());
    }

    let wasm_asset = ArtifactResolver::resolve_asset(&resolved, "/pkg/viz.wasm")?;
    assert_eq!(wasm_asset.path, fs::canonicalize(&wasm_path)?);
    assert_eq!(wasm_asset.content_type, "application/wasm");

    let no_wasm_dir = TempFixtureDir::new("wasm-missing")?;
    no_wasm_dir.write_file("index.html", b"<p>no wasm</p>")?;
    let missing_wasm = ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        no_wasm_dir.path().to_string_lossy().into_owned(),
    ));
    assert!(matches!(
        missing_wasm,
        Err(ArtifactError::MissingWasmModule { .. })
    ));
    Ok(())
}

#[test]
fn blocks_directory_traversal_encoded_dots_and_symlink_escapes()
-> Result<(), Box<dyn std::error::Error>> {
    let outer = TempFixtureDir::new("outer-secret")?;
    let secret = outer.write_file("secret.txt", b"top-secret")?;

    let root = TempFixtureDir::new("safe-root")?;
    root.write_file("index.html", b"<h1>ok</h1>")?;
    symlink(&secret, root.path().join("escaped.txt"))?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        root.path().to_string_lossy().into_owned(),
    ))?;

    for attack in [
        "/../secret.txt",
        "/assets/../../secret.txt",
        "/%2e%2e/secret.txt",
        "/%2E%2E%2Fsecret.txt",
        "/\\..\\secret.txt",
        "/index.html%00.png",
        "/escaped.txt",
    ] {
        let result = ArtifactResolver::resolve_asset(&resolved, attack);
        assert!(
            matches!(result, Err(ArtifactError::PathTraversal { .. })),
            "expected PathTraversal for {attack}, got {result:?}"
        );
    }

    let url_artifact =
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("https://example.com".into()))?;
    assert!(matches!(
        ArtifactResolver::resolve_asset(&url_artifact, "/index.html"),
        Err(ArtifactError::AssetNotFound { .. })
    ));
    Ok(())
}

#[test]
fn parses_user_input_into_correct_artifact_target() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        ArtifactResolver::parse_user_input("  'https://localhost:5173/app'  ")?,
        ArtifactTarget::Url("https://localhost:5173/app".into())
    );

    let html_dir = TempFixtureDir::new("parse-html")?;
    let html_file = html_dir.write_file("report.html", b"<h1>hi</h1>")?;
    assert_eq!(
        ArtifactResolver::parse_user_input(&html_file.to_string_lossy())?,
        ArtifactTarget::LocalHtmlFile(html_file.to_string_lossy().into_owned())
    );

    html_dir.write_file("index.html", b"<h1>index</h1>")?;
    assert_eq!(
        ArtifactResolver::parse_user_input(&html_dir.path().to_string_lossy())?,
        ArtifactTarget::LocalHtmlDirectory(html_dir.path().to_string_lossy().into_owned())
    );

    html_dir.write_file("viz.wasm", b"\0asm\x01\x00\x00\x00")?;
    assert_eq!(
        ArtifactResolver::parse_user_input(&html_dir.path().to_string_lossy())?,
        ArtifactTarget::WasmModuleDirectory(html_dir.path().to_string_lossy().into_owned())
    );
    Ok(())
}

#[test]
fn directory_fingerprint_detects_local_file_changes() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("fingerprint")?;
    fixture.write_file("index.html", b"<h1>v1</h1>")?;
    fixture.write_file("module.wasm", b"\0asm\x01\x00\x00\x00")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        fixture.path().to_string_lossy().into_owned(),
    ))?;

    let before = compute_artifact_fingerprint(&resolved)?;
    let same = compute_artifact_fingerprint(&resolved)?;
    assert_eq!(before, same);

    fixture.write_file("index.html", b"<h1>v2 with extra bytes</h1>")?;
    let after = compute_artifact_fingerprint(&resolved)?;
    assert_ne!(before, after);
    Ok(())
}

#[test]
fn mime_types_cover_web_and_wasm_assets() {
    assert_eq!(
        mime_type_for_path(Path::new("a.html")),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        mime_type_for_path(Path::new("a.HTM")),
        "text/html; charset=utf-8"
    );
    assert_eq!(mime_type_for_path(Path::new("a.wasm")), "application/wasm");
    assert_eq!(
        mime_type_for_path(Path::new("a.js")),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        mime_type_for_path(Path::new("a.mjs")),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        mime_type_for_path(Path::new("a.css")),
        "text/css; charset=utf-8"
    );
    assert_eq!(mime_type_for_path(Path::new("a.svg")), "image/svg+xml");
    assert_eq!(
        mime_type_for_path(Path::new("a.json")),
        "application/json; charset=utf-8"
    );
    assert_eq!(mime_type_for_path(Path::new("a.png")), "image/png");
    assert_eq!(
        mime_type_for_path(Path::new("a.bin")),
        "application/octet-stream"
    );
}

#[test]
fn webview_plan_mounts_lazily_clamps_bounds_and_tears_down_on_close()
-> Result<(), Box<dyn std::error::Error>> {
    let mut plan = ArtifactWebViewPlan::new();
    assert!(!plan.is_panel_open());
    assert!(!plan.should_mount_webview());
    assert_eq!(plan.active_artifact(), None);
    assert_eq!(plan.synced_bounds(), None);

    // Opening the panel with no artifact selected still keeps WebKit unmounted.
    plan.set_panel_open(true);
    assert!(plan.is_panel_open());
    assert!(!plan.should_mount_webview());

    // Zero/negative/NaN bounds are rejected so WKWebView never receives invalid frames.
    assert_eq!(WebViewBounds::from_logical(10.0, 20.0, 0.0, 400.0), None);
    assert_eq!(WebViewBounds::from_logical(10.0, 20.0, 300.0, -5.0), None);
    assert_eq!(
        WebViewBounds::from_logical(f32::NAN, 20.0, 300.0, 400.0),
        None
    );

    let bounds =
        WebViewBounds::from_logical(640.4, 88.6, 512.2, 700.8).ok_or("expected valid bounds")?;
    assert_eq!(
        bounds,
        WebViewBounds {
            x: 640,
            y: 89,
            width: 512,
            height: 701,
        }
    );

    let url_artifact =
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("https://example.com".into()))?;
    plan.open_artifact(url_artifact.clone());
    assert!(plan.is_panel_open());
    assert!(plan.should_mount_webview());
    assert_eq!(plan.active_artifact(), Some(&url_artifact));
    assert!(plan.update_bounds(bounds));
    assert!(!plan.update_bounds(bounds));

    // Closing tears down WebKit completely.
    plan.close();
    assert!(!plan.is_panel_open());
    assert!(!plan.should_mount_webview());
    assert_eq!(plan.active_artifact(), None);
    assert_eq!(plan.synced_bounds(), None);
    Ok(())
}
