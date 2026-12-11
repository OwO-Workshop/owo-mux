use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_mux_core::{
    ArtifactError, ArtifactResolver, ArtifactTarget, CoreError, DirectoryFingerprint,
    ResolvedArtifact, compute_artifact_fingerprint, encode_url_path_segments,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// Internal loopback endpoint returning the current hot-reload revision counter.
pub const REVISION_ENDPOINT_PATH: &str = "/__owo_mux_revision";
/// Ephemeral IPv4 loopback address keeping served Artifacts strictly local to this Host.
const LOOPBACK_BIND_ADDRESS: &str = "127.0.0.1:0";
/// Content-Type header for plain-text error and revision responses.
const CONTENT_TYPE_PLAIN_TEXT: &str = "text/plain; charset=utf-8";
/// Chunk size for incremental HTTP request header reads.
const HTTP_READ_CHUNK_BYTES: usize = 512;
/// Maximum HTTP request header size accepted from `WKWebView` clients (16 KiB).
const MAX_HTTP_REQUEST_BYTES: usize = 16_384;
/// Maximum single asset size streamed over loopback HTTP (64 MiB) to guard against OOM/runaway reads.
const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum concurrent client sockets handled in parallel so preconnects never starve asset fetches.
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
/// Total deadline for reading and responding to one local HTTP request.
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Timeout on the loopback self-connect used by `Drop` to unblock the blocking `accept()` loop cleanly.
const SHUTDOWN_WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
/// Backoff applied after unexpected transient `accept()` errors so broken sockets never tight-spin.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
/// Starting revision assigned to the first mounted Artifact.
const INITIAL_REVISION: u64 = 1;

/// Verified 60-byte WebAssembly MVP module exporting `wave_intensity(x: i32, y: i32, tick: i32) -> i32`.
///
/// Matches `SAMPLE_WASM_RUST_SOURCE` below (`((x ^ y) + tick) & 255`).
const SAMPLE_WASM_BINARY: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x01, 0x60, 0x03, 0x7f, 0x7f, 0x7f,
    0x01, 0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x12, 0x01, 0x0e, 0x77, 0x61, 0x76, 0x65, 0x5f, 0x69,
    0x6e, 0x74, 0x65, 0x6e, 0x73, 0x69, 0x74, 0x79, 0x00, 0x00, 0x0a, 0x10, 0x01, 0x0e, 0x00, 0x20,
    0x00, 0x20, 0x01, 0x73, 0x20, 0x02, 0x6a, 0x41, 0xff, 0x01, 0x71, 0x0b,
];

/// Embedded WebAssembly 1.0 MVP binary rendering all 4 ambient sliver presets into linear memory.
const AMBIENT_WASM_BINARY: &[u8] = include_bytes!("../assets/ambient-wasm/module.wasm");
/// Full-bleed HTML host document for the top-middle ambient visualization sliver.
const AMBIENT_WASM_HTML: &str = include_str!("../assets/ambient-wasm/index.html");
/// Calm 24 FPS WebAssembly runner script with preset switching and focus/visibility auto-pause.
const AMBIENT_WASM_JS: &str = include_str!("../assets/ambient-wasm/ambient.js");

/// Standalone Rust source materialized alongside the sample WASM Artifact so users can rebuild it.
const SAMPLE_WASM_RUST_SOURCE: &str = r#"//! Sample Rust → WASM visualization module for OwO Mux.
//!
//! Rebuild and trigger automatic hot-reload inside the docked Artifact Panel:
//! ```sh
//! rustc --target wasm32-unknown-unknown --crate-type cdylib -O lib.rs -o module.wasm
//! ```

#[unsafe(no_mangle)]
pub extern "C" fn wave_intensity(x: i32, y: i32, tick: i32) -> i32 {
    ((x ^ y).wrapping_add(tick)) & 255
}
"#;

