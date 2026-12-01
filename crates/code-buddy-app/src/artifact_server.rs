use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use code_buddy_core::{
    ArtifactError, ArtifactResolver, ArtifactTarget, CoreError, DirectoryFingerprint,
    ResolvedArtifact, compute_artifact_fingerprint,
};

/// Internal loopback endpoint returning the current hot-reload revision counter.
pub const REVISION_ENDPOINT_PATH: &str = "/__code_buddy_revision";
/// Maximum HTTP request header size accepted from `WKWebView` clients (16 KiB).
const MAX_HTTP_REQUEST_BYTES: usize = 16_384;
/// Socket read/write timeout preventing a stalled local client from blocking the asset loop.
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Timeout used when waking the listener thread during clean shutdown.
const SHUTDOWN_WAKE_TIMEOUT: Duration = Duration::from_millis(200);
/// Starting revision assigned to the first mounted Artifact.
const INITIAL_REVISION: u64 = 1;

/// Verified 60-byte WebAssembly MVP module exporting `wave_intensity(x: i32, y: i32, tick: i32) -> i32`.
///
/// Equivalent WAT:
/// `(module (func (export "wave_intensity") (param i32 i32 i32) (result i32)`
/// `  (i32.and (i32.add (i32.xor (local.get 0) (local.get 1)) (local.get 2)) (i32.const 255))))`
const SAMPLE_WASM_BINARY: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x01, 0x60, 0x03, 0x7f, 0x7f, 0x7f,
    0x01, 0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x12, 0x01, 0x0e, 0x77, 0x61, 0x76, 0x65, 0x5f, 0x69,
    0x6e, 0x74, 0x65, 0x6e, 0x73, 0x69, 0x74, 0x79, 0x00, 0x00, 0x0a, 0x10, 0x01, 0x0e, 0x00, 0x20,
    0x00, 0x20, 0x01, 0x73, 0x20, 0x02, 0x6a, 0x41, 0xff, 0x01, 0x71, 0x0b,
];

const SAMPLE_WASM_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Code Buddy — Rust → WASM Sample Panel</title>
  <link rel="stylesheet" href="./styles.css">
</head>
<body>
  <main class="card">
    <header class="head">
      <div>
        <span class="pill">WASM Panel</span>
        <h1>Wave Interference Visualizer</h1>
      </div>
      <div class="meta">
        <span id="rev">rev -</span>
        <span id="sample">out -</span>
      </div>
    </header>
    <canvas id="stage" width="64" height="64"></canvas>
    <p class="hint">Served via loopback <code>application/wasm</code> with live disk hot-reload.</p>
  </main>
  <script type="module" src="./panel.js"></script>
</body>
</html>
"#;

