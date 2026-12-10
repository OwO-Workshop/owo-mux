//! Generic Center Stage native macOS `WKWebView` host (`#298`) rendering allowlisted
//! `owo-ui://<surface>/` surfaces over `0600` `AF_UNIX` and scoped local HTML artifacts
//! via `owo-artifact://local/<path>` — zero TCP ports, zero external network requests.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, CursorStyle, FontWeight, MouseButton, Window, canvas, div, prelude::*, px,
    rgb,
};
#[cfg(unix)]
use owo_mux_core::validate_owo_ui_socket_path_before_connect;
use owo_mux_core::{
    BROWSER_DEBUG_INIT_SCRIPT, BrowserBridgeMessage, BrowserConsoleEntry, BrowserConsoleLevel,
    BrowserNetworkEntry, BrowserTelemetryBuffer, BuiltInWebViewMessage, CenterStageView, CoreError,
    JsonValue, MuxBuiltInSurface, OWO_ARTIFACT_SCHEME, OWO_MUX_BUILT_IN_CSP, OWO_MUX_SCHEME,
    OWO_UI_SCHEME, OWO_UI_STRICT_CSP, OpenCenterTabList, OwOUiSurface, OwOUiWebViewTarget,
    SessionId, SidebarMenuTarget, ThemeColors, WebViewBounds, build_owo_artifact_uri,
    default_owo_ui_socket_path, encode_built_in_webview_update_script, fetch_owo_ui_unix_socket,
    is_html_artifact_file, is_owo_ui_socket_unavailable_error, parse_browser_bridge_ipc,
    parse_owo_artifact_request_path, parse_owo_mux_request_surface, parse_owo_ui_request_target,
    render_built_in_surface_html, render_owo_ui_offline_fallback_html, resolve_owo_cli_binary,
    resolve_scoped_artifact_file, validate_browser_url,
};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::http::{Request, Response, StatusCode, header};
use wry::{Rect, WebView, WebViewBuilder};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;

/// Completion callback receiving `(png_bytes, width, height)` from `WKWebView::takeSnapshot`.
pub(crate) type WebViewPngCallback = Box<dyn FnOnce(Result<(Vec<u8>, u32, u32), CoreError>) + Send>;

/// Fixed logical height in pixels of the Center Stage header bar (matches `PANEL_HEADER_HEIGHT_PX` = `56 px` for a continuous top-bar hairline).
pub(crate) const CENTER_STAGE_HEADER_HEIGHT_PX: f32 = crate::theme::PANEL_HEADER_HEIGHT_PX;
/// Maximum file size in bytes served by `owo-artifact://` from a validated local artifact directory (`16 MiB`).
const MAX_LOCAL_ARTIFACT_ASSET_BYTES: usize = 16 * 1024 * 1024;
/// Maximum milliseconds spent polling for `ui.sock` after lazily spawning `owo ui serve-socket`.
const SERVE_SOCKET_WAIT_BUDGET_MS: u64 = 2_500;
/// Polling interval in milliseconds while waiting for `ui.sock` readiness after lazy spawn.
const SERVE_SOCKET_POLL_STEP_MS: u64 = 40;
/// Minimum cooldown in milliseconds between lazy `owo ui serve-socket` spawn attempts.
const SERVE_SOCKET_SPAWN_COOLDOWN_MS: u64 = 3_000;
/// Static argv for lazy `owo ui serve-socket` spin-up (`--idle-timeout-secs 0` keeps it alive for the session).
const SERVE_SOCKET_ARGS: &[&str] = &["ui", "serve-socket", "--idle-timeout-secs", "0"];
/// Maximum number of queued JS -> Rust IPC messages retained before dropping oldest entries.
const MAX_QUEUED_IPC_MESSAGES: usize = 256;

/// Shared synchronized state read by custom `WKURLSchemeHandler` and IPC callbacks off the GPUI thread.
struct CenterWebViewProtocolState {
    /// Latest resolved `ThemeColors` used when rendering built-in and offline fallback HTML documents.
    theme: RwLock<ThemeColors>,
    /// Authorized canonical root directory for `owo-artifact://local/...`, or `None` when no local artifact is open.
    artifact_root: RwLock<Option<PathBuf>>,
    /// Timestamp of the last lazy `owo ui serve-socket` spawn attempt preventing concurrent spawn storms.
    last_spawn_attempt: Mutex<Option<Instant>>,
    /// True when the most recent `owo-ui://` protocol request fell back to offline/503.
    last_owo_ui_offline: AtomicBool,
    /// Bounded FIFO queue of validated JS -> Rust IPC messages received from built-in `owo-mux://` pages.
    ipc_queue: Mutex<VecDeque<BuiltInWebViewMessage>>,
    /// Optional wakeup callback signaling the GPUI shell to drain `ipc_queue`.
    ipc_wakeup: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// True only while a unified `CenterStageView::BrowserSession` is active, enabling validated `http(s)://` navigation.
    allow_http_navigation: AtomicBool,
    /// Bounded console and network log ring buffers captured from the live `WKWebView`.
    browser_telemetry: Mutex<BrowserTelemetryBuffer>,
    /// Monotonic ID generator for in-flight `browser.*` JS evaluation requests.
    next_eval_req_id: AtomicU64,
    /// Pending `browser.*` JS evaluation reply channels keyed by `req_id`.
    pending_evals: Mutex<HashMap<u64, mpsc::SyncSender<Result<JsonValue, String>>>>,
}

impl CenterWebViewProtocolState {
    fn new(theme: ThemeColors) -> Self {
        Self {
            theme: RwLock::new(theme),
            artifact_root: RwLock::new(None),
            last_spawn_attempt: Mutex::new(None),
            last_owo_ui_offline: AtomicBool::new(false),
            ipc_queue: Mutex::new(VecDeque::new()),
            ipc_wakeup: Mutex::new(None),
            allow_http_navigation: AtomicBool::new(false),
            browser_telemetry: Mutex::new(BrowserTelemetryBuffer::new()),
            next_eval_req_id: AtomicU64::new(1),
            pending_evals: Mutex::new(HashMap::new()),
        }
    }

    fn set_allow_http_navigation(&self, allow: bool) {
        self.allow_http_navigation.store(allow, Ordering::Release);
    }

    fn allows_http_navigation(&self) -> bool {
        self.allow_http_navigation.load(Ordering::Acquire)
    }

    fn handle_browser_bridge_message(&self, msg: BrowserBridgeMessage) {
        match msg {
            BrowserBridgeMessage::Console(entry) => {
                let mut guard = match self.browser_telemetry.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.push_console(entry);
            }
            BrowserBridgeMessage::Network(entry) => {
                let mut guard = match self.browser_telemetry.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.push_network(entry);
            }
            BrowserBridgeMessage::EvalResult {
                req_id,
                ok,
                value,
                error,
            } => {
                let sender = {
                    let mut guard = match self.pending_evals.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.remove(&req_id)
                };
                if let Some(tx) = sender {
                    let result = if ok {
                        Ok(value)
                    } else {
                        Err(error.unwrap_or_else(|| "JavaScript evaluation failed".into()))
                    };
                    let _ = tx.send(result);
                }
            }
        }
    }

    fn register_pending_eval(&self) -> (u64, mpsc::Receiver<Result<JsonValue, String>>) {
        let req_id = self.next_eval_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut guard = match self.pending_evals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(req_id, tx);
        (req_id, rx)
    }

    fn cancel_pending_eval(&self, req_id: u64) {
        let mut guard = match self.pending_evals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(&req_id);
    }

    fn query_console_logs(
        &self,
        level: Option<BrowserConsoleLevel>,
        limit: usize,
        clear: bool,
    ) -> Vec<BrowserConsoleEntry> {
        let mut guard = match self.browser_telemetry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.query_console(level, limit, clear)
    }

    fn query_network_log(&self, limit: usize, clear: bool) -> Vec<BrowserNetworkEntry> {
        let mut guard = match self.browser_telemetry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.query_network(limit, clear)
    }

    fn clear_browser_telemetry(&self) {
        let mut guard = match self.browser_telemetry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clear_all();
    }

    fn set_ipc_wakeup(&self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        match self.ipc_wakeup.lock() {
            Ok(mut guard) => *guard = Some(wakeup),
            Err(poisoned) => *poisoned.into_inner() = Some(wakeup),
        }
    }

    fn enqueue_ipc_payload(&self, origin_uri: &str, raw: &str) -> Result<(), CoreError> {
        let sender_surface = parse_owo_mux_request_surface(origin_uri)?;
        let message = BuiltInWebViewMessage::from_json_str(raw)?;
        if let Some(msg_surface) = message.surface()
            && msg_surface != sender_surface
        {
            return Err(CoreError::InvalidConfig {
                key: "ipc.surface".into(),
                message: format!(
                    "built-in webview IPC surface `{msg_surface}` does not match origin `{sender_surface}`"
                ),
            });
        }
        {
            let mut queue = match self.ipc_queue.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if queue.len() >= MAX_QUEUED_IPC_MESSAGES {
                queue.pop_front();
            }
            queue.push_back(message);
        }
        let wakeup = match self.ipc_wakeup.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(wakeup) = wakeup {
            wakeup();
        }
        Ok(())
    }

    fn clear_ipc_queue(&self) {
        let mut queue = match self.ipc_queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        queue.clear();
    }

    fn drain_ipc_messages(&self) -> Vec<BuiltInWebViewMessage> {
        let mut queue = match self.ipc_queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        queue.drain(..).collect()
    }

    fn current_theme(&self) -> ThemeColors {
        self.theme
            .read()
            .map(|guard| *guard)
            .unwrap_or_else(|poisoned| *poisoned.into_inner())
    }

    fn set_theme(&self, theme: ThemeColors) {
        match self.theme.write() {
            Ok(mut guard) => *guard = theme,
            Err(poisoned) => *poisoned.into_inner() = theme,
        }
    }

