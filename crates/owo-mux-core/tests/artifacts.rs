use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    ArtifactError, ArtifactKind, ArtifactOpenRoute, ArtifactResolver, ArtifactTarget,
    DEFAULT_ENTRY_FILENAME, ResolvedArtifact, WebViewBounds, compute_artifact_fingerprint,
    encode_url_path_segments, is_allowed_navigation_url, mime_type_for_path,
};

static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(1);

struct TempFixtureDir {
    path: PathBuf,
}

impl TempFixtureDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "owo-mux-artifacts-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&directory)?;
        Ok(Self { path: directory })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, relative_path: &str, bytes: &[u8]) -> Result<PathBuf, std::io::Error> {
        let full = self.path.join(relative_path);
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
        "  'https://www.figma.com/board/abc123'  ".into(),
    ))?;
    assert_eq!(https.kind(), ArtifactKind::LiveUrl);
    assert_eq!(
        https,
        ResolvedArtifact::Url {
            url: "https://www.figma.com/board/abc123".into()
        }
    );

    let ipv6 = ArtifactResolver::resolve_target(&ArtifactTarget::Url(
        "http://[::1]:8080/dashboard".into(),
    ))?;
    assert_eq!(
        ipv6,
        ResolvedArtifact::Url {
            url: "http://[::1]:8080/dashboard".into()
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
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("https://".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "missing URL host".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url(
            "https://example.com/has space".into()
        )),
        Err(ArtifactError::InvalidUrl {
            reason: "URL cannot contain whitespace or control characters".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http:///missing-host".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "missing URL host".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http://[::1".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "unclosed IPv6 host bracket".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http://example.com:abc".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "invalid URL port".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http://example.com:99999".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "URL port out of range".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("http://\\@example.com".into())),
        Err(ArtifactError::InvalidUrl {
            reason: "URL authority cannot contain backslashes".into()
        })
    );
}

#[test]
fn open_target_routes_local_files_in_app_and_web_urls_to_the_default_browser()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("open-route")?;
    let html_path = fixture.write_file("report.html", b"<html></html>")?;
    assert!(matches!(
        ArtifactResolver::route_open_target(&html_path.to_string_lossy())?,
        ArtifactOpenRoute::InApp(ResolvedArtifact::LocalFile { .. })
    ));
    assert_eq!(
        ArtifactResolver::route_open_target("https://claude.ai/artifact/abc")?,
        ArtifactOpenRoute::DefaultBrowser("https://claude.ai/artifact/abc".into())
    );
    assert_eq!(
        ArtifactResolver::route_open_target("http://127.0.0.1:3000/preview")?,
        ArtifactOpenRoute::DefaultBrowser("http://127.0.0.1:3000/preview".into())
    );
    for (raw, scheme) in [
        ("javascript:alert(1)", "javascript"),
        ("data:text/html,<h1>x</h1>", "data"),
        ("file:///etc/passwd", "file"),
        ("owo-ui://mux/", "owo-ui"),
    ] {
        assert_eq!(
            ArtifactResolver::route_open_target(raw),
            Err(ArtifactError::UnsupportedUrlScheme {
                scheme: scheme.into()
            })
        );
    }
    assert!(matches!(
        ArtifactResolver::route_open_target("https://example.com/\"x\"<b>"),
        Err(ArtifactError::InvalidUrl { .. })
    ));
    assert!(matches!(
        ArtifactResolver::route_open_target(&fixture.path().join("missing.html").to_string_lossy()),
        Err(ArtifactError::PathNotFound { .. })
    ));
    Ok(())
}

#[test]
fn single_local_html_file_serves_only_itself_and_never_exposes_sibling_files()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("single-html")?;
    let html_path = fixture.write_file("diagram.html", b"<html><body>hi</body></html>")?;
    let sibling_secret = fixture.write_file("sibling-secret.txt", b"do not expose")?;
    let note_path = fixture.write_file("notes.txt", b"plain text")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
        html_path.to_string_lossy().into_owned(),
    ))?;
    assert_eq!(resolved.kind(), ArtifactKind::LocalHtmlFile);
    assert_eq!(resolved.entry_relative_path(), Some("diagram.html"));

    let entry_asset = ArtifactResolver::resolve_asset(&resolved, "/")?;
    assert_eq!(entry_asset.path, fs::canonicalize(&html_path)?);
    assert_eq!(entry_asset.content_type, "text/html; charset=utf-8");

    let dot_asset = ArtifactResolver::resolve_asset(&resolved, "/.")?;
    assert_eq!(dot_asset.path, fs::canonicalize(&html_path)?);

    let named_entry = ArtifactResolver::resolve_asset(&resolved, "/diagram.html?v=2#main")?;
    assert_eq!(named_entry.path, fs::canonicalize(&html_path)?);

    let sibling_err = ArtifactResolver::resolve_asset(&resolved, "/sibling-secret.txt");
    assert_eq!(
        sibling_err,
        Err(ArtifactError::AssetNotFound {
            requested_path: "/sibling-secret.txt".into()
        })
    );

    let before_fingerprint = compute_artifact_fingerprint(&resolved)?;
    fs::write(&sibling_secret, b"modified unrelated sibling file")?;
    let after_sibling_change = compute_artifact_fingerprint(&resolved)?;
    assert_eq!(before_fingerprint, after_sibling_change);

    fs::write(&html_path, b"<html><body>updated</body></html>")?;
    let after_html_change = compute_artifact_fingerprint(&resolved)?;
    assert_ne!(before_fingerprint, after_html_change);

    let canonical_note = fs::canonicalize(&note_path)?;
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
            note_path.to_string_lossy().into_owned(),
        )),
        Err(ArtifactError::UnsupportedFileType {
            path: canonical_note
        })
    );

    let missing_path = fixture.path().join("missing.html");
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
            missing_path.to_string_lossy().into_owned(),
        )),
        Err(ArtifactError::PathNotFound { path: missing_path })
    );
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
    assert_eq!(resolved.entry_relative_path(), Some(DEFAULT_ENTRY_FILENAME));

    let root_asset = ArtifactResolver::resolve_asset(&resolved, "/")?;
    assert_eq!(root_asset.path, fs::canonicalize(&index_path)?);
    assert_eq!(root_asset.content_type, "text/html; charset=utf-8");

    let svg_asset = ArtifactResolver::resolve_asset(&resolved, "/assets/arch.svg")?;
    assert_eq!(svg_asset.path, fs::canonicalize(&svg_path)?);
    assert_eq!(svg_asset.content_type, "image/svg+xml");

    let js_asset = ArtifactResolver::resolve_asset(&resolved, "assets/app.js")?;
    assert_eq!(js_asset.path, fs::canonicalize(&js_path)?);
    assert_eq!(js_asset.content_type, "text/javascript; charset=utf-8");

    assert_eq!(
        ArtifactResolver::resolve_asset(&resolved, "/assets/does-not-exist.png"),
        Err(ArtifactError::AssetNotFound {
            requested_path: "/assets/does-not-exist.png".into()
        })
    );

    let empty_dir = TempFixtureDir::new("empty-html-dir")?;
    let canonical_empty = fs::canonicalize(empty_dir.path())?;
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
            empty_dir.path().to_string_lossy().into_owned(),
        )),
        Err(ArtifactError::MissingEntryPoint {
            directory: canonical_empty,
            expected: DEFAULT_ENTRY_FILENAME.into(),
        })
    );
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

    let wasm_asset = ArtifactResolver::resolve_asset(&resolved, "/pkg/viz.wasm")?;
    assert_eq!(wasm_asset.path, fs::canonicalize(&wasm_path)?);
    assert_eq!(wasm_asset.content_type, "application/wasm");

    let no_wasm_dir = TempFixtureDir::new("wasm-missing")?;
    no_wasm_dir.write_file("index.html", b"<p>no wasm</p>")?;
    let canonical_no_wasm = fs::canonicalize(no_wasm_dir.path())?;
    assert_eq!(
        ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
            no_wasm_dir.path().to_string_lossy().into_owned(),
        )),
        Err(ArtifactError::MissingWasmModule {
            directory: canonical_no_wasm
        })
    );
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
        assert_eq!(
            ArtifactResolver::resolve_asset(&resolved, attack),
            Err(ArtifactError::PathTraversal {
                requested_path: attack.into()
            })
        );
    }

    let url_artifact =
        ArtifactResolver::resolve_target(&ArtifactTarget::Url("https://example.com".into()))?;
    assert_eq!(
        ArtifactResolver::resolve_asset(&url_artifact, "/index.html"),
        Err(ArtifactError::AssetNotFound {
            requested_path: "/index.html".into()
        })
    );
    Ok(())
}

