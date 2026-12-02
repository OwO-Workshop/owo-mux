use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use code_buddy_app::artifact_server::{ArtifactServer, materialize_ambient_wasm_artifact};
use code_buddy_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_WIDTH, AmbientPreset, ArtifactKind, render_ambient_frame,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Socket read/write timeout bounding loopback HTTP test requests (2 s catches hangs without flaking).
const TEST_HTTP_TIMEOUT: Duration = Duration::from_secs(2);
/// Byte length of the `\r\n\r\n` HTTP header terminator sequence.
const HTTP_HEADER_TERMINATOR_LEN: usize = 4;
/// System WebKit JavaScriptCore CLI path used on macOS to verify WASM/native pixel parity.
const MACOS_JSC_PATH: &str =
    "/System/Library/Frameworks/JavaScriptCore.framework/Versions/Current/Helpers/jsc";

/// Monotonic counter keeping temporary integration test directories unique within the process.
static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory removed automatically when dropped.
struct TempDir {
    /// Absolute path to the created temporary directory.
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique temporary directory under `std::env::temp_dir()` with the given `prefix`.
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "code-buddy-ambient-app-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Returns the filesystem path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Parsed HTTP/1.1 response returned by `send_http_request`.
struct HttpResponse {
    /// First response status line (e.g. `"HTTP/1.1 200 OK"`).
    status_line: String,
    /// Parsed `(name, value)` response header pairs.
    headers: Vec<(String, String)>,
    /// Raw response body bytes following `\r\n\r\n`.
    body: Vec<u8>,
}

impl HttpResponse {
    /// Looks up the first response header matching `name` case-insensitively.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Sends a raw HTTP/1.1 request to `server`'s loopback socket and returns the parsed response.
fn send_http_request(
    server: &ArtifactServer,
    method: &str,
    path: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(server.listen_address())?;
    stream.set_read_timeout(Some(TEST_HTTP_TIMEOUT))?;
    stream.set_write_timeout(Some(TEST_HTTP_TIMEOUT))?;

    let host = server.listen_address().to_string();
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

#[test]
fn ambient_wasm_bundle_materializes_refreshes_stale_bytes_and_serves_over_loopback() -> TestResult {
    let dir = TempDir::new("serve")?;
    fs::write(dir.path().join("module.wasm"), b"stale-bytes")?;

    let artifact = materialize_ambient_wasm_artifact(dir.path())?;
    assert_eq!(artifact.kind(), ArtifactKind::WasmModuleDirectory);
    assert!(dir.path().join("index.html").is_file());
    assert!(dir.path().join("ambient.js").is_file());
    assert!(dir.path().join("module.wasm").is_file());

    let server = ArtifactServer::start()?;
    let entry_url = server.mount(artifact)?;
    assert_eq!(entry_url, format!("{}/index.html", server.base_url()));

    let html = send_http_request(&server, "GET", "/index.html?preset=2&paused=0")?;
    assert_eq!(html.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        html.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    let html_body = std::str::from_utf8(&html.body)?;
    assert!(html_body.contains("ambient-stage"));
    assert!(html_body.contains("./ambient.js"));

    let js = send_http_request(&server, "GET", "/ambient.js")?;
    assert_eq!(js.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        js.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    let js_body = std::str::from_utf8(&js.body)?;
    assert!(js_body.contains("__codeBuddyAmbient"));
    assert!(js_body.contains("__codeBuddyAmbientPending"));
    assert!(js_body.contains("response.ok"));
    assert!(js_body.contains("visibilitychange"));

    let wasm = send_http_request(&server, "GET", "/module.wasm")?;
    assert_eq!(wasm.status_line, "HTTP/1.1 200 OK");
    assert_eq!(wasm.header("content-type"), Some("application/wasm"));
    assert!(wasm.body.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert_ne!(wasm.body, b"stale-bytes");
    Ok(())
}

#[test]
fn embedded_ambient_wasm_matches_native_rust_shader_in_webkit_jsc() -> TestResult {
    if !Path::new(MACOS_JSC_PATH).is_file() {
        return Ok(());
    }

    let dir = TempDir::new("jsc-parity")?;
    materialize_ambient_wasm_artifact(dir.path())?;
    let wasm_path = dir.path().join("module.wasm");

    let script = format!(
        r#"
const bytes = new Uint8Array(readFile(arguments[0], "binary"));
if (!WebAssembly.validate(bytes)) {{ throw new Error("invalid wasm module"); }}
const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes));
const {{ memory, frame_buffer_ptr, render_frame }} = inst.exports;
const ptr = frame_buffer_ptr();
if (render_frame(0, 0, 18, 0) !== 0 || render_frame(0, 257, 18, 0) !== 0) {{
  throw new Error("expected invalid dimensions to return 0");
}}
for (const phase of [0, 4200]) {{
  for (let preset = 0; preset < 4; preset++) {{
    const len = render_frame(preset, {w}, {h}, phase);
    const view = new Uint8Array(memory.buffer, ptr, len);
    const hex = Array.from(view, (b) => b.toString(16).padStart(2, "0")).join("");
    print(preset + ":" + phase + ":" + hex);
  }}
}}
"#,
        w = AMBIENT_FRAME_WIDTH,
        h = AMBIENT_FRAME_HEIGHT,
    );

    let output = Command::new(MACOS_JSC_PATH)
        .arg("-e")
        .arg(&script)
        .arg("--")
        .arg(&wasm_path)
        .output()?;
    assert!(
        output.status.success(),
        "jsc execution failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout)?;
    let mut checked_count = 0usize;
    let mut expected_rgba = vec![0u8; AMBIENT_FRAME_WIDTH * AMBIENT_FRAME_HEIGHT * 4];

    for line in stdout.lines() {
        let mut parts = line.splitn(3, ':');
        let preset_id: u32 = parts.next().ok_or("missing preset id")?.parse()?;
        let phase_ms: u64 = parts.next().ok_or("missing phase_ms")?.parse()?;
        let wasm_hex = parts.next().ok_or("missing hex payload")?;

        let preset = AmbientPreset::from_id(preset_id).ok_or("unexpected preset id")?;
        let written = render_ambient_frame(
            preset,
            AMBIENT_FRAME_WIDTH,
            AMBIENT_FRAME_HEIGHT,
            phase_ms,
            &mut expected_rgba,
        )
        .ok_or("native render_ambient_frame returned None")?;
        assert_eq!(written, expected_rgba.len());

        let expected_hex: String = expected_rgba
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            wasm_hex, expected_hex,
            "WASM frame diverged from native Rust shader for {preset:?} at phase_ms={phase_ms}"
        );
        checked_count += 1;
    }

    assert_eq!(checked_count, 8);
    Ok(())
}