/// Entry HTML document materialized for the built-in sample WASM Artifact panel.
const SAMPLE_WASM_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>OwO Mux — Rust → WASM Sample Panel</title>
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
    <p class="hint">Served via loopback <code>application/wasm</code> with live disk hot-reload (see <code>lib.rs</code>).</p>
  </main>
  <script type="module" src="./panel.js"></script>
</body>
</html>
"#;

/// Stylesheet materialized for the built-in sample WASM Artifact panel (`OwO Brass` tokens from `tokens.json`).
const SAMPLE_WASM_CSS: &str = r#"* { box-sizing: border-box; margin: 0; padding: 0; }
body {
  background: #101113;
  color: #eceae4;
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  min-height: 100vh;
  display: grid;
  place-items: center;
  padding: 18px;
}
.card {
  width: 100%;
  max-width: 420px;
  background: #17191d;
  border: 1px solid #262930;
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
  color: #c8a86b;
  background: rgba(200, 168, 107, 0.14);
  border: 1px solid rgba(200, 168, 107, 0.34);
  border-radius: 999px;
  padding: 2px 8px;
  margin-bottom: 6px;
}
h1 { font-size: 15px; font-weight: 600; }
.meta { display: flex; flex-direction: column; align-items: flex-end; gap: 4px; font-size: 11px; color: #8c8f96; font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); }
canvas {
  width: 100%;
  aspect-ratio: 1 / 1;
  border-radius: 8px;
  border: 1px solid #262930;
  image-rendering: pixelated;
}
.hint { font-size: 12px; color: #8c8f96; }
code { color: #8db4ff; }
"#;

/// Runner script materialized for the built-in sample WASM Artifact panel.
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
    const rev = await fetch("/__owo_mux_revision").then((r) => r.text());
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

/// Entry HTML document materialized for the built-in local HTML sample Artifact.
const SAMPLE_HTML_INDEX: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>OwO Mux — Local HTML Artifact</title>
  <link rel="stylesheet" href="./styles.css">
</head>
<body>
  <main class="board">
    <header>
      <span class="tag">Local HTML Folder</span>
      <h1>Docked Artifact Architecture</h1>
      <p>Relative CSS and SVG assets resolved canonically through the loopback server.</p>
    </header>
    <img class="diagram" src="./diagram.svg" alt="OwO Mux docked panel architecture">
  </main>
</body>
</html>
"#;

/// Stylesheet materialized for the built-in local HTML sample Artifact.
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

/// Architecture diagram SVG materialized for the built-in local HTML sample Artifact.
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
  <text x="210" y="144" text-anchor="middle" font-family="sans-serif" font-size="11" font-weight="600" fill="#334155">Lazy WebKit Lifecycle</text>
  <text x="210" y="160" text-anchor="middle" font-family="sans-serif" font-size="10" fill="#64748b">Hot-reloads local HTML &amp; WASM folders</text>
</svg>
"##;

/// Shared state guarded by `RwLock` across the loopback HTTP server and hot-reload pollers.
struct ServedState {
    /// Currently mounted local HTML or WASM Artifact, if any.
    artifact: Option<ResolvedArtifact>,
    /// Last directory fingerprint observed for `artifact` to detect disk changes.
    fingerprint: Option<DirectoryFingerprint>,
    /// Monotonic revision counter bumped on every mount or detected disk change.
    revision: Option<u64>,
}

/// Thread-safe handle allowing background executors to poll disk hot-reload off the GPUI UI thread.
#[derive(Clone)]
pub struct ArtifactHotReloadHandle {
    /// Shared reference to the server's mounted Artifact state and revision counter.
    state: Arc<RwLock<ServedState>>,
}

impl ArtifactHotReloadHandle {
    /// Checks whether files inside the mounted local Artifact changed on disk.
    ///
    /// Safe to call from a background thread; re-checks fingerprint under write lock to prevent
    /// double-incrementing the revision under concurrent polls.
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
        if guard.artifact.as_ref() != Some(&artifact)
            || guard.fingerprint.as_ref() == Some(&current_fingerprint)
        {
            return Ok(None);
        }
        let next_revision = match guard.revision {
            Some(current) => current
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?,
            None => INITIAL_REVISION,
        };
        guard.fingerprint = Some(current_fingerprint);
        guard.revision = Some(next_revision);
        Ok(Some(next_revision))
    }
}

/// Lightweight loopback (`127.0.0.1:0`) HTTP/1.1 asset server for local HTML & Rust → WASM Artifacts.
pub struct ArtifactServer {
    /// Bound ephemeral IPv4 loopback address (`127.0.0.1:<port>`).
    listen_address: SocketAddr,
    /// Shared mounted Artifact state, fingerprint, and revision counter.
    state: Arc<RwLock<ServedState>>,
    /// Atomic flag signaling `serve_loop` to stop accepting connections during `Drop`.
    shutdown: Arc<AtomicBool>,
    /// Background accept-loop thread joined cleanly in `Drop`.
    worker: Option<JoinHandle<()>>,
}

impl ArtifactServer {
    /// Binds exclusively to an ephemeral `127.0.0.1` loopback port and starts serving requests.
    pub fn start() -> Result<Self, CoreError> {
        let listener = TcpListener::bind(LOOPBACK_BIND_ADDRESS)
            .map_err(|err| CoreError::backend("bind artifact loopback server", err.to_string()))?;
        let listen_address = listener
            .local_addr()
            .map_err(|err| CoreError::backend("read artifact server address", err.to_string()))?;

        let state = Arc::new(RwLock::new(ServedState {
            artifact: None,
            fingerprint: None,
            revision: None,
        }));
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_connections = Arc::new(AtomicUsize::new(0));

        let thread_state = Arc::clone(&state);
        let thread_shutdown = Arc::clone(&shutdown);
        let worker = thread::Builder::new()
            .name("owo-mux-artifact-server".into())
            .spawn(move || {
                serve_loop(
                    listener,
                    listen_address.port(),
                    thread_state,
                    thread_shutdown,
                    active_connections,
                )
            })
            .map_err(|err| CoreError::backend("spawn artifact server thread", err.to_string()))?;

        Ok(Self {
            listen_address,
            state,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Returns the bound loopback socket address (`127.0.0.1:<port>`).
    pub const fn listen_address(&self) -> SocketAddr {
        self.listen_address
    }

    /// Returns the base loopback HTTP origin (`http://127.0.0.1:<port>`).
    pub fn base_url(&self) -> String {
        format!("http://{}", self.listen_address)
    }

    /// Returns a cloneable hot-reload polling handle suitable for background executors.
    pub fn hot_reload_handle(&self) -> ArtifactHotReloadHandle {
        ArtifactHotReloadHandle {
            state: Arc::clone(&self.state),
        }
    }

    /// Mounts a validated local HTML or WASM Artifact and returns its percent-encoded entry URL.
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
        let next_revision = match guard.revision {
            Some(current) => current
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?,
            None => INITIAL_REVISION,
        };
        guard.artifact = Some(artifact);
        guard.fingerprint = Some(fingerprint);
        guard.revision = Some(next_revision);

        let encoded_entry = encode_url_path_segments(&entry_path);
        Ok(format!("{}/{}", self.base_url(), encoded_entry))
    }

    /// Returns the current monotonic hot-reload revision counter, or `None` when nothing is mounted.
    pub fn revision(&self) -> Result<Option<u64>, CoreError> {
        let guard = self
            .state
            .read()
            .map_err(|_| CoreError::backend("read artifact revision", "rwlock poisoned"))?;
        Ok(guard.revision)
    }

    /// Checks whether files inside the mounted local Artifact changed on disk.
    pub fn poll_hot_reload(&self) -> Result<Option<u64>, CoreError> {
        self.hot_reload_handle().poll_hot_reload()
    }
}

impl Drop for ArtifactServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Err(err) =
            TcpStream::connect_timeout(&self.listen_address, SHUTDOWN_WAKE_CONNECT_TIMEOUT)
            && !matches!(
                err.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotConnected
            )
        {
            eprintln!("owo-mux artifact server shutdown wake failed: {err}");
        }
        if let Some(handle) = self.worker.take()
            && let Err(err) = handle.join()
        {
            eprintln!("owo-mux artifact server thread join failed: {err:?}");
        }
    }
}

/// Writes the built-in Rust → WASM sample visualization bundle (including `lib.rs`) and resolves it.
pub fn materialize_sample_wasm_artifact(directory: &Path) -> Result<ResolvedArtifact, CoreError> {
    fs::create_dir_all(directory)
        .map_err(|err| CoreError::backend("create sample WASM directory", err.to_string()))?;
    write_if_missing(&directory.join("index.html"), SAMPLE_WASM_HTML.as_bytes())?;
    write_if_missing(&directory.join("styles.css"), SAMPLE_WASM_CSS.as_bytes())?;
    write_if_missing(&directory.join("panel.js"), SAMPLE_WASM_JS.as_bytes())?;
    write_if_missing(
        &directory.join("lib.rs"),
        SAMPLE_WASM_RUST_SOURCE.as_bytes(),
    )?;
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

/// Writes (or refreshes if bytes differ) the built-in ambient Rust → WASM sliver bundle and resolves it.
pub fn materialize_ambient_wasm_artifact(directory: &Path) -> Result<ResolvedArtifact, CoreError> {
    fs::create_dir_all(directory)
        .map_err(|err| CoreError::backend("create ambient WASM directory", err.to_string()))?;
    write_if_changed(&directory.join("index.html"), AMBIENT_WASM_HTML.as_bytes())?;
    write_if_changed(&directory.join("ambient.js"), AMBIENT_WASM_JS.as_bytes())?;
    write_if_changed(&directory.join("module.wasm"), AMBIENT_WASM_BINARY)?;

    ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
        directory.to_string_lossy().into_owned(),
    ))
    .map_err(|err| CoreError::backend("resolve ambient WASM artifact", err.to_string()))
}

/// Overwrites `path` with `bytes` only when the existing file is absent, unreadable, or differs.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Ok(existing) = fs::read(path)
        && existing == bytes
    {
        return Ok(());
    }
    fs::write(path, bytes)
        .map_err(|err| CoreError::backend(format!("write {}", path.display()), err.to_string()))
}