#[test]
fn parses_and_resolves_user_input_including_special_filenames()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        ArtifactResolver::parse_user_input("  'https://localhost:5173/app'  ")?,
        ArtifactTarget::Url("https://localhost:5173/app".into())
    );

    let html_dir = TempFixtureDir::new("parse-html")?;
    let html_file = html_dir.write_file("report:v2 #1 (50%).html", b"<h1>hi</h1>")?;
    assert_eq!(
        ArtifactResolver::parse_user_input(&html_file.to_string_lossy())?,
        ArtifactTarget::LocalHtmlFile(html_file.to_string_lossy().into_owned())
    );
    let resolved_file = ArtifactResolver::resolve_user_input(&html_file.to_string_lossy())?;
    assert_eq!(resolved_file.kind(), ArtifactKind::LocalHtmlFile);

    let encoded = encode_url_path_segments("my report #1 (50%)/index.html");
    assert_eq!(encoded, "my%20report%20%231%20%2850%25%29/index.html");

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
fn navigation_allowlist_and_mime_types_match_spec() {
    assert!(is_allowed_navigation_url(
        "http://127.0.0.1:41234/index.html"
    ));
    assert!(is_allowed_navigation_url("https://www.figma.com/board/abc"));
    assert!(is_allowed_navigation_url("about:blank"));
    assert!(!is_allowed_navigation_url("file:///etc/passwd"));
    assert!(!is_allowed_navigation_url("javascript:alert(1)"));
    assert!(!is_allowed_navigation_url("ssh://devbox"));
    assert!(!is_allowed_navigation_url("data:text/html,hi"));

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
    assert_eq!(mime_type_for_path(Path::new("a.pdf")), "application/pdf");
    assert_eq!(mime_type_for_path(Path::new("a.PDF")), "application/pdf");
    assert_eq!(
        mime_type_for_path(Path::new("a.bin")),
        "application/octet-stream"
    );
}