    fn current_artifact_root(&self) -> Option<PathBuf> {
        self.artifact_root
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn set_artifact_root(&self, root: Option<PathBuf>) {
        match self.artifact_root.write() {
            Ok(mut guard) => *guard = root,
            Err(poisoned) => *poisoned.into_inner() = root,
        }
    }

    fn claim_spawn_slot(&self) -> bool {
        let now = Instant::now();
        let cooldown = Duration::from_millis(SERVE_SOCKET_SPAWN_COOLDOWN_MS);
        let mut guard = match self.last_spawn_attempt.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(prev) = *guard
            && now.duration_since(prev) < cooldown
        {
            return false;
        }
        *guard = Some(now);
        true
    }

    fn was_last_owo_ui_offline(&self) -> bool {
        self.last_owo_ui_offline.load(Ordering::Acquire)
    }

    fn set_last_owo_ui_offline(&self, offline: bool) {
        self.last_owo_ui_offline.store(offline, Ordering::Release);
    }
}

/// Returns `true` ONLY for allowlisted `owo-ui://`, `owo-mux://`, or `owo-artifact://` URIs; rejects all network/file/js navigations.
pub(crate) fn is_allowed_center_webview_navigation(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let ui_prefix = format!("{OWO_UI_SCHEME}://");
    if trimmed
        .get(..ui_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&ui_prefix))
    {
        return parse_owo_ui_request_target(trimmed).is_ok();
    }
    let mux_prefix = format!("{OWO_MUX_SCHEME}://");
    if trimmed
        .get(..mux_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&mux_prefix))
    {
        return parse_owo_mux_request_surface(trimmed).is_ok();
    }
    let artifact_prefix = format!("{OWO_ARTIFACT_SCHEME}://");
    if trimmed
        .get(..artifact_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&artifact_prefix))
    {
        return parse_owo_artifact_request_path(trimmed).is_ok();
    }
    false
}

/// Builds a `wry::http::Response` with status, `Content-Type`, strict CSP, and `Cache-Control: no-store`.
fn build_http_response(
    status: u16,
    content_type: &str,
    csp: Option<&'static str>,
    body: Vec<u8>,
) -> Response<Cow<'static, [u8]>> {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if let Some(policy) = csp {
        builder = builder.header("Content-Security-Policy", policy);
    }
    builder.body(Cow::Owned(body)).unwrap_or_else(|_| {
        let mut fallback = Response::new(Cow::Borrowed(b"response build failed".as_slice()));
        *fallback.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        fallback
    })
}

/// Returns `true` when `target` is the primary HTML document route for `surface` (`/<surface>` or `/<surface>?...`).
fn is_surface_html_entry_target(surface: OwOUiSurface, target: &str) -> bool {
    let base = format!("/{}", surface.as_str());
    target == base
        || target
            .strip_prefix(&base)
            .is_some_and(|rest| rest.starts_with('?'))
}

/// Attempts a single lazy detached spawn of `owo ui serve-socket` from trusted install paths and polls for `ui.sock`.
fn try_lazy_spawn_serve_socket(socket_path: &Path, state: &CenterWebViewProtocolState) -> bool {
    let Some(owo_bin) = resolve_owo_cli_binary() else {
        return false;
    };
    if !state.claim_spawn_slot() {
        return false;
    }
    let spawned = Command::new(&owo_bin)
        .args(SERVE_SOCKET_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_millis(SERVE_SOCKET_WAIT_BUDGET_MS);
    while Instant::now() < deadline {
        #[cfg(unix)]
        if validate_owo_ui_socket_path_before_connect(socket_path).is_ok()
            && UnixStream::connect(socket_path).is_ok()
        {
            return true;
        }
        #[cfg(not(unix))]
        let _ = socket_path;
        thread::sleep(Duration::from_millis(SERVE_SOCKET_POLL_STEP_MS));
    }
    false
}

/// Handles one `owo-ui://` custom protocol request over `0600` `AF_UNIX`, attaching directly to
/// `owod`'s warm `ui.sock` with zero subprocess spawns and falling back to lazy `owo ui serve-socket`
/// strictly on `ENOENT`/`ECONNREFUSED` (never on security errors).
fn handle_owo_ui_protocol_request(
    request: &Request<Vec<u8>>,
    socket_path_override: Option<&Path>,
    allow_lazy_spawn: bool,
    state: &CenterWebViewProtocolState,
) -> Response<Cow<'static, [u8]>> {
    handle_owo_ui_protocol_request_with_spawner(
        request,
        socket_path_override,
        allow_lazy_spawn,
        state,
        try_lazy_spawn_serve_socket,
    )
}

/// Testable seam for [`handle_owo_ui_protocol_request`] with an injectable lazy-spawn hook.
fn handle_owo_ui_protocol_request_with_spawner<F>(
    request: &Request<Vec<u8>>,
    socket_path_override: Option<&Path>,
    allow_lazy_spawn: bool,
    state: &CenterWebViewProtocolState,
    lazy_spawn: F,
) -> Response<Cow<'static, [u8]>>
where
    F: FnOnce(&Path, &CenterWebViewProtocolState) -> bool,
{
    let uri = request.uri().to_string();
    let (surface, target) = match parse_owo_ui_request_target(&uri) {
        Ok(parsed) => parsed,
        Err(err) => {
            return build_http_response(
                403,
                "text/plain; charset=utf-8",
                Some(OWO_UI_STRICT_CSP),
                format!("Forbidden: {err}").into_bytes(),
            );
        }
    };

    let method = request.method().as_str();
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|val| val.to_str().ok());
    let body = request.body().as_slice();

    let resolved_socket = socket_path_override
        .map(Path::to_path_buf)
        .or_else(default_owo_ui_socket_path);
    let Some(socket_path) = resolved_socket else {
        state.set_last_owo_ui_offline(true);
        return render_offline_or_503(
            surface,
            &target,
            state.current_theme(),
            "HOME is unavailable; cannot locate ui.sock",
        );
    };

    let mut fetch_result =
        fetch_owo_ui_unix_socket(&socket_path, surface, method, &target, content_type, body);
    if let Err(ref err) = fetch_result
        && allow_lazy_spawn
        && is_owo_ui_socket_unavailable_error(err)
        && lazy_spawn(&socket_path, state)
    {
        fetch_result =
            fetch_owo_ui_unix_socket(&socket_path, surface, method, &target, content_type, body);
    }

    match fetch_result {
        Ok(resp) => {
            state.set_last_owo_ui_offline(false);
            build_http_response(resp.status, &resp.content_type, Some(resp.csp), resp.body)
        }
        Err(err) => {
            state.set_last_owo_ui_offline(true);
            render_offline_or_503(surface, &target, state.current_theme(), &err.to_string())
        }
    }
}

/// Serves themed offline HTML on surface entry routes and plain `503` on subresources/API endpoints.
fn render_offline_or_503(
    surface: OwOUiSurface,
    target: &str,
    theme: ThemeColors,
    reason: &str,
) -> Response<Cow<'static, [u8]>> {
    if is_surface_html_entry_target(surface, target) {
        let html = render_owo_ui_offline_fallback_html(surface, theme, reason);
        build_http_response(
            200,
            "text/html; charset=utf-8",
            Some(OWO_UI_STRICT_CSP),
            html.into_bytes(),
        )
    } else {
        build_http_response(
            503,
            "text/plain; charset=utf-8",
            Some(OWO_UI_STRICT_CSP),
            format!("OwO UI unavailable: {reason}").into_bytes(),
        )
    }
}

/// Handles one `owo-mux://<slug>/` custom protocol request directly in-app without any external server.
fn handle_owo_mux_protocol_request(
    request: &Request<Vec<u8>>,
    state: &CenterWebViewProtocolState,
) -> Response<Cow<'static, [u8]>> {
    let uri = request.uri().to_string();
    let surface = match parse_owo_mux_request_surface(&uri) {
        Ok(surface) => surface,
        Err(err) => {
            return build_http_response(
                403,
                "text/plain; charset=utf-8",
                Some(OWO_MUX_BUILT_IN_CSP),
                format!("Forbidden: {err}").into_bytes(),
            );
        }
    };
    let html = render_built_in_surface_html(surface, state.current_theme());
    build_http_response(
        200,
        "text/html; charset=utf-8",
        Some(OWO_MUX_BUILT_IN_CSP),
        html.into_bytes(),
    )
}

/// Handles one `owo-artifact://local/<path>` custom protocol request strictly inside `authorized_root`.
fn handle_owo_artifact_protocol_request(
    request: &Request<Vec<u8>>,
    authorized_root: Option<&Path>,
) -> Response<Cow<'static, [u8]>> {
    let uri = request.uri().to_string();
    let rel_path = match parse_owo_artifact_request_path(&uri) {
        Ok(rel) => rel,
        Err(err) => {
            return build_http_response(
                403,
                "text/plain; charset=utf-8",
                None,
                format!("Forbidden: {err}").into_bytes(),
            );
        }
    };
    let Some(root_dir) = authorized_root else {
        return build_http_response(
            403,
            "text/plain; charset=utf-8",
            None,
            b"Forbidden: no active artifact directory".to_vec(),
        );
    };
    let (canonical_file, mime) = match resolve_scoped_artifact_file(root_dir, &rel_path) {
        Ok(resolved) => resolved,
        Err(err) => {
            return build_http_response(
                403,
                "text/plain; charset=utf-8",
                None,
                format!("Forbidden: {err}").into_bytes(),
            );
        }
    };
    let meta = match fs::metadata(&canonical_file) {
        Ok(meta) => meta,
        Err(err) => {
            return build_http_response(
                404,
                "text/plain; charset=utf-8",
                None,
                format!("Not found: {err}").into_bytes(),
            );
        }
    };
    if meta.len() > MAX_LOCAL_ARTIFACT_ASSET_BYTES as u64 {
        return build_http_response(
            413,
            "text/plain; charset=utf-8",
            None,
            b"Artifact file exceeds 16 MiB size cap".to_vec(),
        );
    }
    match fs::read(&canonical_file) {
        Ok(bytes) => build_http_response(200, mime, None, bytes),
        Err(err) => build_http_response(
            500,
            "text/plain; charset=utf-8",
            None,
            format!("Failed to read artifact: {err}").into_bytes(),
        ),
    }
}