/// Creates `path` with `bytes` using `create_new`, leaving any pre-existing user-edited file untouched.
fn write_if_missing(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(bytes).map_err(|err| {
            CoreError::backend(format!("write {}", path.display()), err.to_string())
        }),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(CoreError::backend(
            format!("create {}", path.display()),
            err.to_string(),
        )),
    }
}

/// RAII slot guard bounding concurrent HTTP client handler threads to `MAX_CONCURRENT_CONNECTIONS`.
struct ActiveConnectionGuard {
    /// Shared active connection counter decremented when the handler thread exits.
    counter: Arc<AtomicUsize>,
}

impl ActiveConnectionGuard {
    /// Attempts to reserve one active connection slot via lock-free CAS, returning `None` when full.
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= MAX_CONCURRENT_CONNECTIONS {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Blocking accept loop dispatching loopback HTTP connections onto E-core utility worker threads until `shutdown`.
fn serve_loop(
    listener: TcpListener,
    listen_port: u16,
    state: Arc<RwLock<ServedState>>,
    shutdown: Arc<AtomicBool>,
    active_connections: Arc<AtomicUsize>,
) {
    apply_thread_qos(ThreadQosClass::Utility);
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let Some(connection_guard) =
                    ActiveConnectionGuard::try_acquire(&active_connections)
                else {
                    log_io_error(
                        "send 503 busy response",
                        write_plain_text_response(
                            &mut stream,
                            "503 Service Unavailable",
                            "too many concurrent requests",
                            false,
                        ),
                    );
                    continue;
                };
                let connection_state = Arc::clone(&state);
                let spawn_result = thread::Builder::new()
                    .name("owo-mux-artifact-conn".into())
                    .spawn(move || {
                        apply_thread_qos(ThreadQosClass::Utility);
                        let _guard = connection_guard;
                        handle_connection(&mut stream, listen_port, &connection_state);
                    });
                if let Err(err) = spawn_result {
                    eprintln!("owo-mux failed to spawn artifact connection thread: {err}");
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                eprintln!("owo-mux artifact server accept error: {err}");
                thread::sleep(ACCEPT_ERROR_BACKOFF);
            }
        }
    }
}

