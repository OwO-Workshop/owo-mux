use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use code_buddy_app::artifact_server::{
    ArtifactServer, REVISION_ENDPOINT_PATH, materialize_sample_html_artifact,
    materialize_sample_wasm_artifact,
};
use code_buddy_core::{ArtifactKind, ArtifactResolver, ArtifactTarget};

/// HTTP test client read/write timeout keeping integration tests deterministic.
const TEST_HTTP_TIMEOUT: Duration = Duration::from_secs(2);
/// Byte length of the HTTP header terminator (`\r\n\r\n`).
const HTTP_HEADER_TERMINATOR_LEN: usize = 4;

static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "code-buddy-server-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative_path: &str, bytes: &[u8]) -> Result<PathBuf, std::io::Error> {
        let full = self.path.join(relative_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&full, bytes)?;
        Ok(full)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct HttpResponse {
    status_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn send_http_request_with_host(
    server: &ArtifactServer,
    method: &str,
    path: &str,
    host: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(server.listen_address())?;
    stream.set_read_timeout(Some(TEST_HTTP_TIMEOUT))?;
    stream.set_write_timeout(Some(TEST_HTTP_TIMEOUT))?;

    let request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let split_index = raw
        .windows(HTTP_HEADER_TERMINATOR_LEN)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("missing HTTP header terminator")?;
    let header_text = std::str::from_utf8(&raw[..split_index])?;
    let body = raw[split_index + HTTP_HEADER_TERMINATOR_LEN..].to_vec();

    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().ok_or("missing HTTP status line")?.to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }

    Ok(HttpResponse {
        status_line,
        headers,
        body,
    })
}

fn send_http_request(
    server: &ArtifactServer,
    method: &str,
    path: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let host = server.listen_address().to_string();
    send_http_request_with_host(server, method, path, &host)
}

#[test]
fn serves_html_css_js_svg_and_wasm_with_exact_mime_types() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = TempDir::new("mime-types")?;
    fixture.write("index.html", b"<!doctype html><h1>Hello</h1>")?;
    fixture.write("assets/app.css", b"body { background: #0b0e14; }")?;
    fixture.write("assets/app.js", b"export const ok = true;")?;
    fixture.write(
        "assets/icon.svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'/>",
    )?;
    fixture.write("assets/viz.wasm", b"\0asm\x01\x00\x00\x00")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        fixture.path().to_string_lossy().into_owned(),
    ))?;

    let server = ArtifactServer::start()?;
    assert!(server.base_url().starts_with("http://127.0.0.1:"));

    let entry_url = server.mount(resolved)?;
    assert_eq!(entry_url, format!("{}/index.html", server.base_url()));

    let html = send_http_request(&server, "GET", "/")?;
    assert_eq!(html.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        html.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(html.header("cache-control"), Some("no-store"));
    assert_eq!(html.body, b"<!doctype html><h1>Hello</h1>");

    let css = send_http_request(&server, "GET", "/assets/app.css")?;
    assert_eq!(css.status_line, "HTTP/1.1 200 OK");
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));

    let js = send_http_request(&server, "GET", "/assets/app.js")?;
    assert_eq!(js.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        js.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );

    let svg = send_http_request(&server, "GET", "/assets/icon.svg")?;
    assert_eq!(svg.status_line, "HTTP/1.1 200 OK");
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));

    let wasm = send_http_request(&server, "GET", "/assets/viz.wasm")?;
    assert_eq!(wasm.status_line, "HTTP/1.1 200 OK");
    assert_eq!(wasm.header("content-type"), Some("application/wasm"));
    assert_eq!(wasm.body, b"\0asm\x01\x00\x00\x00");

    let head = send_http_request(&server, "HEAD", "/assets/viz.wasm")?;
    assert_eq!(head.status_line, "HTTP/1.1 200 OK");
    assert_eq!(head.header("content-type"), Some("application/wasm"));
    assert_eq!(head.header("content-length"), Some("8"));
    assert!(head.body.is_empty());

    let post = send_http_request(&server, "POST", "/index.html")?;
    assert_eq!(post.status_line, "HTTP/1.1 405 Method Not Allowed");
    Ok(())
}

#[test]
fn rejects_traversal_dns_rebinding_and_missing_assets_with_exact_status_codes()
-> Result<(), Box<dyn std::error::Error>> {
    let outer = TempDir::new("outer")?;
    let secret = outer.write("secret.txt", b"do-not-leak")?;

    let root = TempDir::new("root")?;
    root.write("index.html", b"<h1>Safe</h1>")?;
    symlink(&secret, root.path().join("leak.txt"))?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        root.path().to_string_lossy().into_owned(),
    ))?;

    let server = ArtifactServer::start()?;
    let unmounted = send_http_request(&server, "GET", "/")?;
    assert_eq!(unmounted.status_line, "HTTP/1.1 404 Not Found");

    server.mount(resolved)?;

    let rebind = send_http_request_with_host(&server, "GET", "/index.html", "evil.example:80")?;
    assert_eq!(rebind.status_line, "HTTP/1.1 403 Forbidden");

    for attack in ["/../secret.txt", "/%2e%2e/secret.txt", "/leak.txt"] {
        let response = send_http_request(&server, "GET", attack)?;
        assert_eq!(
            response.status_line, "HTTP/1.1 403 Forbidden",
            "expected 403 for {attack}"
        );
    }

    let missing = send_http_request(&server, "GET", "/missing.svg")?;
    assert_eq!(missing.status_line, "HTTP/1.1 404 Not Found");
    Ok(())
}