/// Manages the single pooled native macOS `WKWebView` occupying the Center Stage pane when a non-Terminal view is active.
pub(crate) struct CenterStageWebViewHost {
    /// Active Center Stage view (`Terminal`, `WebViewSession`, or `Artifact`).
    active_view: CenterStageView,
    /// Ordered deduplicated list of currently open ephemeral artifact sidebar tabs.
    open_tabs: OpenCenterTabList,
    /// Single pooled `wry::WebView` lazily mounted inside the main GPUI window on first non-Terminal open.
    webview: Option<WebView>,
    /// Shared protocol handler state (active theme + authorized local artifact root + spawn cooldown).
    protocol_state: Arc<CenterWebViewProtocolState>,
    /// Active URI loaded or queued for loading into `webview`.
    active_uri: Option<String>,
    /// Last logical window bounds synced to `webview`.
    synced_bounds: Option<WebViewBounds>,
    /// True while any modal or center-overlapping popover occludes the native `WKWebView`.
    occluded: bool,
    /// Cached native `NSView` hidden flag mirroring the last successful `webview.set_visible` call.
    webview_hidden: bool,
    /// True in headless `sim_mode` where GPUI chrome renders without spawning a real `WKWebView`.
    sim_mode: bool,
    /// Latest user-visible host error shown in the Center Stage chrome, if any.
    last_error: Option<String>,
    /// Last JSON state snapshot pushed to the active built-in `owo-mux://` surface (for dedup & tests).
    last_pushed_snapshot: Option<JsonValue>,
}

impl CenterStageWebViewHost {
    /// Creates an idle Center Stage host defaulted to `CenterStageView::Terminal` with zero WebKit allocation.
    pub(crate) fn new(theme: ThemeColors, sim_mode: bool) -> Self {
        Self {
            active_view: CenterStageView::Terminal,
            open_tabs: OpenCenterTabList::new(),
            webview: None,
            protocol_state: Arc::new(CenterWebViewProtocolState::new(theme)),
            active_uri: None,
            synced_bounds: None,
            occluded: false,
            webview_hidden: true,
            sim_mode,
            last_error: None,
            last_pushed_snapshot: None,
        }
    }

    /// Registers a thread-safe wakeup callback triggered whenever JS posts a valid IPC message.
    pub(crate) fn set_ipc_wakeup(&mut self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        self.protocol_state.set_ipc_wakeup(wakeup);
    }

    /// Drains all validated JS -> Rust IPC messages queued from built-in `owo-mux://` views.
    pub(crate) fn drain_ipc_messages(&self) -> Vec<BuiltInWebViewMessage> {
        self.protocol_state.drain_ipc_messages()
    }

    /// Returns the last JSON snapshot pushed to a built-in `owo-mux://` surface (for tests).
    #[cfg(test)]
    pub(crate) fn last_pushed_snapshot(&self) -> Option<&JsonValue> {
        self.last_pushed_snapshot.as_ref()
    }

    /// Returns the currently active `CenterStageView`.
    pub(crate) fn active_view(&self) -> &CenterStageView {
        &self.active_view
    }

    /// Returns the ordered slice of currently open ephemeral artifact tabs.
    pub(crate) fn open_tabs(&self) -> &[CenterStageView] {
        self.open_tabs.tabs()
    }

    /// Returns `true` when the active terminal canvas owns Center Stage.
    pub(crate) const fn is_terminal(&self) -> bool {
        self.active_view.is_terminal()
    }

    /// Returns the active Center Stage URI (`owo-ui://...` or `owo-artifact://...`), if any.
    #[cfg(test)]
    pub(crate) fn active_uri(&self) -> Option<&str> {
        self.active_uri.as_deref()
    }

    /// Returns the latest non-fatal Center Stage host error, if any.
    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Updates the theme palette used for offline fallback HTML rendering and live-syncs any mounted `owo-ui://`/`owo-mux://` `WKWebView`.
    pub(crate) fn set_theme(&mut self, theme: ThemeColors) {
        self.protocol_state.set_theme(theme);
        if let Some(webview) = self.webview.as_ref() {
            if let Err(err) = webview.set_background_color(webview_background_rgba(theme)) {
                eprintln!("owo-mux failed to update center webview background color: {err}");
            }
            if !matches!(self.active_view, CenterStageView::Artifact { .. }) {
                let script = build_live_theme_sync_script(theme);
                if let Err(err) = webview.evaluate_script(&script) {
                    eprintln!("owo-mux failed to push live theme tokens to center webview: {err}");
                }
            }
        }
    }

    /// Shows webview Session `session_id`'s `owo-ui://` page in Center Stage (no sidebar tab: the Session is its row).
    ///
    /// shortcut: one pooled `WKWebView` reloads on every switch, so page state is not kept per Session;
    /// give each Session its own `WebView` if surfaces need to keep in-page state.
    pub(crate) fn show_webview_session(
        &mut self,
        session_id: SessionId,
        target: OwOUiWebViewTarget,
    ) -> Result<(), CoreError> {
        let uri = target.uri();
        self.navigate_webview_session(
            CenterStageView::WebViewSession { session_id, target },
            uri,
            "open owo-ui surface",
        )
    }

    /// Shows built-in `owo-mux://` webview Session `session_id` in Center Stage without any external server.
    pub(crate) fn show_built_in_webview_session(
        &mut self,
        session_id: SessionId,
        surface: MuxBuiltInSurface,
    ) -> Result<(), CoreError> {
        let uri = surface.uri();
        self.navigate_webview_session(
            CenterStageView::BuiltInWebViewSession {
                session_id,
                surface,
            },
            uri,
            "open built-in webview surface",
        )
    }

    /// Shows unified Browser (`WKWebView`) Session `session_id` in Center Stage for validated `url`.
    pub(crate) fn show_browser_session(
        &mut self,
        session_id: SessionId,
        url: String,
        title: String,
    ) -> Result<(), CoreError> {
        let validated_url = validate_browser_url(&url)?;
        self.protocol_state.clear_browser_telemetry();
        self.navigate_webview_session(
            CenterStageView::BrowserSession {
                session_id,
                url: validated_url.clone(),
                title,
            },
            validated_url,
            "open browser session",
        )
    }

    fn navigate_webview_session(
        &mut self,
        view: CenterStageView,
        uri: String,
        error_context: &'static str,
    ) -> Result<(), CoreError> {
        let allow_http = matches!(view, CenterStageView::BrowserSession { .. });
        self.protocol_state.set_allow_http_navigation(allow_http);
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.clear_ipc_queue();
        self.active_view = view;
        self.active_uri = Some(uri.clone());
        self.synced_bounds = None;
        self.last_error = None;
        self.last_pushed_snapshot = None;
        if let Some(webview) = &self.webview
            && let Err(err) = webview.load_url(&uri)
        {
            let msg = format!("failed to navigate center webview to {uri}: {err}");
            self.last_error = Some(msg.clone());
            return Err(CoreError::backend(error_context, msg));
        }
        self.apply_native_visibility();
        Ok(())
    }

    /// Navigates backward in the active `WKWebView` history via native `WKWebView::goBack`.
    pub(crate) fn go_back(&mut self) -> Result<(), CoreError> {
        if self.active_view.is_terminal() {
            return Err(CoreError::backend(
                "browser.back",
                "no active Browser or WebView session",
            ));
        }
        #[cfg(target_os = "macos")]
        if let Some(webview) = &self.webview {
            use wry::WebViewExtMacOS;
            let wk = webview.webview();
            // SAFETY: `goBack` is invoked on the AppKit main thread against a live `WKWebView`.
            let _ = unsafe { wk.goBack() };
        }
        Ok(())
    }

    /// Navigates forward in the active `WKWebView` history via native `WKWebView::goForward`.
    pub(crate) fn go_forward(&mut self) -> Result<(), CoreError> {
        if self.active_view.is_terminal() {
            return Err(CoreError::backend(
                "browser.forward",
                "no active Browser or WebView session",
            ));
        }
        #[cfg(target_os = "macos")]
        if let Some(webview) = &self.webview {
            use wry::WebViewExtMacOS;
            let wk = webview.webview();
            // SAFETY: `goForward` is invoked on the AppKit main thread against a live `WKWebView`.
            let _ = unsafe { wk.goForward() };
        }
        Ok(())
    }

    /// Dispatches a `browser.*` JavaScript action against the live `WKWebView` and returns `(req_id, rx)`
    /// for its asynchronous `window.ipc.postMessage` result.
    pub(crate) fn eval_browser_script(
        &mut self,
        build_script: impl FnOnce(u64) -> String,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        if self.active_view.is_terminal() {
            return Err(CoreError::backend(
                "browser.eval",
                "no active Browser or WebView session",
            ));
        }
        let Some(webview) = &self.webview else {
            return Err(CoreError::backend(
                "browser.eval",
                "Browser WKWebView is not yet mounted (wait for first layout paint)",
            ));
        };
        let (req_id, rx) = self.protocol_state.register_pending_eval();
        let script = build_script(req_id);
        if let Err(err) = webview.evaluate_script(&script) {
            self.protocol_state.cancel_pending_eval(req_id);
            return Err(CoreError::backend(
                "browser.eval",
                format!("failed to evaluate JavaScript on WKWebView: {err}"),
            ));
        }
        Ok((req_id, rx))
    }

    /// Cancels a timed-out `browser.*` JS evaluation request.
    pub(crate) fn cancel_pending_eval(&self, req_id: u64) {
        self.protocol_state.cancel_pending_eval(req_id);
    }

    /// Reads buffered `console.*` logs captured from the active `WKWebView`.
    pub(crate) fn query_console_logs(
        &self,
        level: Option<BrowserConsoleLevel>,
        limit: usize,
        clear: bool,
    ) -> Vec<BrowserConsoleEntry> {
        self.protocol_state.query_console_logs(level, limit, clear)
    }

    /// Reads buffered `fetch`/`XHR` network logs captured from the active `WKWebView`.
    pub(crate) fn query_network_log(&self, limit: usize, clear: bool) -> Vec<BrowserNetworkEntry> {
        self.protocol_state.query_network_log(limit, clear)
    }