/// Failure categories returned while reading and parsing an incoming HTTP/1.x request head.
enum ParsedRequestError {
    /// Request line or header framing was malformed or unsupported.
    BadRequest,
    /// Header block exceeded `MAX_HTTP_REQUEST_BYTES` without a header terminator.
    HeadersTooLarge,
    /// Underlying socket read or timeout failed before a request could be parsed.
    Io,
}

/// Validated HTTP/1.x request head fields needed by the loopback Artifact server.
struct ParsedHttpRequest {
    /// HTTP verb (`GET`, `HEAD`, etc.).
    method: String,
    /// Raw request target path including any query or fragment component.
    target_path: String,
    /// Trimmed `Host` header value, if present, validated to prevent DNS rebinding.
    host_header: Option<String>,
}

/// Serves one loopback HTTP connection, enforcing `GET`/`HEAD`, host validation, and path confinement.
fn handle_connection(stream: &mut TcpStream, listen_port: u16, state: &Arc<RwLock<ServedState>>) {
    if let Err(err) = stream.set_nonblocking(false) {
        eprintln!("owo-mux failed to set artifact client blocking mode: {err}");
        return;
    }
    if let Err(err) = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT)) {
        eprintln!("owo-mux failed to set artifact client read timeout: {err}");
        return;
    }
    if let Err(err) = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT)) {
        eprintln!("owo-mux failed to set artifact client write timeout: {err}");
        return;
    }

    let request = match read_http_request(stream) {
        Ok(parsed) => parsed,
        Err(ParsedRequestError::HeadersTooLarge) => {
            log_io_error(
                "send 431 response",
                write_plain_text_response(
                    stream,
                    "431 Request Header Fields Too Large",
                    "request headers too large",
                    false,
                ),
            );
            return;
        }
        Err(ParsedRequestError::BadRequest) => {
            log_io_error(
                "send 400 response",
                write_plain_text_response(stream, "400 Bad Request", "bad request", false),
            );
            return;
        }
        Err(ParsedRequestError::Io) => return,
    };

    let head_only = match request.method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => {
            log_io_error(
                "send 405 response",
                write_plain_text_response(
                    stream,
                    "405 Method Not Allowed",
                    "method not allowed",
                    false,
                ),
            );
            return;
        }
    };

    if !is_allowed_loopback_host(request.host_header.as_deref(), listen_port) {
        log_io_error(
            "send 403 host-check response",
            write_plain_text_response(stream, "403 Forbidden", "forbidden host", head_only),
        );
        return;
    }

    let request_path_only = request
        .target_path
        .split(['?', '#'])
        .next()
        .unwrap_or(request.target_path.as_str());

    if request_path_only == REVISION_ENDPOINT_PATH {
        match state.read() {
            Ok(guard) => {
                let body = guard
                    .revision
                    .map_or_else(String::new, |rev| rev.to_string());
                log_io_error(
                    "send revision response",
                    write_plain_text_response(stream, "200 OK", &body, head_only),
                );
            }
            Err(_) => {
                log_io_error(
                    "send 500 revision response",
                    write_plain_text_response(
                        stream,
                        "500 Internal Server Error",
                        "server state error",
                        head_only,
                    ),
                );
            }
        }
        return;
    }

    let mounted_artifact = match state.read() {
        Ok(guard) => guard.artifact.clone(),
        Err(_) => {
            log_io_error(
                "send 500 state response",
                write_plain_text_response(
                    stream,
                    "500 Internal Server Error",
                    "server state error",
                    head_only,
                ),
            );
            return;
        }
    };

    let Some(artifact) = mounted_artifact else {
        log_io_error(
            "send 404 unmounted response",
            write_plain_text_response(stream, "404 Not Found", "no artifact mounted", head_only),
        );
        return;
    };

    match ArtifactResolver::resolve_asset(&artifact, &request.target_path) {
        Ok(asset) => {
            serve_file_asset(stream, &asset.path, asset.content_type, head_only);
        }
        Err(ArtifactError::PathTraversal { .. }) => {
            log_io_error(
                "send 403 traversal response",
                write_plain_text_response(stream, "403 Forbidden", "forbidden", head_only),
            );
        }
        Err(ArtifactError::AssetNotFound { .. }) => {
            log_io_error(
                "send 404 asset response",
                write_plain_text_response(stream, "404 Not Found", "not found", head_only),
            );
        }
        Err(_) => {
            log_io_error(
                "send 500 resolver response",
                write_plain_text_response(
                    stream,
                    "500 Internal Server Error",
                    "internal error",
                    head_only,
                ),
            );
        }
    }
}

