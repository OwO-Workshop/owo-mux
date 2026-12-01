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

    fn write(&self, rel: &str, bytes: &[u8]) -> Result<PathBuf, std::io::Error> {
        let full = self.path.join(rel);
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

fn send_http_request(
    server: &ArtifactServer,
    method: &str,
    path: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(server.listen_addr())?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let request =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let split_index = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("missing HTTP header terminator")?;
    let header_text = std::str::from_utf8(&raw[..split_index])?;
    let body = raw[split_index + 4..].to_vec();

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
fn rejects_traversal_symlink_escape_and_missing_assets_with_exact_status_codes()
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
    server.mount(resolved)?;

    for attack in ["/../secret.txt", "/%2e%2e/secret.txt", "/leak.txt"] {
        let resp = send_http_request(&server, "GET", attack)?;
        assert_eq!(
            resp.status_line, "HTTP/1.1 403 Forbidden",
            "expected 403 for {attack}"
        );
    }

    let missing = send_http_request(&server, "GET", "/missing.svg")?;
    assert_eq!(missing.status_line, "HTTP/1.1 404 Not Found");

    server.unmount();
    let unmounted = send_http_request(&server, "GET", "/")?;
    assert_eq!(unmounted.status_line, "HTTP/1.1 404 Not Found");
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
    let initial_rev = server.revision();
    assert!(initial_rev >= 1);
    assert_eq!(server.poll_hot_reload()?, None);

    let rev_before = send_http_request(&server, "GET", REVISION_ENDPOINT_PATH)?;
    assert_eq!(rev_before.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        std::str::from_utf8(&rev_before.body)?,
        initial_rev.to_string()
    );

    fixture.write("index.html", b"<h1>v2 updated content</h1>")?;
    let bumped = server.poll_hot_reload()?;
    assert_eq!(bumped, Some(initial_rev + 1));

    let rev_after = send_http_request(&server, "GET", REVISION_ENDPOINT_PATH)?;
    assert_eq!(rev_after.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        std::str::from_utf8(&rev_after.body)?,
        (initial_rev + 1).to_string()
    );
    Ok(())
}

#[test]
fn sample_wasm_and_html_artifacts_materialize_and_serve_valid_assets()
-> Result<(), Box<dyn std::error::Error>> {
    let wasm_dir = TempDir::new("sample-wasm")?;
    let wasm_artifact = materialize_sample_wasm_artifact(wasm_dir.path())?;
    assert_eq!(wasm_artifact.kind(), ArtifactKind::WasmModuleDirectory);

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

    let html_dir = TempDir::new("sample-html")?;
    let html_artifact = materialize_sample_html_artifact(html_dir.path())?;
    assert_eq!(html_artifact.kind(), ArtifactKind::LocalHtmlDirectory);

    server.mount(html_artifact)?;
    let svg = send_http_request(&server, "GET", "/diagram.svg")?;
    assert_eq!(svg.status_line, "HTTP/1.1 200 OK");
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));
    Ok(())
}