    /// Captures a live PNG screenshot of the mounted `WKWebView` via native `WKWebView::takeSnapshot`.
    pub(crate) fn capture_webview_png(
        &self,
        max_width: Option<u32>,
        on_complete: WebViewPngCallback,
    ) -> Result<(), CoreError> {
        if self.active_view.is_terminal() {
            return Err(CoreError::backend(
                "browser.screenshot",
                "no active Browser or WebView session",
            ));
        }
        let Some(webview) = &self.webview else {
            return Err(CoreError::backend(
                "browser.screenshot",
                "Browser WKWebView is not yet mounted",
            ));
        };
        #[cfg(target_os = "macos")]
        {
            use block2::RcBlock;
            use objc2::MainThreadMarker;
            use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
            use objc2_foundation::{NSDictionary, NSError, NSNumber};
            use objc2_web_kit::WKSnapshotConfiguration;
            use wry::WebViewExtMacOS;

            let mtm = MainThreadMarker::new().ok_or_else(|| {
                CoreError::backend(
                    "browser.screenshot",
                    "WKWebView snapshot must be invoked on the macOS main thread",
                )
            })?;
            let wk = webview.webview();
            let callback_slot = Mutex::new(Some(on_complete));
            let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
                let Some(cb) = callback_slot.lock().ok().and_then(|mut guard| guard.take()) else {
                    return;
                };
                // SAFETY: WebKit passes valid `NSError*`/`NSImage*` pointers for this callback scope, and `NSBitmapImageRep` PNG encoding is a standard AppKit call.
                let encoded = unsafe {
                    if !error.is_null() {
                        let desc = (&*error).localizedDescription().to_string();
                        Err(CoreError::backend(
                            "browser.screenshot",
                            format!("WKWebView takeSnapshot failed: {desc}"),
                        ))
                    } else if image.is_null() {
                        Err(CoreError::backend(
                            "browser.screenshot",
                            "WKWebView takeSnapshot returned null NSImage",
                        ))
                    } else {
                        let ns_image = &*image;
                        let Some(tiff_data) = ns_image.TIFFRepresentation() else {
                            cb(Err(CoreError::backend(
                                "browser.screenshot",
                                "NSImage TIFFRepresentation returned nil",
                            )));
                            return;
                        };
                        let Some(rep) = NSBitmapImageRep::imageRepWithData(&tiff_data) else {
                            cb(Err(CoreError::backend(
                                "browser.screenshot",
                                "failed to decode NSBitmapImageRep from WKWebView snapshot",
                            )));
                            return;
                        };
                        let width = u32::try_from(rep.pixelsWide()).unwrap_or(0);
                        let height = u32::try_from(rep.pixelsHigh()).unwrap_or(0);
                        let empty_props = NSDictionary::new();
                        match rep.representationUsingType_properties(
                            NSBitmapImageFileType::PNG,
                            &empty_props,
                        ) {
                            Some(png_data) => Ok((png_data.to_vec(), width, height)),
                            None => Err(CoreError::backend(
                                "browser.screenshot",
                                "failed to encode WKWebView snapshot as PNG",
                            )),
                        }
                    }
                };
                cb(encoded);
            });
            // SAFETY: Configuring `WKSnapshotConfiguration` and invoking `takeSnapshotWithConfiguration:completionHandler:` on the main thread.
            unsafe {
                let config = WKSnapshotConfiguration::new(mtm);
                if let Some(width) = max_width {
                    let ns_width = NSNumber::new_f64(f64::from(width));
                    config.setSnapshotWidth(Some(&ns_width));
                }
                config.setAfterScreenUpdates(true);
                wk.takeSnapshotWithConfiguration_completionHandler(Some(&config), &completion);
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (webview, max_width, on_complete);
            Err(CoreError::backend(
                "browser.screenshot",
                "WKWebView screenshot is only supported on macOS",
            ))
        }
    }

    /// Pushes a JSON state snapshot into `window.__owoMuxUpdate(snapshot)` when a built-in `owo-mux://` surface is active.
    pub(crate) fn push_built_in_state_snapshot(
        &mut self,
        snapshot: &JsonValue,
        force: bool,
    ) -> Result<bool, CoreError> {
        if self.active_view.built_in_surface().is_none() {
            return Ok(false);
        }
        if !force && self.last_pushed_snapshot.as_ref() == Some(snapshot) {
            return Ok(false);
        }
        let script = encode_built_in_webview_update_script(snapshot);
        if !self.sim_mode
            && let Some(webview) = &self.webview
            && let Err(err) = webview.evaluate_script(&script)
        {
            let msg = format!("failed to push built-in webview state: {err}");
            self.last_error = Some(msg.clone());
            return Err(CoreError::backend("push built-in webview state", msg));
        }
        self.last_error = None;
        self.last_pushed_snapshot = Some(snapshot.clone());
        Ok(true)
    }

    /// Opens a validated local HTML artifact inside Center Stage via scoped `owo-artifact://local/<entry>`, recording its ephemeral sidebar tab.
    pub(crate) fn open_local_artifact(
        &mut self,
        canonical_html_path: PathBuf,
        title: String,
    ) -> Result<(), CoreError> {
        let canonical = fs::canonicalize(&canonical_html_path).map_err(|err| {
            CoreError::backend(
                "open center artifact",
                format!(
                    "failed to canonicalize {}: {err}",
                    canonical_html_path.display()
                ),
            )
        })?;
        let root_dir = canonical
            .parent()
            .ok_or_else(|| {
                CoreError::backend(
                    "open center artifact",
                    "artifact file must reside inside a directory",
                )
            })?
            .to_path_buf();
        let file_name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                CoreError::backend(
                    "open center artifact",
                    "artifact filename must be valid UTF-8",
                )
            })?;
        let uri = build_owo_artifact_uri(file_name);
        let view = CenterStageView::Artifact {
            path: canonical,
            title,
        };
        self.protocol_state.set_allow_http_navigation(false);
        self.protocol_state.set_artifact_root(Some(root_dir));
        self.protocol_state.clear_ipc_queue();
        self.open_tabs.open(view.clone());
        self.active_view = view;
        self.active_uri = Some(uri.clone());
        self.synced_bounds = None;
        self.last_error = None;
        self.last_pushed_snapshot = None;
        if let Some(webview) = &self.webview
            && let Err(err) = webview.load_url(&uri)
        {
            let msg = format!("failed to load artifact in center webview: {err}");
            self.last_error = Some(msg.clone());
            return Err(CoreError::backend("open center artifact", msg));
        }
        self.apply_native_visibility();
        Ok(())
    }

    /// Switches Center Stage back to `CenterStageView::Terminal` and hides the native `WKWebView` while keeping open sidebar tabs.
    pub(crate) fn show_terminal(&mut self) -> bool {
        let was_active = !self.active_view.is_terminal();
        self.active_view = CenterStageView::Terminal;
        self.active_uri = None;
        self.synced_bounds = None;
        self.last_error = None;
        self.last_pushed_snapshot = None;
        self.protocol_state.set_allow_http_navigation(false);
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.clear_ipc_queue();
        self.apply_native_visibility();
        was_active
    }

    /// Closes the active artifact tab, returning to `Terminal` and releasing the WebView if no tabs remain.
    pub(crate) fn close_active_tab(&mut self) -> bool {
        if self.active_view.artifact_path().is_none() {
            return false;
        }
        let active = self.active_view.clone();
        self.open_tabs.close_view(&active);
        self.show_terminal();
        self.teardown_webview_if_no_tabs_remain();
        true
    }

    /// Closes and removes the open tab matching `target`, switching back to `Terminal` if it was active and releasing the WebView if no tabs remain.
    pub(crate) fn close_tab(&mut self, target: &SidebarMenuTarget) -> bool {
        let removed = self.open_tabs.close_target(target);
        let was_active = target.matches_center_view(&self.active_view);
        if was_active {
            self.show_terminal();
        }
        self.teardown_webview_if_no_tabs_remain();
        removed || was_active
    }

    /// Closes and removes every open local HTML artifact tab, switching to `Terminal` if an artifact was active.
    pub(crate) fn close_artifact_tabs(&mut self) -> bool {
        let removed = self.open_tabs.close_artifacts();
        let was_active_artifact = self.active_view.artifact_path().is_some();
        if was_active_artifact {
            self.show_terminal();
        }
        self.teardown_webview_if_no_tabs_remain();
        removed || was_active_artifact
    }

    fn teardown_webview_if_no_tabs_remain(&mut self) {
        if self.open_tabs.is_empty() && self.active_view.is_terminal() {
            if let Some(webview) = &self.webview
                && let Err(err) = webview.focus_parent()
            {
                self.last_error = Some(format!(
                    "failed to restore parent focus before center webview teardown: {err}"
                ));
            }
            self.webview = None;
            self.webview_hidden = true;
        }
    }

    /// Reloads the currently active Center Stage `WKWebView` page.
    pub(crate) fn reload(&mut self) -> Result<(), CoreError> {
        if self.active_view.is_terminal() {
            return Ok(());
        }
        if let Some(webview) = &self.webview {
            if let Some(uri) = &self.active_uri {
                if let Err(err) = webview.load_url(uri) {
                    let msg = format!("failed to reload center webview: {err}");
                    self.last_error = Some(msg.clone());
                    return Err(CoreError::backend("reload center webview", msg));
                }
            } else if let Err(err) = webview.reload() {
                let msg = format!("failed to reload center webview: {err}");
                self.last_error = Some(msg.clone());
                return Err(CoreError::backend("reload center webview", msg));
            }
        }
        self.last_error = None;
        self.last_pushed_snapshot = None;
        self.protocol_state.clear_ipc_queue();
        Ok(())
    }

    /// Reloads the active `owo-ui://` surface when it last rendered offline or `ui.sock` is unavailable,
    /// triggering lazy `owo ui serve-socket` spin-up on click/refocus.
    pub(crate) fn reload_if_owo_ui_offline(&mut self) -> Result<bool, CoreError> {
        self.reload_if_owo_ui_offline_with_socket(default_owo_ui_socket_path().as_deref())
    }

    fn reload_if_owo_ui_offline_with_socket(
        &mut self,
        socket_path: Option<&Path>,
    ) -> Result<bool, CoreError> {
        if !matches!(self.active_view, CenterStageView::WebViewSession { .. }) {
            return Ok(false);
        }
        let socket_unavailable = match socket_path {
            #[cfg(unix)]
            Some(path) => validate_owo_ui_socket_path_before_connect(path).is_err(),
            #[cfg(not(unix))]
            Some(_) => false,
            None => true,
        };
        if !self.protocol_state.was_last_owo_ui_offline() && !socket_unavailable {
            return Ok(false);
        }
        self.reload()?;
        Ok(true)
    }

    /// Updates modal/overlay occlusion state, immediately hiding the native `WKWebView` when occluded.
    pub(crate) fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        if !occluded {
            self.synced_bounds = None;
        }
        self.apply_native_visibility();
    }

    /// Returns `true` when the native `WKWebView` should currently be visible on screen.
    pub(crate) fn should_show_native_webview(&self) -> bool {
        !self.sim_mode && !self.active_view.is_terminal() && !self.occluded
    }

    /// Returns the live OS `CursorStyle` to preserve across GPUI repaints when the real macOS pointer
    /// currently hovers this mounted, visible `WKWebView` (prevents GPUI's `reset_cursor_style` from
    /// clobbering `WKWebView`'s `IBeamCursor` / `pointingHandCursor` back to `Arrow` on every frame).
    pub(crate) fn cursor_style_to_preserve_at_live_pointer(
        &self,
        bounds: WebViewBounds,
        window: &Window,
    ) -> Option<CursorStyle> {
        if !self.should_show_native_webview() || !window.is_window_active() {
            return None;
        }
        let (x, y) = live_window_pointer_logical(window)?;
        if !point_in_webview_bounds(x, y, bounds) {
            return None;
        }
        current_macos_cursor_style()
    }

    /// Lazily mounts the single pooled `wry::WebView` inside `window` and syncs logical viewport bounds.
    pub(crate) fn sync_bounds(&mut self, bounds: WebViewBounds, window: &Window) {
        if !self.should_show_native_webview() {
            self.set_mounted_visible(false);
            return;
        }
        if bounds.width == 0 || bounds.height == 0 {
            self.set_mounted_visible(false);
            return;
        }
        if self.webview.is_none()
            && let Err(err) = self.mount_pooled_webview(bounds, window)
        {
            self.last_error = Some(err.to_string());
            return;
        }
        if self.synced_bounds != Some(bounds)
            && let Some(webview) = &self.webview
        {
            let rect = Rect {
                position: LogicalPosition::new(bounds.x, bounds.y).into(),
                size: LogicalSize::new(bounds.width, bounds.height).into(),
            };
            if let Err(err) = webview.set_bounds(rect) {
                self.last_error = Some(format!("failed to position center webview: {err}"));
                return;
            }
            self.synced_bounds = Some(bounds);
        }
        self.set_mounted_visible(true);
    }

    /// Tears down the native `WKWebView` and clears open sidebar tabs cleanly on app shutdown.
    pub(crate) fn shutdown(&mut self) {
        if let Some(webview) = &self.webview {
            let _ = webview.focus_parent();
        }
        self.webview = None;
        self.open_tabs.clear();
        self.active_view = CenterStageView::Terminal;
        self.active_uri = None;
        self.synced_bounds = None;
        self.webview_hidden = true;
        self.last_pushed_snapshot = None;
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.clear_ipc_queue();
    }

    fn apply_native_visibility(&mut self) {
        let visible = self.should_show_native_webview()
            && self
                .synced_bounds
                .is_some_and(|b| b.width > 0 && b.height > 0);
        self.set_mounted_visible(visible);
    }

    fn set_mounted_visible(&mut self, visible: bool) {
        let should_be_hidden = !visible;
        if let Some(webview) = &self.webview
            && self.webview_hidden != should_be_hidden
        {
            match webview.set_visible(visible) {
                Ok(()) => {
                    self.webview_hidden = should_be_hidden;
                    if should_be_hidden && let Err(err) = webview.focus_parent() {
                        self.last_error = Some(format!(
                            "failed to restore parent focus after hiding center webview: {err}"
                        ));
                    }
                }
                Err(err) => {
                    self.last_error =
                        Some(format!("failed to toggle center webview visibility: {err}"));
                }
            }
        }
    }

    fn mount_pooled_webview(
        &mut self,
        bounds: WebViewBounds,
        window: &Window,
    ) -> Result<(), CoreError> {
        let initial_url = self
            .active_uri
            .clone()
            .unwrap_or_else(|| OwOUiSurface::Mux.uri());
        let ui_state = Arc::clone(&self.protocol_state);
        let mux_state = Arc::clone(&self.protocol_state);
        let artifact_state = Arc::clone(&self.protocol_state);
        let ipc_state = Arc::clone(&self.protocol_state);
        let nav_state = Arc::clone(&self.protocol_state);

        let rect = Rect {
            position: LogicalPosition::new(bounds.x, bounds.y).into(),
            size: LogicalSize::new(bounds.width, bounds.height).into(),
        };

        let initial_theme = self.protocol_state.current_theme();
        let webview = WebViewBuilder::new()
            .with_bounds(rect)
            .with_background_color(webview_background_rgba(initial_theme))
            .with_initialization_script(BROWSER_DEBUG_INIT_SCRIPT)
            .with_asynchronous_custom_protocol(
                OWO_UI_SCHEME.to_string(),
                move |_id, req, responder| {
                    let state = Arc::clone(&ui_state);
                    thread::spawn(move || {
                        let response = handle_owo_ui_protocol_request(&req, None, true, &state);
                        responder.respond(response);
                    });
                },
            )
            .with_custom_protocol(OWO_MUX_SCHEME.to_string(), move |_id, req| {
                handle_owo_mux_protocol_request(&req, &mux_state)
            })
            .with_custom_protocol(OWO_ARTIFACT_SCHEME.to_string(), move |_id, req| {
                let root = artifact_state.current_artifact_root();
                handle_owo_artifact_protocol_request(&req, root.as_deref())
            })
            .with_ipc_handler(move |req| {
                if let Some(browser_msg) = parse_browser_bridge_ipc(req.body()) {
                    ipc_state.handle_browser_bridge_message(browser_msg);
                    return;
                }
                let origin = req.uri().to_string();
                if let Err(err) = ipc_state.enqueue_ipc_payload(&origin, req.body()) {
                    eprintln!("owo-mux ignored invalid built-in webview IPC message: {err}");
                }
            })
            .with_navigation_handler(move |url| {
                if nav_state.allows_http_navigation() {
                    validate_browser_url(&url).is_ok()
                } else {
                    is_allowed_center_webview_navigation(&url)
                }
            })
            .with_new_window_req_handler(|_url, _features| wry::NewWindowResponse::Deny)
            .with_url(&initial_url)
            .build_as_child(window)
            .map_err(|err| {
                CoreError::backend(
                    "mount center webview",
                    format!("failed to create native WKWebView: {err}"),
                )
            })?;

        self.webview = Some(webview);
        self.synced_bounds = Some(bounds);
        self.webview_hidden = false;
        self.last_error = None;
        self.last_pushed_snapshot = None;
        self.protocol_state.clear_ipc_queue();
        Ok(())
    }
}