/// Streams a validated regular file at `file_path` with `content_type` (or headers only when `head_only`), enforcing `MAX_ASSET_BYTES`.
fn serve_file_asset(stream: &mut TcpStream, file_path: &Path, content_type: &str, head_only: bool) {
    let file = match File::open(file_path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            log_io_error(
                "send 404 missing file response",
                write_plain_text_response(stream, "404 Not Found", "not found", head_only),
            );
            return;
        }
        Err(_) => {
            log_io_error(
                "send 500 open file response",
                write_plain_text_response(
                    stream,
                    "500 Internal Server Error",
                    "failed to open asset",
                    head_only,
                ),
            );
            return;
        }
    };

    let metadata = match file.metadata() {
        Ok(meta) => meta,
        Err(_) => {
            log_io_error(
                "send 500 metadata response",
                write_plain_text_response(
                    stream,
                    "500 Internal Server Error",
                    "failed to stat asset",
                    head_only,
                ),
            );
            return;
        }
    };

    if !metadata.is_file() {
        log_io_error(
            "send 404 non-file response",
            write_plain_text_response(stream, "404 Not Found", "not found", head_only),
        );
        return;
    }

    let content_length = metadata.len();
    if content_length > MAX_ASSET_BYTES {
        log_io_error(
            "send 413 oversized response",
            write_plain_text_response(
                stream,
                "413 Payload Too Large",
                "asset exceeds maximum allowed size",
                head_only,
            ),
        );
        return;
    }

    if let Err(err) = write_http_headers(stream, "200 OK", content_type, content_length) {
        eprintln!("owo-mux failed to write asset headers: {err}");
        return;
    }

    if !head_only && let Err(err) = io::copy(&mut file.take(content_length), stream) {
        eprintln!("owo-mux failed to stream asset body: {err}");
        return;
    }
    log_io_error("flush asset response", stream.flush());
}