const SAMPLE_WASM_CSS: &str = r#"* { box-sizing: border-box; margin: 0; padding: 0; }
body {
  background: #0b0e14;
  color: #e6ebf5;
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  min-height: 100vh;
  display: grid;
  place-items: center;
  padding: 18px;
}
.card {
  width: 100%;
  max-width: 420px;
  background: #11151f;
  border: 1px solid #242d40;
  border-radius: 12px;
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.head { display: flex; justify-content: space-between; align-items: flex-start; gap: 10px; }
.pill {
  display: inline-block;
  font-size: 11px;
  font-weight: 600;
  color: #34d399;
  background: rgba(52, 211, 153, 0.14);
  border: 1px solid rgba(52, 211, 153, 0.35);
  border-radius: 999px;
  padding: 2px 8px;
  margin-bottom: 6px;
}
h1 { font-size: 15px; font-weight: 600; }
.meta { display: flex; flex-direction: column; align-items: flex-end; gap: 4px; font-size: 11px; color: #94a3b8; font-family: ui-monospace, Menlo, monospace; }
canvas {
  width: 100%;
  aspect-ratio: 1 / 1;
  border-radius: 8px;
  border: 1px solid #242d40;
  image-rendering: pixelated;
}
.hint { font-size: 12px; color: #94a3b8; }
code { color: #93c5fd; }
"#;

const SAMPLE_WASM_JS: &str = r#"const canvas = document.getElementById("stage");
const ctx = canvas.getContext("2d");
const revEl = document.getElementById("rev");
const sampleEl = document.getElementById("sample");
const image = ctx.createImageData(canvas.width, canvas.height);

async function loadWasm() {
  const response = await fetch("./module.wasm");
  if (WebAssembly.instantiateStreaming) {
    try {
      const { instance } = await WebAssembly.instantiateStreaming(response);
      return instance.exports;
    } catch (_) {
      const fallback = await fetch("./module.wasm");
      const bytes = await fallback.arrayBuffer();
      const { instance } = await WebAssembly.instantiate(bytes);
      return instance.exports;
    }
  }
  const bytes = await response.arrayBuffer();
  const { instance } = await WebAssembly.instantiate(bytes);
  return instance.exports;
}

async function boot() {
  try {
    const rev = await fetch("/__code_buddy_revision").then((r) => r.text());
    revEl.textContent = `rev ${rev.trim()}`;
  } catch (_) {}

  const exports = await loadWasm();
  let tick = 0;

  function frame() {
    const data = image.data;
    for (let y = 0; y < canvas.height; y++) {
      for (let x = 0; x < canvas.width; x++) {
        const v = exports.wave_intensity(x * 4, y * 4, tick);
        const idx = (y * canvas.width + x) * 4;
        data[idx] = (v * 3) & 255;
        data[idx + 1] = (v + 60) & 255;
        data[idx + 2] = (255 - v) & 255;
        data[idx + 3] = 255;
      }
    }
    ctx.putImageData(image, 0, 0);
    sampleEl.textContent = `wasm(10,6,${tick & 255})=${exports.wave_intensity(10, 6, tick & 255)}`;
    tick = (tick + 1) & 1023;
    requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
}

boot();
"#;

const SAMPLE_HTML_INDEX: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Code Buddy — Local HTML Artifact</title>
  <link rel="stylesheet" href="./styles.css">
</head>
<body>
  <main class="board">
    <header>
      <span class="tag">Local HTML Folder</span>
      <h1>Docked Artifact Architecture</h1>
      <p>Relative CSS and SVG assets resolved canonically through the loopback server.</p>
    </header>
    <img class="diagram" src="./diagram.svg" alt="Code Buddy docked panel architecture">
  </main>
</body>
</html>
"#;

const SAMPLE_HTML_CSS: &str = r#"* { box-sizing: border-box; margin: 0; padding: 0; }
body {
  background-color: #f8fafc;
  background-image: radial-gradient(#cbd5e1 1px, transparent 1px);
  background-size: 16px 16px;
  color: #0f172a;
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  padding: 20px;
}
.board { display: flex; flex-direction: column; gap: 14px; }
.tag {
  display: inline-block;
  font-size: 11px;
  font-weight: 600;
  color: #1d4ed8;
  background: #dbeafe;
  border-radius: 999px;
  padding: 2px 9px;
  margin-bottom: 6px;
}
h1 { font-size: 17px; font-weight: 700; }
p { font-size: 12px; color: #475569; margin-top: 4px; }
.diagram { width: 100%; border-radius: 12px; border: 1px solid #cbd5e1; background: #ffffff; }
"#;

const SAMPLE_HTML_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 420 200">
  <rect width="420" height="200" rx="12" fill="#ffffff"/>
  <rect x="20" y="28" width="110" height="60" rx="10" fill="#fef3c7" stroke="#f59e0b" stroke-width="1.5"/>
  <text x="75" y="54" text-anchor="middle" font-family="sans-serif" font-size="12" font-weight="600" fill="#78350f">GPUI Leaf</text>
  <text x="75" y="72" text-anchor="middle" font-family="sans-serif" font-size="10" fill="#92400e">Layout Bounds</text>
  <rect x="155" y="28" width="110" height="60" rx="10" fill="#dbeafe" stroke="#3b82f6" stroke-width="1.5"/>
  <text x="210" y="54" text-anchor="middle" font-family="sans-serif" font-size="12" font-weight="600" fill="#1e3a8a">ArtifactServer</text>
  <text x="210" y="72" text-anchor="middle" font-family="sans-serif" font-size="10" fill="#1d4ed8">127.0.0.1 MIME</text>
  <rect x="290" y="28" width="110" height="60" rx="10" fill="#d1fae5" stroke="#10b981" stroke-width="1.5"/>
  <text x="345" y="54" text-anchor="middle" font-family="sans-serif" font-size="12" font-weight="600" fill="#064e3b">WKWebView</text>
  <text x="345" y="72" text-anchor="middle" font-family="sans-serif" font-size="10" fill="#047857">Lazy Mounted</text>
  <path d="M130 58 C142 58, 143 58, 155 58" stroke="#64748b" stroke-width="2" fill="none"/>
  <path d="M265 58 C277 58, 278 58, 290 58" stroke="#64748b" stroke-width="2" fill="none"/>
  <rect x="85" y="122" width="250" height="48" rx="10" fill="#f1f5f9" stroke="#94a3b8" stroke-width="1.5"/>
  <text x="210" y="144" text-anchor="middle" font-family="sans-serif" font-size="11" font-weight="600" fill="#334155">Zero WebKit RAM when closed</text>
  <text x="210" y="160" text-anchor="middle" font-family="sans-serif" font-size="10" fill="#64748b">Hot-reloads local HTML &amp; WASM folders</text>
</svg>
"##;

struct ServedState {
    artifact: Option<ResolvedArtifact>,
    fingerprint: Option<DirectoryFingerprint>,
    revision: u64,
}

/// Lightweight loopback (`127.0.0.1:0`) HTTP/1.1 asset server for local HTML & Rust → WASM Artifacts.
pub struct ArtifactServer {
    listen_addr: SocketAddr,
    state: Arc<RwLock<ServedState>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ArtifactServer {
    /// Binds exclusively to an ephemeral `127.0.0.1` loopback port and starts serving requests.
    pub fn start() -> Result<Self, CoreError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|err| CoreError::backend("bind artifact loopback server", err.to_string()))?;
        let listen_addr = listener
            .local_addr()
            .map_err(|err| CoreError::backend("read artifact server addr", err.to_string()))?;

        let state = Arc::new(RwLock::new(ServedState {
            artifact: None,
            fingerprint: None,
            revision: 0,
        }));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_shutdown = Arc::clone(&shutdown);
        let worker = thread::Builder::new()
            .name("code-buddy-artifact-server".into())
            .spawn(move || serve_loop(listener, thread_state, thread_shutdown))
            .map_err(|err| CoreError::backend("spawn artifact server thread", err.to_string()))?;

        Ok(Self {
            listen_addr,
            state,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Returns the bound loopback socket address (`127.0.0.1:<port>`).
    pub const fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// Returns the base loopback HTTP origin (`http://127.0.0.1:<port>`).
    pub fn base_url(&self) -> String {
        format!("http://{}", self.listen_addr)
    }

    /// Mounts a validated local HTML or WASM Artifact and returns its loopback entry URL.
    pub fn mount(&self, artifact: ResolvedArtifact) -> Result<String, CoreError> {
        let entry_path = artifact
            .entry_relative_path()
            .ok_or_else(|| {
                CoreError::backend(
                    "mount local artifact",
                    "URL artifacts do not require local loopback mounting",
                )
            })?
            .to_string();

        let fingerprint = compute_artifact_fingerprint(&artifact)
            .map_err(|err| CoreError::backend("fingerprint mounted artifact", err.to_string()))?;

        let mut guard = self
            .state
            .write()
            .map_err(|_| CoreError::backend("lock artifact server state", "rwlock poisoned"))?;
        let next_revision = guard
            .revision
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?
            .max(INITIAL_REVISION);
        guard.artifact = Some(artifact);
        guard.fingerprint = Some(fingerprint);
        guard.revision = next_revision;

        Ok(format!("{}/{}", self.base_url(), entry_path))
    }

    /// Unmounts any currently served local Artifact so subsequent requests return `404`.
    pub fn unmount(&self) {
        if let Ok(mut guard) = self.state.write() {
            guard.artifact = None;
            guard.fingerprint = None;
        }
    }

    /// Returns the current monotonic hot-reload revision counter.
    pub fn revision(&self) -> u64 {
        self.state.read().map_or(0, |guard| guard.revision)
    }

    /// Checks whether files inside the mounted local Artifact changed on disk.
    ///
    /// Returns `Ok(Some(new_revision))` when a hot-reload should fire, or `Ok(None)` if unchanged.
    pub fn poll_hot_reload(&self) -> Result<Option<u64>, CoreError> {
        let (artifact_snapshot, previous_fingerprint) = {
            let guard = self
                .state
                .read()
                .map_err(|_| CoreError::backend("read artifact server state", "rwlock poisoned"))?;
            (guard.artifact.clone(), guard.fingerprint.clone())
        };

        let Some(artifact) = artifact_snapshot else {
            return Ok(None);
        };

        let current_fingerprint = compute_artifact_fingerprint(&artifact)
            .map_err(|err| CoreError::backend("poll artifact hot reload", err.to_string()))?;

        if previous_fingerprint.as_ref() == Some(&current_fingerprint) {
            return Ok(None);
        }

        let mut guard = self
            .state
            .write()
            .map_err(|_| CoreError::backend("update artifact hot reload", "rwlock poisoned"))?;
        if guard.artifact.as_ref() != Some(&artifact) {
            return Ok(None);
        }
        let next_revision = guard
            .revision
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        guard.fingerprint = Some(current_fingerprint);
        guard.revision = next_revision;
        Ok(Some(next_revision))
    }
}

impl Drop for ArtifactServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.listen_addr, SHUTDOWN_WAKE_TIMEOUT);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Writes the built-in Rust → WASM sample visualization bundle to `directory` and resolves it.
pub fn materialize_sample_wasm_artifact(directory: &Path) -> Result<ResolvedArtifact, CoreError> {
    fs::create_dir_all(directory)
        .map_err(|err| CoreError::backend("create sample WASM directory", err.to_string()))?;
    write_if_missing(&directory.join("index.html"), SAMPLE_WASM_HTML.as_bytes())?;
    write_if_missing(&directory.join("styles.css"), SAMPLE_WASM_CSS.as_bytes())?;
    write_if_missing(&directory.join("panel.js"), SAMPLE_WASM_JS.as_bytes())?;
    write_if_missing(&directory.join("module.wasm"), SAMPLE_WASM_BINARY)?;

    ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        directory.to_string_lossy().into_owned(),
    ))
    .map_err(|err| CoreError::backend("resolve sample WASM artifact", err.to_string()))
}

/// Writes the built-in local HTML/CSS/SVG sample Artifact folder to `directory` and resolves it.
pub fn materialize_sample_html_artifact(directory: &Path) -> Result<ResolvedArtifact, CoreError> {
    fs::create_dir_all(directory)
        .map_err(|err| CoreError::backend("create sample HTML directory", err.to_string()))?;
    write_if_missing(&directory.join("index.html"), SAMPLE_HTML_INDEX.as_bytes())?;
    write_if_missing(&directory.join("styles.css"), SAMPLE_HTML_CSS.as_bytes())?;
    write_if_missing(&directory.join("diagram.svg"), SAMPLE_HTML_SVG.as_bytes())?;

    ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlDirectory(
        directory.to_string_lossy().into_owned(),
    ))
    .map_err(|err| CoreError::backend("resolve sample HTML artifact", err.to_string()))
}

fn write_if_missing(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if path.exists() {
        return Ok(());
    }
    fs::write(path, bytes)
        .map_err(|err| CoreError::backend(format!("write {}", path.display()), err.to_string()))
}

fn serve_loop(listener: TcpListener, state: Arc<RwLock<ServedState>>, shutdown: Arc<AtomicBool>) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = incoming else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));
        handle_connection(&mut stream, &state);
    }
}

fn handle_connection(stream: &mut TcpStream, state: &Arc<RwLock<ServedState>>) {
    let Some((method, target_path)) = read_request_line(stream) else {
        let _ = write_http_response(
            stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"bad request",
            false,
        );
        return;
    };

    let head_only = match method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => {
            let _ = write_http_response(
                stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                b"method not allowed",
                false,
            );
            return;
        }
    };

    if target_path == REVISION_ENDPOINT_PATH {
        let revision = state.read().map_or(0, |guard| guard.revision);
        let body = revision.to_string();
        let _ = write_http_response(
            stream,
            "200 OK",
            "text/plain; charset=utf-8",
            body.as_bytes(),
            head_only,
        );
        return;
    }

    let mounted_artifact = match state.read() {
        Ok(guard) => guard.artifact.clone(),
        Err(_) => {
            let _ = write_http_response(
                stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                b"server state error",
                head_only,
            );
            return;
        }
    };

    let Some(artifact) = mounted_artifact else {
        let _ = write_http_response(
            stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"no artifact mounted",
            head_only,
        );
        return;
    };

    match ArtifactResolver::resolve_asset(&artifact, &target_path) {
        Ok(asset) => match fs::read(&asset.path) {
            Ok(bytes) => {
                let _ =
                    write_http_response(stream, "200 OK", asset.content_type, &bytes, head_only);
            }
            Err(_) => {
                let _ = write_http_response(
                    stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    b"failed to read asset",
                    head_only,
                );
            }
        },
        Err(ArtifactError::PathTraversal { .. }) => {
            let _ = write_http_response(
                stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                b"forbidden",
                head_only,
            );
        }
        Err(ArtifactError::AssetNotFound { .. }) => {
            let _ = write_http_response(
                stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"not found",
                head_only,
            );
        }
        Err(_) => {
            let _ = write_http_response(
                stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                b"internal error",
                head_only,
            );
        }
    }
}

fn read_request_line(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buffer = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];

    while buffer.len() < MAX_HTTP_REQUEST_BYTES {
        let bytes_read = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return None,
        };
        let remaining = MAX_HTTP_REQUEST_BYTES.saturating_sub(buffer.len());
        let to_take = bytes_read.min(remaining);
        buffer.extend_from_slice(&chunk[..to_take]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n")
            || buffer.windows(2).any(|window| window == b"\n\n")
        {
            break;
        }
    }

    let request_text = std::str::from_utf8(&buffer).ok()?;
    let first_line = request_text.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let _version = parts.next()?;
    Some((method, path))
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()
}