/// Returns `true` when logical window coordinate `(x, y)` lies inside non-empty `bounds`.
pub(crate) fn point_in_webview_bounds(x: f32, y: f32, bounds: WebViewBounds) -> bool {
    if bounds.width == 0 || bounds.height == 0 {
        return false;
    }
    let min_x = bounds.x as f32;
    let min_y = bounds.y as f32;
    let max_x = min_x + bounds.width as f32;
    let max_y = min_y + bounds.height as f32;
    x >= min_x && x < max_x && y >= min_y && y < max_y
}

/// Queries the live OS mouse location in GPUI top-left logical window coordinates even when a child `WKWebView` captures AppKit `mouseMoved:` events.
#[cfg(target_os = "macos")]
fn live_window_pointer_logical(window: &Window) -> Option<(f32, f32)> {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let raw = HasWindowHandle::window_handle(window).ok()?.as_raw();
    let RawWindowHandle::AppKit(handle) = raw else {
        return None;
    };
    // SAFETY: `HasWindowHandle` guarantees `ns_view` is a live `NSView` for the lifetime of `&Window`,
    // and GPUI `prepaint` always executes on the AppKit main thread.
    let ns_view: &NSView = unsafe { &*(handle.ns_view.as_ptr().cast::<NSView>()) };
    let ns_window = ns_view.window()?;
    let pos = ns_window.mouseLocationOutsideOfEventStream();
    let content_height = f32::from(window.viewport_size().height);
    Some((pos.x as f32, content_height - pos.y as f32))
}

#[cfg(not(target_os = "macos"))]
fn live_window_pointer_logical(_window: &Window) -> Option<(f32, f32)> {
    None
}