#[test]
fn resolves_single_file_renderable_images_svg_and_pdf_with_strict_confinement()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempFixtureDir::new("single-renderable")?;
    let sibling_secret = fixture.write_file("secret.txt", b"do not leak")?;
    assert!(sibling_secret.is_file());

    let cases = [
        ("diagram.svg", "image/svg+xml", "SVG"),
        ("chart.png", "image/png", "IMG"),
        ("photo.jpg", "image/jpeg", "IMG"),
        ("photo.jpeg", "image/jpeg", "IMG"),
        ("hero.webp", "image/webp", "IMG"),
        ("anim.gif", "image/gif", "IMG"),
        ("spec.pdf", "application/pdf", "PDF"),
        ("notes.md", "text/plain; charset=utf-8", "MD"),
    ];

    for (filename, expected_mime, expected_badge) in cases {
        let path = fixture.write_file(filename, b"test-payload")?;
        let resolved = ArtifactResolver::resolve_user_input(&path.to_string_lossy())?;
        assert_eq!(resolved.kind(), ArtifactKind::LocalHtmlFile);
        assert_eq!(resolved.badge_label(), expected_badge);
        assert_eq!(resolved.entry_relative_path(), Some(filename));

        let asset = ArtifactResolver::resolve_asset(&resolved, "/")?;
        assert_eq!(asset.path, fs::canonicalize(&path)?);
        assert_eq!(asset.content_type, expected_mime);

        assert_eq!(
            ArtifactResolver::resolve_asset(&resolved, "/secret.txt"),
            Err(ArtifactError::AssetNotFound {
                requested_path: "/secret.txt".into()
            })
        );
    }

    for rejected in ["main.rs", "data.json"] {
        let path = fixture.write_file(rejected, b"nope")?;
        let canonical = fs::canonicalize(&path)?;
        assert_eq!(
            ArtifactResolver::resolve_user_input(&path.to_string_lossy()),
            Err(ArtifactError::UnsupportedFileType { path: canonical })
        );
    }

    Ok(())
}

#[test]
fn expands_leading_home_tilde_and_rejects_other_user_or_double_slash_tilde_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempFixtureDir::new("fake-home")?;
    let report = home.write_file("reports/audit.html", b"<h1>ok</h1>")?;

    assert_eq!(
        owo_mux_core::expand_tilde_path_with_home("~", Some(home.path()))?,
        home.path()
    );
    let expanded =
        owo_mux_core::expand_tilde_path_with_home("~/reports/audit.html", Some(home.path()))?;
    assert_eq!(expanded, report);

    assert_eq!(
        owo_mux_core::expand_tilde_path_with_home("~//etc/passwd", Some(home.path())),
        Err(ArtifactError::PathTraversal {
            requested_path: "~//etc/passwd".into()
        })
    );
    assert_eq!(
        owo_mux_core::expand_tilde_path_with_home(
            "~otheruser/reports/audit.html",
            Some(home.path())
        ),
        Err(ArtifactError::PathTraversal {
            requested_path: "~otheruser/reports/audit.html".into()
        })
    );
    assert_eq!(
        owo_mux_core::expand_tilde_path_with_home("~/reports/audit.html", None),
        Err(ArtifactError::Io {
            context: "expand home directory".into(),
            message: "HOME environment variable is not set".into()
        })
    );

    assert_eq!(
        ArtifactResolver::resolve_user_input("~otheruser/secret.html"),
        Err(ArtifactError::PathTraversal {
            requested_path: "~otheruser/secret.html".into()
        })
    );
    assert_eq!(
        ArtifactResolver::resolve_user_input("~//etc/passwd"),
        Err(ArtifactError::PathTraversal {
            requested_path: "~//etc/passwd".into()
        })
    );
    Ok(())
}

#[test]
fn webview_bounds_validates_and_clamps_logical_coordinates()
-> Result<(), Box<dyn std::error::Error>> {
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
    Ok(())
}