/// Reads and parses an HTTP/1.0 or HTTP/1.1 request head within `CLIENT_IO_TIMEOUT` and `MAX_HTTP_REQUEST_BYTES`.
fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, ParsedRequestError> {
    let deadline = Instant::now() + CLIENT_IO_TIMEOUT;
    let mut buffer = Vec::with_capacity(HTTP_READ_CHUNK_BYTES);
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let mut header_end: Option<usize> = None;

    while buffer.len() < MAX_HTTP_REQUEST_BYTES {
        let Some(remaining_time) = deadline.checked_duration_since(Instant::now()) else {
            return Err(ParsedRequestError::Io);
        };
        if stream.set_read_timeout(Some(remaining_time)).is_err() {
            return Err(ParsedRequestError::Io);
        }

        let bytes_read = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ParsedRequestError::Io),
        };
        // Clamp slice length to the remaining capacity inside MAX_HTTP_REQUEST_BYTES.
        let remaining_capacity = MAX_HTTP_REQUEST_BYTES.saturating_sub(buffer.len());
        let bytes_to_take = bytes_read.min(remaining_capacity);
        buffer.extend_from_slice(&chunk[..bytes_to_take]);

        if let Some(pos) = find_header_terminator(&buffer) {
            header_end = Some(pos);
            break;
        }
    }

    let Some(end_offset) = header_end else {
        if buffer.len() >= MAX_HTTP_REQUEST_BYTES {
            return Err(ParsedRequestError::HeadersTooLarge);
        }
        return Err(ParsedRequestError::BadRequest);
    };

    let header_bytes = &buffer[..end_offset];
    let mut lines = header_bytes.split(|&byte| byte == b'\n');
    let first_line_bytes = lines
        .next()
        .ok_or(ParsedRequestError::BadRequest)?
        .strip_suffix(b"\r")
        .unwrap_or_else(|| {
            header_bytes
                .split(|&byte| byte == b'\n')
                .next()
                .unwrap_or(&[])
        });

    let first_line =
        std::str::from_utf8(first_line_bytes).map_err(|_| ParsedRequestError::BadRequest)?;
    let mut parts = first_line.split(' ');
    let method = parts.next().ok_or(ParsedRequestError::BadRequest)?;
    let target_path = parts.next().ok_or(ParsedRequestError::BadRequest)?;
    let version = parts.next().ok_or(ParsedRequestError::BadRequest)?;
    if parts.next().is_some()
        || method.is_empty()
        || target_path.is_empty()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
    {
        return Err(ParsedRequestError::BadRequest);
    }

    let mut host_header: Option<String> = None;
    for raw_line in lines {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let Some(colon_pos) = line.iter().position(|&byte| byte == b':') else {
            continue;
        };
        if line[..colon_pos].eq_ignore_ascii_case(b"host")
            && let Ok(value) = std::str::from_utf8(&line[colon_pos + 1..])
        {
            host_header = Some(value.trim().to_string());
        }
    }

    Ok(ParsedHttpRequest {
        method: method.to_string(),
        target_path: target_path.to_string(),
        host_header,
    })
}