/// Maps the current AppKit `[NSCursor currentCursor]` singleton onto the matching GPUI `CursorStyle`
/// so GPUI's `MacPlatform::set_cursor_style` sees `new_cursor == old_cursor` and skips `[new_cursor set]`.
#[cfg(target_os = "macos")]
#[expect(
    deprecated,
    reason = "GPUI 0.2.2 and WebKit still set AppKit's resize*Cursor singletons on macOS 14/15"
)]
fn current_macos_cursor_style() -> Option<CursorStyle> {
    use objc2::rc::Retained;
    use objc2_app_kit::NSCursor;

    let current = NSCursor::currentCursor();
    let check =
        |candidate: Retained<NSCursor>| Retained::as_ptr(&current) == Retained::as_ptr(&candidate);
    if check(NSCursor::arrowCursor()) {
        Some(CursorStyle::Arrow)
    } else if check(NSCursor::IBeamCursor()) {
        Some(CursorStyle::IBeam)
    } else if check(NSCursor::pointingHandCursor()) {
        Some(CursorStyle::PointingHand)
    } else if check(NSCursor::openHandCursor()) {
        Some(CursorStyle::OpenHand)
    } else if check(NSCursor::closedHandCursor()) {
        Some(CursorStyle::ClosedHand)
    } else if check(NSCursor::crosshairCursor()) {
        Some(CursorStyle::Crosshair)
    } else if check(NSCursor::resizeLeftRightCursor()) {
        Some(CursorStyle::ResizeLeftRight)
    } else if check(NSCursor::resizeUpDownCursor()) {
        Some(CursorStyle::ResizeUpDown)
    } else if check(NSCursor::resizeLeftCursor()) {
        Some(CursorStyle::ResizeLeft)
    } else if check(NSCursor::resizeRightCursor()) {
        Some(CursorStyle::ResizeRight)
    } else if check(NSCursor::resizeUpCursor()) {
        Some(CursorStyle::ResizeUp)
    } else if check(NSCursor::resizeDownCursor()) {
        Some(CursorStyle::ResizeDown)
    } else if check(NSCursor::IBeamCursorForVerticalLayout()) {
        Some(CursorStyle::IBeamCursorForVerticalLayout)
    } else if check(NSCursor::operationNotAllowedCursor()) {
        Some(CursorStyle::OperationNotAllowed)
    } else if check(NSCursor::dragLinkCursor()) {
        Some(CursorStyle::DragLink)
    } else if check(NSCursor::dragCopyCursor()) {
        Some(CursorStyle::DragCopy)
    } else if check(NSCursor::contextualMenuCursor()) {
        Some(CursorStyle::ContextualMenu)
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn current_macos_cursor_style() -> Option<CursorStyle> {
    None
}

/// Renders the Center Stage `WKWebView` container: slim `30 px` header bar + native WebView viewport slot.
pub(crate) fn render_center_stage_webview_panel(
    view: &CenterStageView,
    error_message: Option<&str>,
    is_sharing_artifact: bool,
    sim_mode: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let title = view.title();
    let placeholder_subtitle = match view {
        CenterStageView::Terminal => String::new(),
        CenterStageView::WebViewSession { target, .. } => target.uri(),
        CenterStageView::BuiltInWebViewSession { surface, .. } => surface.uri(),
        CenterStageView::Artifact { path, .. } => path.display().to_string(),
        CenterStageView::BrowserSession { url, .. } => url.clone(),
    };
    let artifact_browser_path = view.artifact_path().map(Path::to_path_buf);
    let is_artifact = artifact_browser_path.is_some();
    let header_subtitle = (is_artifact || matches!(view, CenterStageView::BrowserSession { .. }))
        .then(|| placeholder_subtitle.clone());
    let error_banner = error_message.map(ToOwned::to_owned);
    let shell_entity = cx.entity().clone();

    let header = div()
        .id("center-stage-header")
        .flex_shrink_0()
        .w_full()
        .h(px(CENTER_STAGE_HEADER_HEIGHT_PX))
        .px_3()
        .bg(rgb(colors.bg_panel))
        .border_b_1()
        .border_color(rgb(crate::theme::top_bar_hairline_color(colors)))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .when(is_artifact, |el| {
                    el.child(
                        div()
                            .id("center-stage-back-to-terminal")
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .hover(|style| {
                                style
                                    .bg(rgb(colors.bg_surface_hover))
                                    .border_color(rgb(colors.border_accent))
                            })
                            .tooltip(simple_tooltip_builder(
                                "Return to active Terminal session (keeps tab open)",
                                colors,
                            ))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_primary))
                            .whitespace_nowrap()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.show_terminal_keep_center_tabs(window, cx);
                                }),
                            )
                            .child("← Back to Terminal"),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(title.clone()),
                )
                .when_some(header_subtitle, |el, sub| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(sub),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .id("center-stage-reload")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                        })
                        .tooltip(simple_tooltip_builder("Reload surface", colors))
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .whitespace_nowrap()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.reload_center_stage_view(cx);
                            }),
                        )
                        .child("Reload"),
                )
                .when_some(artifact_browser_path, |el, path| {
                    let is_html = is_html_artifact_file(&path);
                    let share_path = path.clone();
                    let share_title = title.clone();
                    let share_label = if is_sharing_artifact {
                        "Sharing\u{2026}"
                    } else {
                        "Share"
                    };
                    let share_tooltip = if is_sharing_artifact {
                        "Publishing secret Gist\u{2026}"
                    } else {
                        "Share link (publishes secret Gist)"
                    };
                    el.when(is_html, |el| {
                        el.child(
                            div()
                                .id("center-stage-share-artifact")
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                })
                                .tooltip(simple_tooltip_builder(share_tooltip, colors))
                                .text_xs()
                                .text_color(rgb(if is_sharing_artifact {
                                    colors.text_muted
                                } else {
                                    colors.text_secondary
                                }))
                                .whitespace_nowrap()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.share_center_stage_artifact(
                                            share_path.clone(),
                                            share_title.clone(),
                                            cx,
                                        );
                                    }),
                                )
                                .child(share_label),
                        )
                    })
                    .child(
                        div()
                            .id("center-stage-open-browser")
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .hover(|style| {
                                style
                                    .bg(rgb(colors.bg_surface_hover))
                                    .border_color(rgb(colors.border_accent))
                            })
                            .tooltip(simple_tooltip_builder(
                                "Open local artifact in external browser",
                                colors,
                            ))
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .whitespace_nowrap()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, _window, cx| {
                                    cx.stop_propagation();
                                    shell.open_center_artifact_in_external_browser(&path, cx);
                                }),
                            )
                            .child("Open in Browser ↗"),
                    )
                })
                .child(
                    div()
                        .id("center-stage-close-tab")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder(
                            if is_artifact {
                                "Close tab (⌘W)"
                            } else {
                                "Close session (⌘W)"
                            },
                            colors,
                        ))
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .whitespace_nowrap()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.close_active_center_stage_tab(window, cx);
                            }),
                        )
                        .child("× Close"),
                )
                .child(super::render_top_right_product_badge(colors)),
        );

    let viewport_placeholder = if sim_mode || error_banner.is_some() {
        let body_copy = error_banner.unwrap_or_else(|| {
            if view.built_in_surface().is_some() {
                format!(
                    "Built-in in-app WKWebView surface ({placeholder_subtitle}) · zero-network · live JS bridge"
                )
            } else {
                format!(
                    "Zero-network local WKWebView surface ({placeholder_subtitle}) · 0600 AF_UNIX · strict CSP"
                )
            }
        });
        Some(
            div()
                .id("center-stage-surface-placeholder")
                .size_full()
                .p_6()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .max_w(px(520.0))
                        .w_full()
                        .p_5()
                        .rounded_lg()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(crate::theme::contrasting_accent_fg(
                                    colors,
                                    colors.bg_surface,
                                )))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(placeholder_subtitle),
                        )
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .child(body_copy),
                        ),
                ),
        )
    } else {
        None
    };

    let bounds_sync_canvas = canvas(
        move |bounds, window, cx| {
            let x = f32::from(bounds.origin.x).round().max(0.0) as i32;
            let y = f32::from(bounds.origin.y).round().max(0.0) as i32;
            let width = f32::from(bounds.size.width).round().max(0.0) as u32;
            let height = f32::from(bounds.size.height).round().max(0.0) as u32;
            let webview_bounds = WebViewBounds {
                x,
                y,
                width,
                height,
            };
            shell_entity.update(cx, |shell, _cx| {
                shell.sync_center_stage_webview_bounds(webview_bounds, window);
            });
        },
        |_bounds, (), _window, _cx| {},
    )
    .absolute()
    .inset_0();

    div()
        .id("center-stage-webview-container")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(rgb(colors.bg_window))
        .flex()
        .flex_col()
        .child(header)
        .child(
            div()
                .id("center-stage-webview-slot")
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .bg(rgb(colors.bg_window))
                .when_some(viewport_placeholder, |el, card| el.child(card))
                .child(bounds_sync_canvas),
        )
        .into_any_element()
}

/// Converts `colors.bg_window` into an opaque `(r, g, b, 255)` tuple for `wry` native `WKWebView` background setup.
pub(crate) const fn webview_background_rgba(colors: ThemeColors) -> (u8, u8, u8, u8) {
    let rgb = crate::theme::rgb_from_u32(colors.bg_window);
    (rgb.r, rgb.g, rgb.b, 0xFF)
}