#[test]
fn serves_local_html_file_with_spaces_hash_and_percent_and_concurrent_connections()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempDir::new("special-filename")?;
    let html = fixture.write("My Report #1 (50%).html", b"<h1>encoded ok</h1>")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
        html.to_string_lossy().into_owned(),
    ))?;

    let server = ArtifactServer::start()?;
    let entry_url = server.mount(resolved)?;
    let entry_path = entry_url
        .strip_prefix(&server.base_url())
        .ok_or("entry URL missing server base prefix")?;
    assert_eq!(entry_path, "/My%20Report%20%231%20%2850%25%29.html");

    // Hold an idle preconnect socket open while fetching the asset on a second socket.
    let _idle_preconnect = TcpStream::connect(server.listen_address())?;
    let response = send_http_request(&server, "GET", entry_path)?;
    assert_eq!(response.status_line, "HTTP/1.1 200 OK");
    assert_eq!(response.body, b"<h1>encoded ok</h1>");
    Ok(())
}

#[test]
fn hot_reload_detects_disk_change_and_bumps_revision_endpoint()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempDir::new("hot-reload")?;
    fixture.write("index.html", b"<h1>v1</h1>")?;

    let resolved = ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        fixture.path().to_string_lossy().into_owned(),
    ))?;

    let server = ArtifactServer::start()?;
    server.mount(resolved)?;
    let initial_revision = server.revision()?.ok_or("expected initial revision")?;
    assert_eq!(initial_revision, 1);
    assert_eq!(server.poll_hot_reload()?, None);

    let query_path = format!("{REVISION_ENDPOINT_PATH}?t=123");
    let revision_before = send_http_request(&server, "GET", &query_path)?;
    assert_eq!(revision_before.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        std::str::from_utf8(&revision_before.body)?,
        initial_revision.to_string()
    );

    fixture.write("index.html", b"<h1>v2 updated content</h1>")?;
    let bumped = server.poll_hot_reload()?;
    assert_eq!(bumped, Some(initial_revision + 1));

    let revision_after = send_http_request(&server, "GET", REVISION_ENDPOINT_PATH)?;
    assert_eq!(revision_after.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        std::str::from_utf8(&revision_after.body)?,
        (initial_revision + 1).to_string()
    );
    Ok(())
}

#[test]
fn sample_wasm_and_html_artifacts_materialize_and_serve_valid_assets()
-> Result<(), Box<dyn std::error::Error>> {
    let wasm_directory = TempDir::new("sample-wasm")?;
    let wasm_artifact = materialize_sample_wasm_artifact(wasm_directory.path())?;
    assert_eq!(wasm_artifact.kind(), ArtifactKind::WasmModuleDirectory);
    assert!(wasm_directory.path().join("lib.rs").is_file());

    let server = ArtifactServer::start()?;
    server.mount(wasm_artifact)?;

    let wasm_index = send_http_request(&server, "GET", "/index.html")?;
    assert_eq!(wasm_index.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        wasm_index.header("content-type"),
        Some("text/html; charset=utf-8")
    );

    let wasm_bin = send_http_request(&server, "GET", "/module.wasm")?;
    assert_eq!(wasm_bin.status_line, "HTTP/1.1 200 OK");
    assert_eq!(wasm_bin.header("content-type"), Some("application/wasm"));
    assert!(wasm_bin.body.starts_with(b"\0asm\x01\x00\x00\x00"));

    let html_directory = TempDir::new("sample-html")?;
    let html_artifact = materialize_sample_html_artifact(html_directory.path())?;
    assert_eq!(html_artifact.kind(), ArtifactKind::LocalHtmlDirectory);

    server.mount(html_artifact)?;
    let svg = send_http_request(&server, "GET", "/diagram.svg")?;
    assert_eq!(svg.status_line, "HTTP/1.1 200 OK");
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));
    Ok(())
}

#[test]
fn idle_blocking_accept_shuts_down_promptly_on_drop() -> Result<(), Box<dyn std::error::Error>> {
    let server = ArtifactServer::start()?;
    let addr = server.listen_address();
    let drop_start = std::time::Instant::now();
    drop(server);
    let elapsed = drop_start.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "expected blocking ArtifactServer::drop self-connect wake to finish quickly, took {elapsed:?}"
    );
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
    Ok(())
}

#[test]
fn serves_single_file_svg_png_and_pdf_via_loopback_with_strict_confinement()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempDir::new("single-renderable-server")?;
    fixture.write("sibling.txt", b"do not expose")?;
    let server = ArtifactServer::start()?;

    let cases = [
        ("diagram.svg", &b"<svg></svg>"[..], "image/svg+xml"),
        ("chart.png", &b"\x89PNG\r\n\x1a\n"[..], "image/png"),
        ("spec.pdf", &b"%PDF-1.7\n"[..], "application/pdf"),
    ];

    for (filename, payload, expected_mime) in cases {
        let path = fixture.write(filename, payload)?;
        let resolved = ArtifactResolver::resolve_user_input(&path.to_string_lossy())?;
        let entry_url = server.mount(resolved)?;
        let entry_path = entry_url
            .strip_prefix(&server.base_url())
            .ok_or("entry URL missing server base prefix")?;
        let response = send_http_request(&server, "GET", entry_path)?;
        assert_eq!(response.status_line, "HTTP/1.1 200 OK");
        assert_eq!(response.header("content-type"), Some(expected_mime));
        assert_eq!(response.body, payload);

        let sibling = send_http_request(&server, "GET", "/sibling.txt")?;
        assert_eq!(sibling.status_line, "HTTP/1.1 404 Not Found");
    }

    Ok(())
}