/// Locates the byte offset of the first `\r\n\r\n` (or fallback `\n\n`) HTTP header terminator.
fn find_header_terminator(buffer: &[u8]) -> Option<usize> {
    if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
        return Some(pos);
    }
    buffer.windows(2).position(|window| window == b"\n\n")
}

/// Returns `true` only when `host_header` matches `127.0.0.1:<listen_port>` or `localhost:<listen_port>`, mitigating DNS rebinding.
fn is_allowed_loopback_host(host_header: Option<&str>, listen_port: u16) -> bool {
    let Some(host) = host_header else {
        return false;
    };
    let expected_ip = format!("127.0.0.1:{listen_port}");
    let expected_localhost = format!("localhost:{listen_port}");
    host.eq_ignore_ascii_case(&expected_ip) || host.eq_ignore_ascii_case(&expected_localhost)
}

/// Writes a `text/plain` HTTP/1.1 response with `status` and optional `body` (omitted for `HEAD`).
fn write_plain_text_response(
    stream: &mut TcpStream,
    status: &str,
    body: &str,
    head_only: bool,
) -> io::Result<()> {
    let bytes = body.as_bytes();
    write_http_headers(stream, status, CONTENT_TYPE_PLAIN_TEXT, bytes.len() as u64)?;
    if !head_only {
        stream.write_all(bytes)?;
    }
    stream.flush()
}

/// Writes hardened `no-store`, `nosniff`, `same-origin`, `Connection: close` HTTP/1.1 response headers.
fn write_http_headers(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    content_length: u64,
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {content_length}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Connection: close\r\n\r\n",
    );
    stream.write_all(header.as_bytes())
}

/// Logs unexpected loopback I/O failures to stderr while ignoring normal client disconnects (`BrokenPipe`/`ConnectionReset`).
fn log_io_error(context: &str, result: io::Result<()>) {
    if let Err(err) = result
        && !matches!(
            err.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        )
    {
        eprintln!("owo-mux artifact server {context}: {err}");
    }
}