/// Builds a pure, strict-CSP-safe JS snippet that updates all canonical `--owo-*` CSS custom properties
/// and dispatches `owo:theme-change` on a mounted `owo-ui://` / `owo-mux://` document without reloading.
pub(crate) fn build_live_theme_sync_script(colors: ThemeColors) -> String {
    let hex = |c: u32| format!("#{:06X}", c & 0x00FF_FFFF);
    let accent_ink = crate::theme::contrasting_foreground_for_bg(colors.accent_primary);
    let accent_text = crate::theme::contrasting_accent_fg(colors, colors.bg_surface);
    let is_light = crate::theme::is_light_rgb(crate::theme::rgb_from_u32(colors.bg_window));
    let color_scheme = if is_light { "light" } else { "dark" };
    let bg_window = hex(colors.bg_window);
    format!(
        "(function(){{var r=document.documentElement;if(!r)return;var s=r.style;\
s.setProperty('color-scheme','{color_scheme}');\
s.setProperty('--owo-bg-window','{bg_window}');\
s.setProperty('--owo-bg-panel','{}');\
s.setProperty('--owo-bg-surface','{}');\
s.setProperty('--owo-bg-surface-active','{}');\
s.setProperty('--owo-bg-surface-hover','{}');\
s.setProperty('--owo-border-subtle','{}');\
s.setProperty('--owo-border-accent','{}');\
s.setProperty('--owo-text-primary','{}');\
s.setProperty('--owo-text-secondary','{}');\
s.setProperty('--owo-text-muted','{}');\
s.setProperty('--owo-status-running','{}');\
s.setProperty('--owo-status-attention','{}');\
s.setProperty('--owo-status-stopped','{}');\
s.setProperty('--owo-status-error','{}');\
s.setProperty('--owo-context-warn','{}');\
s.setProperty('--owo-accent-primary','{}');\
s.setProperty('--owo-accent-primary-hover','{}');\
s.setProperty('--owo-accent-text','{}');\
s.setProperty('--owo-accent-ink','{}');\
s.setProperty('--owo-terminal-bg','{}');\
s.setProperty('--owo-terminal-fg','{}');\
s.setProperty('--owo-terminal-cursor','{}');\
s.background='{bg_window}';\
try{{window.dispatchEvent(new CustomEvent('owo:theme-change',{{detail:{{bgWindow:'{bg_window}',colorScheme:'{color_scheme}'}}}}));}}catch(_e){{}}\
}})();",
        hex(colors.bg_panel),
        hex(colors.bg_surface),
        hex(colors.bg_surface_active),
        hex(colors.bg_surface_hover),
        hex(colors.border_subtle),
        hex(colors.border_accent),
        hex(colors.text_primary),
        hex(colors.text_secondary),
        hex(colors.text_muted),
        hex(colors.status_running),
        hex(colors.status_attention),
        hex(colors.status_stopped),
        hex(colors.status_error),
        hex(colors.context_warn),
        hex(colors.accent_primary),
        hex(colors.accent_primary_hover),
        hex(accent_text),
        hex(accent_ink),
        hex(colors.terminal_bg),
        hex(colors.terminal_fg),
        hex(colors.terminal_cursor),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use owo_mux_core::{
        BuiltInWebViewMessage, CenterStageView, JsonValue, MuxBuiltInSurface, OWO_MUX_BUILT_IN_CSP,
        OWO_UI_STRICT_CSP, OwOUiSurface, OwOUiWebViewTarget, SessionId, ThemeColors, ThemePreset,
    };
    use wry::http::Request;

    use super::{
        CENTER_STAGE_HEADER_HEIGHT_PX, CenterStageWebViewHost, CenterWebViewProtocolState,
        build_live_theme_sync_script, handle_owo_artifact_protocol_request,
        handle_owo_mux_protocol_request, handle_owo_ui_protocol_request,
        is_allowed_center_webview_navigation, webview_background_rgba,
    };

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Result<Self, std::io::Error> {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "owo-center-webview-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn navigation_handler_allows_only_validated_custom_schemes() {
        assert!(is_allowed_center_webview_navigation("owo-ui://mux/"));
        assert!(is_allowed_center_webview_navigation(
            "owo-ui://config/tokens/tokens.css"
        ));
        assert!(is_allowed_center_webview_navigation("owo-mux://kanban/"));
        assert!(is_allowed_center_webview_navigation(
            "owo-mux://system-monitor/"
        ));
        assert!(is_allowed_center_webview_navigation(
            "owo-mux://session-tracker/"
        ));
        assert!(is_allowed_center_webview_navigation(
            "owo-artifact://local/report.html"
        ));

        assert!(!is_allowed_center_webview_navigation(
            "https://example.com/"
        ));
        assert!(!is_allowed_center_webview_navigation(
            "http://127.0.0.1:8080/"
        ));
        assert!(!is_allowed_center_webview_navigation("file:///etc/passwd"));
        assert!(!is_allowed_center_webview_navigation("javascript:alert(1)"));
        assert!(!is_allowed_center_webview_navigation("owo-ui://unknown/"));
        assert!(!is_allowed_center_webview_navigation("owo-mux://unknown/"));
        assert!(!is_allowed_center_webview_navigation(
            "owo-mux://kanban/../secret"
        ));
        assert!(!is_allowed_center_webview_navigation(
            "owo-ui://mux/../secret"
        ));
        assert!(!is_allowed_center_webview_navigation(
            "owo-artifact://local/../secret.html"
        ));
    }

    #[test]
    fn host_state_transitions_and_modal_occlusion() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("host-state")?;
        let html_file = dir.path.join("summary.html");
        fs::write(&html_file, "<h1>Summary</h1>")?;

        let mut host =
            CenterStageWebViewHost::new(ThemeColors::from_preset(ThemePreset::Midnight), false);
        assert!(host.is_terminal());
        assert!(host.open_tabs().is_empty());
        assert!(!host.should_show_native_webview());

        let mux = CenterStageView::WebViewSession {
            session_id: SessionId::new(4),
            target: OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?,
        };
        let jobs = OwOUiWebViewTarget::new(OwOUiSurface::Print, Some("jobs"))?;
        host.show_webview_session(
            SessionId::new(4),
            OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?,
        )?;
        assert_eq!(host.active_view(), &mux);
        assert!(host.open_tabs().is_empty());
        assert_eq!(host.active_uri(), Some("owo-ui://mux/"));
        assert!(host.should_show_native_webview());
        assert!(!host.close_active_tab());
        assert_eq!(host.active_view(), &mux);

        host.show_webview_session(SessionId::new(5), jobs)?;
        assert_eq!(host.active_uri(), Some("owo-ui://print/#/jobs"));
        assert!(host.open_tabs().is_empty());
        assert!(host.show_terminal());
        assert!(host.is_terminal());
        assert!(!host.show_terminal());

        host.show_webview_session(
            SessionId::new(4),
            OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?,
        )?;
        host.set_occluded(true);
        assert!(!host.should_show_native_webview());
        host.set_occluded(false);
        assert!(host.should_show_native_webview());

        host.open_local_artifact(html_file.clone(), "Summary".to_string())?;
        assert_eq!(host.active_view().kind_str(), "artifact");
        assert_eq!(host.open_tabs().len(), 1);
        assert_eq!(host.active_uri(), Some("owo-artifact://local/summary.html"));
        assert!(host.should_show_native_webview());

        assert!(host.close_active_tab());
        assert!(host.is_terminal());
        assert!(host.open_tabs().is_empty());
        assert!(!host.should_show_native_webview());
        assert!(!host.close_active_tab());
        Ok(())
    }

    #[test]
    fn owo_ui_protocol_returns_403_on_bad_uri_and_offline_html_when_socket_absent()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("offline-fallback")?;
        let missing_sock = dir.path.join("missing.sock");
        let state = CenterWebViewProtocolState::new(ThemeColors::from_preset(ThemePreset::Nord));

        let bad_req = Request::builder()
            .uri("owo-ui://unknown/")
            .body(Vec::new())?;
        let bad_resp = handle_owo_ui_protocol_request(&bad_req, Some(&missing_sock), false, &state);
        assert_eq!(bad_resp.status().as_u16(), 403);
        assert_eq!(
            bad_resp
                .headers()
                .get("Content-Security-Policy")
                .and_then(|v| v.to_str().ok()),
            Some(OWO_UI_STRICT_CSP)
        );

        let offline_req = Request::builder().uri("owo-ui://mux/").body(Vec::new())?;
        let offline_resp =
            handle_owo_ui_protocol_request(&offline_req, Some(&missing_sock), false, &state);
        assert_eq!(offline_resp.status().as_u16(), 200);
        let body = std::str::from_utf8(offline_resp.body())?;
        assert!(body.contains("Settings is offline"));
        assert!(!body.contains("<script"));
        Ok(())
    }

    #[test]
    fn owo_artifact_protocol_serves_scoped_file_and_blocks_traversal()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("artifact-proto")?;
        let html_file = dir.path.join("index.html");
        fs::write(&html_file, "<h1>Hello Artifact</h1>")?;

        let ok_req = Request::builder()
            .uri("owo-artifact://local/index.html")
            .body(Vec::new())?;
        let ok_resp = handle_owo_artifact_protocol_request(&ok_req, Some(&dir.path));
        assert_eq!(ok_resp.status().as_u16(), 200);
        assert_eq!(ok_resp.body().as_ref(), b"<h1>Hello Artifact</h1>");

        let unscoped_resp = handle_owo_artifact_protocol_request(&ok_req, None);
        assert_eq!(unscoped_resp.status().as_u16(), 403);

        let escape_req = Request::builder()
            .uri("owo-artifact://local/../secret.html")
            .body(Vec::new())?;
        let escape_resp = handle_owo_artifact_protocol_request(&escape_req, Some(&dir.path));
        assert_eq!(escape_resp.status().as_u16(), 403);
        Ok(())
    }

    #[test]
    fn owo_mux_protocol_serves_built_in_html_without_socket_and_rejects_bad_uri()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = CenterWebViewProtocolState::new(ThemeColors::from_preset(ThemePreset::Nord));

        for surface in MuxBuiltInSurface::ALL {
            let req = Request::builder().uri(surface.uri()).body(Vec::new())?;
            let resp = handle_owo_mux_protocol_request(&req, &state);
            assert_eq!(resp.status().as_u16(), 200);
            assert_eq!(
                resp.headers()
                    .get("Content-Security-Policy")
                    .and_then(|v| v.to_str().ok()),
                Some(OWO_MUX_BUILT_IN_CSP)
            );
            let body = std::str::from_utf8(resp.body())?;
            assert!(body.contains(surface.title()));
            assert!(body.contains("--owo-bg-window:"));
            assert!(body.contains("window.__owoMuxUpdate"));
            assert!(body.contains("window.ipc.postMessage"));
        }

        let bad_req = Request::builder()
            .uri("owo-mux://unknown/")
            .body(Vec::new())?;
        let bad_resp = handle_owo_mux_protocol_request(&bad_req, &state);
        assert_eq!(bad_resp.status().as_u16(), 403);
        Ok(())
    }

    #[test]
    fn host_switches_between_built_in_owo_ui_artifact_and_terminal_with_bridge()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("bridge-host")?;
        let html_file = dir.path.join("report.html");
        fs::write(&html_file, "<h1>Report</h1>")?;

        let mut host =
            CenterStageWebViewHost::new(ThemeColors::from_preset(ThemePreset::Midnight), true);
        let wakeups = Arc::new(AtomicUsize::new(0));
        let wakeups_clone = Arc::clone(&wakeups);
        host.set_ipc_wakeup(Arc::new(move || {
            wakeups_clone.fetch_add(1, Ordering::Relaxed);
        }));

        // Terminal -> built-in owo-mux://
        host.show_built_in_webview_session(SessionId::new(10), MuxBuiltInSurface::Kanban)?;
        assert_eq!(
            host.active_view(),
            &CenterStageView::BuiltInWebViewSession {
                session_id: SessionId::new(10),
                surface: MuxBuiltInSurface::Kanban,
            }
        );
        assert_eq!(host.active_uri(), Some("owo-mux://kanban/"));

        // Rust -> JS snapshot push + dedup + force push
        let mut map = BTreeMap::new();
        map.insert("surface".into(), JsonValue::String("kanban".into()));
        let snap = JsonValue::Object(map);
        assert!(host.push_built_in_state_snapshot(&snap, false)?);
        assert_eq!(host.last_pushed_snapshot(), Some(&snap));
        assert!(!host.push_built_in_state_snapshot(&snap, false)?);
        assert!(host.push_built_in_state_snapshot(&snap, true)?);

        // JS -> Rust IPC queue + origin validation + wakeup + malformed/spoofed rejection
        host.protocol_state.enqueue_ipc_payload(
            "owo-mux://kanban/",
            r#"{"type":"ready","surface":"kanban"}"#,
        )?;
        host.protocol_state.enqueue_ipc_payload(
            "owo-mux://kanban/",
            r#"{"type":"focus_session","session_id":7}"#,
        )?;
        assert!(
            host.protocol_state
                .enqueue_ipc_payload("owo-mux://kanban/", "not-json")
                .is_err()
        );
        assert!(
            host.protocol_state
                .enqueue_ipc_payload(
                    "owo-artifact://local/report.html",
                    r#"{"type":"focus_session","session_id":7}"#,
                )
                .is_err()
        );
        assert!(
            host.protocol_state
                .enqueue_ipc_payload(
                    "owo-ui://mux/",
                    r#"{"type":"focus_session","session_id":7}"#,
                )
                .is_err()
        );
        assert!(
            host.protocol_state
                .enqueue_ipc_payload(
                    "owo-mux://kanban/",
                    r#"{"type":"ready","surface":"system-monitor"}"#,
                )
                .is_err()
        );
        assert_eq!(wakeups.load(Ordering::Relaxed), 2);
        assert_eq!(
            host.drain_ipc_messages(),
            vec![
                BuiltInWebViewMessage::Ready {
                    surface: MuxBuiltInSurface::Kanban,
                },
                BuiltInWebViewMessage::FocusSession {
                    session_id: SessionId::new(7),
                },
            ]
        );
        assert!(host.drain_ipc_messages().is_empty());

        // Switching away clears any queued stale IPC messages
        host.protocol_state.enqueue_ipc_payload(
            "owo-mux://kanban/",
            r#"{"type":"focus_session","session_id":9}"#,
        )?;
        host.show_webview_session(
            SessionId::new(11),
            OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?,
        )?;
        assert!(host.drain_ipc_messages().is_empty());
        assert_eq!(host.active_uri(), Some("owo-ui://mux/"));
        assert!(!host.push_built_in_state_snapshot(&snap, true)?);

        host.open_local_artifact(html_file, "Report".into())?;
        assert_eq!(host.active_uri(), Some("owo-artifact://local/report.html"));

        host.show_built_in_webview_session(SessionId::new(12), MuxBuiltInSurface::SystemMonitor)?;
        assert_eq!(host.active_uri(), Some("owo-mux://system-monitor/"));
        assert!(host.push_built_in_state_snapshot(&snap, false)?);

        assert!(host.show_terminal());
        assert!(host.is_terminal());
        assert_eq!(host.last_pushed_snapshot(), None);
        Ok(())
    }

    #[test]
    fn point_in_webview_bounds_checks_half_open_rect_and_empty_bounds() {
        let bounds = owo_mux_core::WebViewBounds {
            x: 240,
            y: 30,
            width: 800,
            height: 600,
        };
        assert!(super::point_in_webview_bounds(240.0, 30.0, bounds));
        assert!(super::point_in_webview_bounds(500.0, 120.0, bounds));
        assert!(super::point_in_webview_bounds(1039.5, 629.5, bounds));
        assert!(!super::point_in_webview_bounds(239.9, 120.0, bounds));
        assert!(!super::point_in_webview_bounds(500.0, 29.9, bounds));
        assert!(!super::point_in_webview_bounds(1040.0, 120.0, bounds));
        assert!(!super::point_in_webview_bounds(500.0, 630.0, bounds));
        assert!(!super::point_in_webview_bounds(
            0.0,
            0.0,
            owo_mux_core::WebViewBounds {
                x: 0,
                y: 0,
                width: 0,
                height: 600,
            },
        ));
    }

    #[test]
    fn serve_socket_lazy_spawn_config_uses_realistic_budget_and_no_idle_timeout() {
        const { assert!(super::SERVE_SOCKET_WAIT_BUDGET_MS >= 2_500) };
        assert_eq!(
            super::SERVE_SOCKET_ARGS,
            &["ui", "serve-socket", "--idle-timeout-secs", "0"]
        );
    }

    #[test]
    fn reload_if_owo_ui_offline_reloads_when_socket_missing_or_last_request_offline()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("reload-offline")?;
        let missing_sock = dir.path.join("missing.sock");

        let mut host =
            CenterStageWebViewHost::new(ThemeColors::from_preset(ThemePreset::Midnight), true);
        // Terminal view never reloads.
        assert!(!host.reload_if_owo_ui_offline_with_socket(Some(&missing_sock))?);

        // Open owo-ui://config/ surface.
        host.show_webview_session(
            SessionId::new(21),
            OwOUiWebViewTarget::new(OwOUiSurface::Config, None)?,
        )?;
        // Missing socket triggers reload.
        assert!(host.reload_if_owo_ui_offline_with_socket(Some(&missing_sock))?);

        // Protocol request against missing socket sets last_owo_ui_offline = true.
        let req = Request::builder()
            .uri("owo-ui://config/")
            .body(Vec::new())?;
        let resp =
            handle_owo_ui_protocol_request(&req, Some(&missing_sock), false, &host.protocol_state);
        assert_eq!(resp.status().as_u16(), 200);
        assert!(host.protocol_state.was_last_owo_ui_offline());
        assert!(host.reload_if_owo_ui_offline_with_socket(None)?);

        // Built-in owo-mux:// surface is not an owo-ui:// surface, so never reloads via this hook.
        host.show_built_in_webview_session(SessionId::new(22), MuxBuiltInSurface::Kanban)?;
        assert!(!host.reload_if_owo_ui_offline_with_socket(Some(&missing_sock))?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn owo_ui_protocol_attaches_to_warm_socket_with_zero_spawns_and_falls_back_only_on_unavailable()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::os::unix::net::UnixListener;
        use std::path::Path;
        use std::thread;

        use super::handle_owo_ui_protocol_request_with_spawner;

        fn spawn_single_http_listener(
            sock_path: &Path,
            body: &'static str,
        ) -> Result<thread::JoinHandle<()>, Box<dyn std::error::Error>> {
            let listener = UnixListener::bind(sock_path)?;
            fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(thread::spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while std::time::Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut buf = [0u8; 1024];
                            let _ = stream.read(&mut buf);
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            return;
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(_) => return,
                    }
                }
            }))
        }

        let dir = TempDir::new("warm-ui")?;
        fs::set_permissions(&dir.path, fs::Permissions::from_mode(0o700))?;
        let state = CenterWebViewProtocolState::new(ThemeColors::from_preset(ThemePreset::Nord));

        // 1. Warm 0600 ui.sock listener: attaches directly with 0 subprocess spawns.
        let warm_sock = dir.path.join("warm-ui.sock");
        let warm_server = spawn_single_http_listener(&warm_sock, "<h1>Warm owod ui.sock</h1>")?;
        let spawns = AtomicUsize::new(0);
        let req = Request::builder()
            .uri("owo-ui://config/")
            .body(Vec::new())?;
        let resp = handle_owo_ui_protocol_request_with_spawner(
            &req,
            Some(&warm_sock),
            true,
            &state,
            |_, _| {
                spawns.fetch_add(1, Ordering::SeqCst);
                true
            },
        );
        let _ = warm_server.join();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.body().as_ref(), b"<h1>Warm owod ui.sock</h1>");
        assert_eq!(spawns.load(Ordering::SeqCst), 0);
        assert!(!state.was_last_owo_ui_offline());

        // 2. Missing ui.sock (ENOENT): falls back to lazy spawner once and succeeds on retry.
        let cold_sock = dir.path.join("cold-ui.sock");
        let cold_spawns = AtomicUsize::new(0);
        let mut cold_server: Option<thread::JoinHandle<()>> = None;
        let cold_resp = handle_owo_ui_protocol_request_with_spawner(
            &req,
            Some(&cold_sock),
            true,
            &state,
            |path, _| {
                cold_spawns.fetch_add(1, Ordering::SeqCst);
                if let Ok(handle) = spawn_single_http_listener(path, "<h1>Lazy Fallback</h1>") {
                    cold_server = Some(handle);
                    true
                } else {
                    false
                }
            },
        );
        if let Some(handle) = cold_server {
            let _ = handle.join();
        }
        assert_eq!(cold_spawns.load(Ordering::SeqCst), 1);
        assert_eq!(cold_resp.status().as_u16(), 200);
        assert_eq!(cold_resp.body().as_ref(), b"<h1>Lazy Fallback</h1>");

        // 3. Security error (0644 mode): fails closed and NEVER invokes lazy spawner.
        let bad_mode_sock = dir.path.join("bad-mode.sock");
        let _bad_listener = UnixListener::bind(&bad_mode_sock)?;
        fs::set_permissions(&bad_mode_sock, fs::Permissions::from_mode(0o644))?;
        let sec_spawns = AtomicUsize::new(0);
        let sec_resp = handle_owo_ui_protocol_request_with_spawner(
            &req,
            Some(&bad_mode_sock),
            true,
            &state,
            |_, _| {
                sec_spawns.fetch_add(1, Ordering::SeqCst);
                true
            },
        );
        assert_eq!(sec_spawns.load(Ordering::SeqCst), 0);
        assert!(state.was_last_owo_ui_offline());
        let sec_body = std::str::from_utf8(sec_resp.body())?;
        assert!(sec_body.contains("OwO Control is offline"));

        // 4. Security error (symlink): fails closed and NEVER invokes lazy spawner.
        let sym_sock = dir.path.join("sym-ui.sock");
        symlink(&warm_sock, &sym_sock)?;
        let sym_spawns = AtomicUsize::new(0);
        let _sym_resp = handle_owo_ui_protocol_request_with_spawner(
            &req,
            Some(&sym_sock),
            true,
            &state,
            |_, _| {
                sym_spawns.fetch_add(1, Ordering::SeqCst);
                true
            },
        );
        assert_eq!(sym_spawns.load(Ordering::SeqCst), 0);
        assert!(state.was_last_owo_ui_offline());
        Ok(())
    }

    #[test]
    fn webview_header_background_and_live_theme_sync_script_match_contract() {
        assert_eq!(
            CENTER_STAGE_HEADER_HEIGHT_PX,
            crate::theme::PANEL_HEADER_HEIGHT_PX
        );

        let dark = ThemeColors::from_preset(owo_mux_core::ThemePreset::OwoBrass);
        assert_eq!(webview_background_rgba(dark), (0x10, 0x11, 0x13, 0xFF));
        let light = ThemeColors::from_preset(owo_mux_core::ThemePreset::SlateLight);
        assert_eq!(webview_background_rgba(light), (0xF8, 0xFA, 0xFC, 0xFF));

        let dark_js = build_live_theme_sync_script(dark);
        assert!(dark_js.contains("--owo-bg-window"));
        assert!(dark_js.contains("#101113"));
        assert!(dark_js.contains("--owo-accent-primary"));
        assert!(dark_js.contains("#C8A86B"));
        assert!(dark_js.contains("--owo-accent-ink"));
        assert!(dark_js.contains("owo:theme-change"));
        assert!(dark_js.contains("color-scheme"));

        let mut host = CenterStageWebViewHost::new(dark, true);
        assert_eq!(host.protocol_state.current_theme(), dark);
        host.set_theme(light);
        assert_eq!(host.protocol_state.current_theme(), light);
    }
}
