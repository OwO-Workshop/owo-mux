//! Generic Center Stage native macOS `WKWebView` host (`#298`) rendering allowlisted
//! `owo-ui://<surface>/` surfaces over `0600` `AF_UNIX` and scoped local HTML artifacts
//! via `owo-artifact://local/<path>` — zero TCP ports, zero external network requests.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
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
    BuiltInWebViewMessage, CenterStageView, CoreError, JsonValue, MuxBuiltInSurface,
    OWO_ARTIFACT_SCHEME, OWO_MUX_BUILT_IN_CSP, OWO_MUX_SCHEME, OWO_UI_SCHEME, OWO_UI_STRICT_CSP,
    OpenCenterTabList, OwOUiSurface, OwOUiWebViewTarget, SessionId, SidebarMenuTarget, ThemeColors,
    WebViewBounds, build_owo_artifact_uri, default_owo_ui_socket_path,
    encode_built_in_webview_update_script, expand_tilde_path, fetch_owo_ui_unix_socket,
    is_html_artifact_file, is_owo_ui_socket_unavailable_error, parse_json,
    parse_owo_artifact_request_path, parse_owo_mux_request_surface, parse_owo_ui_request_target,
    render_built_in_surface_html, render_owo_ui_offline_fallback_html, resolve_owo_cli_binary,
    resolve_scoped_artifact_file, validate_owo_ui_route_path,
};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::http::{Request, Response, StatusCode, header};
use wry::{Rect, WebView, WebViewBuilder};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{
    render_close_icon, render_document_page_vector_icon, render_link_icon, render_pop_out_icon,
    render_refresh_icon, render_session_app_icon, render_session_browser_icon,
    render_session_terminal_icon, simple_upward_tooltip_builder,
};

/// Fixed logical height in pixels of the Row 2 Col 2 Active Session sub-bar (`40px`, mirrored across all 3 columns).
pub(crate) const CENTER_STAGE_HEADER_HEIGHT_PX: f32 = crate::theme::ROW2_SUB_BAR_HEIGHT_PX;

/// Collapsed `0×0` bounds applied when hiding the pooled `WKWebView` so AppKit/`CoreDrag` cannot
/// hit-test the hidden child subview over Center Stage terminals.
const COLLAPSED_WEBVIEW_BOUNDS: WebViewBounds = WebViewBounds {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

fn webview_bounds_to_rect(bounds: WebViewBounds) -> Rect {
    Rect {
        position: LogicalPosition::new(bounds.x, bounds.y).into(),
        size: LogicalSize::new(bounds.width, bounds.height).into(),
    }
}

/// Canonical Figma Page 17.2 session-type icon rendered at the start of the Row 2 Col 2 sub-bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CenterSubBarIcon {
    Terminal,
    Browser,
    App,
    Artifact,
}

/// Resolved Row 2 Col 2 sub-bar title, subtitle, and WebView action visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CenterSubBarSpec {
    /// Session-type icon rendered before `title`.
    pub(crate) icon: CenterSubBarIcon,
    /// Primary label rendered after the session-type icon.
    pub(crate) title: String,
    /// Optional muted secondary label (local artifact path or navigated URL when a custom title is set).
    pub(crate) subtitle: Option<String>,
    /// URI or path shown inside the sim-mode / error placeholder card.
    pub(crate) placeholder_subtitle: String,
    /// Whether the right-side WebView action trio (`↗ ↻ ×`) renders (`false` for native PTY terminals).
    pub(crate) show_webview_actions: bool,
    /// Whether the `↗` (Pop Out) button renders alongside `↻` and `×`.
    pub(crate) show_pop_out: bool,
    /// Whether the active surface is a local HTML artifact tab.
    pub(crate) is_artifact: bool,
}

/// Returns `true` when the Row 2 Col 2 sub-bar should render WebView actions (`↗ ↻ ×`).
///
/// Native PTY terminals always return `false` (empty right action slot per `ui-grid-and-chrome.md` §3).
pub(crate) const fn center_sub_bar_shows_webview_actions(
    view: &CenterStageView,
    has_browser_url: bool,
) -> bool {
    !matches!(view, CenterStageView::Terminal) || has_browser_url
}

/// Resolved external-browser pop-out target for the active Center Stage surface (`#783`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CenterStagePopOutAction {
    /// Open a validated local HTML artifact file in the external system browser.
    Artifact(PathBuf),
    /// Launch `owo ui <surface>[/<path>] --browser` via the resolved trusted `owo` CLI.
    OwoUi(OwOUiWebViewTarget),
    /// Open an `http://` or `https://` URL directly in the external system browser.
    ExternalUrl(String),
    /// Active surface has no external browser target (e.g. PTY terminal, `owo-mux://` built-in, or `about:blank`).
    None,
}

/// Parses an `owo-ui://` URI (`owo-ui://<surface>/`, `owo-ui://<surface>/#/<path>`, or
/// `owo-ui://local/<surface>[/<path>]`) into a validated [`OwOUiWebViewTarget`] for external pop-out.
pub(crate) fn parse_owo_ui_browser_pop_out_uri(uri: &str) -> Result<OwOUiWebViewTarget, CoreError> {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(CoreError::InvalidConfig {
            key: "owo_ui.uri".into(),
            message: "owo-ui URI is empty or contains forbidden characters".into(),
        });
    }
    let prefix = format!("{OWO_UI_SCHEME}://");
    let Some(head) = trimmed.get(..prefix.len()) else {
        return Err(CoreError::InvalidConfig {
            key: "owo_ui.uri".into(),
            message: "URI must use the owo-ui:// scheme".into(),
        });
    };
    if !head.eq_ignore_ascii_case(&prefix) {
        return Err(CoreError::InvalidConfig {
            key: "owo_ui.uri".into(),
            message: "URI must use the owo-ui:// scheme".into(),
        });
    }

    let (without_fragment, fragment) = match trimmed.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (trimmed, None),
    };
    let after_scheme = &without_fragment[prefix.len()..];
    if let Some(local_rest) = after_scheme
        .strip_prefix("local/")
        .or_else(|| after_scheme.strip_prefix("LOCAL/"))
    {
        let local_path = local_rest.split('?').next().unwrap_or(local_rest);
        let mut parts = local_path.splitn(2, '/');
        let raw_surface = parts.next().unwrap_or_default();
        if raw_surface.is_empty() || raw_surface.starts_with('-') {
            return Err(CoreError::InvalidConfig {
                key: "surface".into(),
                message: format!("invalid owo-ui surface `{raw_surface}`"),
            });
        }
        let surface = OwOUiSurface::parse(raw_surface).ok_or_else(|| CoreError::InvalidConfig {
            key: "surface".into(),
            message: format!("unknown owo-ui surface `{raw_surface}`"),
        })?;
        let raw_route = parts
            .next()
            .map(|rest| rest.trim_matches('/'))
            .filter(|rest| !rest.is_empty())
            .or_else(|| {
                fragment
                    .map(|frag| frag.trim_start_matches('/'))
                    .filter(|frag| !frag.is_empty())
            });
        return OwOUiWebViewTarget::new(surface, raw_route);
    }

    let (surface, route) = parse_owo_ui_request_target(without_fragment)?;
    let path_without_query = route.split('?').next().unwrap_or(&route);
    let path_suffix = path_without_query
        .strip_prefix(&format!("/{}", surface.as_str()))
        .unwrap_or("")
        .trim_matches('/');
    let raw_route = if !path_suffix.is_empty() {
        Some(path_suffix)
    } else {
        fragment
            .map(|frag| frag.trim_start_matches('/'))
            .filter(|frag| !frag.is_empty())
    };
    OwOUiWebViewTarget::new(surface, raw_route)
}

/// Builds safe argv `["ui", "<surface>[/<path>]", "--browser"]` for spawning the `owo` CLI without a shell.
pub(crate) fn build_owo_ui_browser_pop_out_args(
    target: &OwOUiWebViewTarget,
) -> Result<Vec<String>, CoreError> {
    let surface_slug = target.surface.as_str();
    let surface_arg = match target.path.as_deref() {
        Some(raw_path) => {
            let validated_path = validate_owo_ui_route_path(raw_path)?;
            format!("{surface_slug}/{validated_path}")
        }
        None => surface_slug.to_string(),
    };
    if surface_arg.starts_with('-')
        || surface_arg
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(CoreError::InvalidConfig {
            key: "surface".into(),
            message: format!("unsafe owo ui target `{surface_arg}`"),
        });
    }
    Ok(vec!["ui".into(), surface_arg, "--browser".into()])
}

/// Resolves the external-browser pop-out action for the active Center Stage view and optional browser URL.
pub(crate) fn resolve_center_stage_pop_out_action(
    view: &CenterStageView,
    active_browser_url: Option<&str>,
) -> CenterStagePopOutAction {
    match view {
        CenterStageView::Artifact { path, .. } => CenterStagePopOutAction::Artifact(path.clone()),
        CenterStageView::WebViewSession { target, .. } => {
            CenterStagePopOutAction::OwoUi(target.clone())
        }
        CenterStageView::BuiltInWebViewSession { .. } => CenterStagePopOutAction::None,
        CenterStageView::Terminal => {
            let Some(raw_url) = active_browser_url.map(str::trim).filter(|u| !u.is_empty()) else {
                return CenterStagePopOutAction::None;
            };
            let lower = raw_url.to_ascii_lowercase();
            if (lower.starts_with("http://") && raw_url.len() > "http://".len())
                || (lower.starts_with("https://") && raw_url.len() > "https://".len())
            {
                return CenterStagePopOutAction::ExternalUrl(raw_url.to_string());
            }
            if lower.starts_with(&format!("{OWO_UI_SCHEME}://"))
                && let Ok(target) = parse_owo_ui_browser_pop_out_uri(raw_url)
            {
                return CenterStagePopOutAction::OwoUi(target);
            }
            CenterStagePopOutAction::None
        }
    }
}

/// Spawns `owo ui <surface>[/<path>] --browser` detached from a resolved trusted `owo` binary (no shell).
pub(crate) fn spawn_owo_ui_in_external_browser(
    owo_bin: &Path,
    target: &OwOUiWebViewTarget,
) -> Result<(), String> {
    let args = build_owo_ui_browser_pop_out_args(target).map_err(|err| err.to_string())?;
    Command::new(owo_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("failed to launch `{}`: {err}", owo_bin.display()))
}

/// Resolves the Row 2 Col 2 sub-bar display metadata and action visibility for the active Center Stage state.
pub(crate) fn resolve_center_sub_bar_spec(
    view: &CenterStageView,
    browser_url_title: Option<&(String, String)>,
) -> CenterSubBarSpec {
    if matches!(view, CenterStageView::Terminal)
        && let Some((url, raw_title)) = browser_url_title
    {
        let trimmed_title = raw_title.trim();
        let title = if trimmed_title.is_empty() {
            url.clone()
        } else {
            trimmed_title.to_string()
        };
        let subtitle = (title != *url).then(|| url.clone());
        let show_pop_out = !matches!(
            resolve_center_stage_pop_out_action(view, Some(url)),
            CenterStagePopOutAction::None
        );
        return CenterSubBarSpec {
            icon: CenterSubBarIcon::Browser,
            title,
            subtitle,
            placeholder_subtitle: url.clone(),
            show_webview_actions: true,
            show_pop_out,
            is_artifact: false,
        };
    }

    let (icon, placeholder_subtitle) = match view {
        CenterStageView::Terminal => (CenterSubBarIcon::Terminal, String::new()),
        CenterStageView::WebViewSession { target, .. } => (CenterSubBarIcon::App, target.uri()),
        CenterStageView::BuiltInWebViewSession { surface, .. } => {
            (CenterSubBarIcon::App, surface.uri())
        }
        CenterStageView::Artifact { path, .. } => {
            (CenterSubBarIcon::Artifact, path.display().to_string())
        }
    };
    let is_artifact = view.artifact_path().is_some();
    let show_webview_actions = center_sub_bar_shows_webview_actions(view, false);
    let show_pop_out = !matches!(
        resolve_center_stage_pop_out_action(view, None),
        CenterStagePopOutAction::None
    );
    CenterSubBarSpec {
        icon,
        title: view.title(),
        subtitle: is_artifact.then(|| placeholder_subtitle.clone()),
        placeholder_subtitle,
        show_webview_actions,
        show_pop_out,
        is_artifact,
    }
}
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
/// Maximum number of buffered `console.*` or network log entries retained per Browser host (`PROG-051`).
const MAX_BROWSER_LOG_ENTRIES: usize = 512;
/// Maximum character length of one captured console message before truncation (`PROG-051`).
const MAX_BROWSER_CONSOLE_MSG_CHARS: usize = 4_096;
/// Default character cap returned by `browser.dom_snapshot` when `max_chars` is omitted.
const DEFAULT_DOM_SNAPSHOT_MAX_CHARS: usize = 32_768;
/// Native `WKUserScript` injected at document start to bridge `console.*`, `fetch`/`XHR`, and async `browser.eval_js` over `WKScriptMessageHandler`.
const BROWSER_BRIDGE_INIT_SCRIPT: &str = r#"(function(){
if(window.__owoBrowserBridgeInstalled){return;}
window.__owoBrowserBridgeInstalled=true;
function post(obj){try{if(window.ipc&&window.ipc.postMessage){window.ipc.postMessage(JSON.stringify(obj));}}catch(_e){}}
function safeStr(v){try{if(typeof v==='string')return v;if(v instanceof Error)return v.stack||v.message||String(v);return JSON.stringify(v);}catch(_e){try{return String(v);}catch(_e2){return '[unserializable]';}}}
window.__owoBrowserReply=function(id,ok,value,error){
  var out={__owoBrowserBridge:'eval_result',id:id,ok:!!ok};
  if(ok){
    try{out.value=(value===undefined?null:JSON.parse(JSON.stringify(value)));}
    catch(_e){out.value=safeStr(value);}
  }else{
    out.error=safeStr(error);
  }
  post(out);
};
['log','info','warn','error','debug'].forEach(function(level){
  var orig=console[level];
  if(typeof orig!=='function')return;
  console[level]=function(){
    try{
      var parts=[];
      for(var i=0;i<arguments.length;i++){parts.push(safeStr(arguments[i]));}
      post({__owoBrowserBridge:'console',level:level,message:parts.join(' '),ts:Date.now()});
    }catch(_e){}
    return orig.apply(console,arguments);
  };
});
window.addEventListener('error',function(ev){
  post({__owoBrowserBridge:'console',level:'error',message:String(ev&&ev.message||'Script error'),ts:Date.now()});
});
window.addEventListener('unhandledrejection',function(ev){
  post({__owoBrowserBridge:'console',level:'error',message:'Unhandled rejection: '+safeStr(ev&&ev.reason),ts:Date.now()});
});
if(typeof window.fetch==='function'){
  var origFetch=window.fetch.bind(window);
  window.fetch=function(input,init){
    var started=Date.now();
    var method=(init&&init.method)?String(init.method).toUpperCase():'GET';
    var url=(typeof input==='string')?input:(input&&input.url?String(input.url):'');
    return origFetch(input,init).then(function(resp){
      post({__owoBrowserBridge:'network',method:method,url:url,status:resp.status,ok:!!resp.ok,duration_ms:Date.now()-started,ts:started});
      return resp;
    },function(err){
      post({__owoBrowserBridge:'network',method:method,url:url,status:0,ok:false,error:safeStr(err),duration_ms:Date.now()-started,ts:started});
      throw err;
    });
  };
}
if(typeof XMLHttpRequest==='function'){
  var origOpen=XMLHttpRequest.prototype.open;
  var origSend=XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open=function(method,url){
    this.__owoNetMethod=String(method||'GET').toUpperCase();
    this.__owoNetUrl=String(url||'');
    return origOpen.apply(this,arguments);
  };
  XMLHttpRequest.prototype.send=function(){
    var self=this;
    var started=Date.now();
    this.addEventListener('loadend',function(){
      post({__owoBrowserBridge:'network',method:self.__owoNetMethod||'GET',url:self.__owoNetUrl||'',status:self.status||0,ok:self.status>=200&&self.status<400,duration_ms:Date.now()-started,ts:started});
    });
    return origSend.apply(this,arguments);
  };
}
})();"#;

/// Buffered console log entry captured from the live `WKWebView` via `WKUserScript`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BrowserConsoleEntry {
    level: String,
    message: String,
    timestamp_ms: i64,
}

impl BrowserConsoleEntry {
    fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        obj.insert("level".into(), JsonValue::String(self.level.clone()));
        obj.insert("message".into(), JsonValue::String(self.message.clone()));
        obj.insert("timestamp_ms".into(), JsonValue::Integer(self.timestamp_ms));
        JsonValue::Object(obj)
    }
}

/// Buffered `fetch`/`XMLHttpRequest` network entry captured from the live `WKWebView`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BrowserNetworkEntry {
    method: String,
    url: String,
    status: i64,
    ok: bool,
    duration_ms: i64,
    timestamp_ms: i64,
    error: Option<String>,
}

impl BrowserNetworkEntry {
    fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        obj.insert("method".into(), JsonValue::String(self.method.clone()));
        obj.insert("url".into(), JsonValue::String(self.url.clone()));
        obj.insert("status".into(), JsonValue::Integer(self.status));
        obj.insert("ok".into(), JsonValue::Bool(self.ok));
        obj.insert("duration_ms".into(), JsonValue::Integer(self.duration_ms));
        obj.insert("timestamp_ms".into(), JsonValue::Integer(self.timestamp_ms));
        if let Some(err) = &self.error {
            obj.insert("error".into(), JsonValue::String(err.clone()));
        }
        JsonValue::Object(obj)
    }
}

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
    /// True only while the active Browser session explicitly navigated to an `http://`, `https://`, or `about:blank` URL.
    allow_http_navigation: AtomicBool,
    /// Bounded FIFO queue of validated JS -> Rust IPC messages received from built-in `owo-mux://` pages.
    ipc_queue: Mutex<VecDeque<BuiltInWebViewMessage>>,
    /// Optional wakeup callback signaling the GPUI shell to drain `ipc_queue`.
    ipc_wakeup: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Bounded ring buffer of `console.*` and uncaught error entries from the active Browser `WKWebView`.
    console_logs: Mutex<VecDeque<BrowserConsoleEntry>>,
    /// Bounded ring buffer of `fetch`/`XHR` entries from the active Browser `WKWebView`.
    network_logs: Mutex<VecDeque<BrowserNetworkEntry>>,
    /// Monotonic request ID generator correlating async `browser.eval_js` calls with `WKScriptMessageHandler` replies.
    next_eval_id: AtomicU64,
    /// In-flight `browser.eval_js` reply channels keyed by request ID.
    pending_evals: Mutex<HashMap<u64, mpsc::SyncSender<Result<JsonValue, String>>>>,
}

impl CenterWebViewProtocolState {
    fn new(theme: ThemeColors) -> Self {
        Self {
            theme: RwLock::new(theme),
            artifact_root: RwLock::new(None),
            last_spawn_attempt: Mutex::new(None),
            last_owo_ui_offline: AtomicBool::new(false),
            allow_http_navigation: AtomicBool::new(false),
            ipc_queue: Mutex::new(VecDeque::new()),
            ipc_wakeup: Mutex::new(None),
            console_logs: Mutex::new(VecDeque::new()),
            network_logs: Mutex::new(VecDeque::new()),
            next_eval_id: AtomicU64::new(1),
            pending_evals: Mutex::new(HashMap::new()),
        }
    }

    fn allows_http_navigation(&self) -> bool {
        self.allow_http_navigation.load(Ordering::Acquire)
    }

    fn set_allow_http_navigation(&self, allowed: bool) {
        self.allow_http_navigation.store(allowed, Ordering::Release);
    }

    fn try_handle_browser_bridge_ipc(&self, raw: &str) -> bool {
        let Ok(JsonValue::Object(map)) = parse_json(raw) else {
            return false;
        };
        let Some(kind) = map.get("__owoBrowserBridge").and_then(JsonValue::as_str) else {
            return false;
        };
        match kind {
            "console" => {
                let level = map
                    .get("level")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("log")
                    .to_ascii_lowercase();
                let raw_msg = map
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                let message: String = raw_msg.chars().take(MAX_BROWSER_CONSOLE_MSG_CHARS).collect();
                let timestamp_ms = map.get("ts").and_then(JsonValue::as_i64).unwrap_or(0);
                let mut logs = match self.console_logs.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if logs.len() >= MAX_BROWSER_LOG_ENTRIES {
                    logs.pop_front();
                }
                logs.push_back(BrowserConsoleEntry {
                    level,
                    message,
                    timestamp_ms,
                });
                true
            }
            "network" => {
                let method = map
                    .get("method")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("GET")
                    .to_string();
                let url = map
                    .get("url")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(2_048)
                    .collect();
                let status = map.get("status").and_then(JsonValue::as_i64).unwrap_or(0);
                let ok = map.get("ok").and_then(JsonValue::as_bool).unwrap_or(false);
                let duration_ms = map
                    .get("duration_ms")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(0);
                let timestamp_ms = map.get("ts").and_then(JsonValue::as_i64).unwrap_or(0);
                let error = map
                    .get("error")
                    .and_then(JsonValue::as_str)
                    .map(|s| s.chars().take(512).collect());
                let mut logs = match self.network_logs.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if logs.len() >= MAX_BROWSER_LOG_ENTRIES {
                    logs.pop_front();
                }
                logs.push_back(BrowserNetworkEntry {
                    method,
                    url,
                    status,
                    ok,
                    duration_ms,
                    timestamp_ms,
                    error,
                });
                true
            }
            "eval_result" => {
                let Some(id) = map.get("id").and_then(JsonValue::as_u64) else {
                    return true;
                };
                let tx = {
                    let mut pending = match self.pending_evals.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    pending.remove(&id)
                };
                if let Some(tx) = tx {
                    let ok = map.get("ok").and_then(JsonValue::as_bool).unwrap_or(false);
                    let outcome = if ok {
                        Ok(map.get("value").cloned().unwrap_or(JsonValue::Null))
                    } else {
                        Err(map
                            .get("error")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("JavaScript evaluation failed")
                            .to_string())
                    };
                    let _ = tx.send(outcome);
                }
                true
            }
            _ => false,
        }
    }

    fn read_console_logs(&self, level: Option<&str>, clear: bool) -> Vec<JsonValue> {
        let mut logs = match self.console_logs.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let out: Vec<JsonValue> = logs
            .iter()
            .filter(|entry| level.is_none_or(|wanted| entry.level == wanted))
            .map(BrowserConsoleEntry::to_json)
            .collect();
        if clear {
            logs.clear();
        }
        out
    }

    fn read_network_logs(&self, clear: bool) -> Vec<JsonValue> {
        let mut logs = match self.network_logs.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let out: Vec<JsonValue> = logs.iter().map(BrowserNetworkEntry::to_json).collect();
        if clear {
            logs.clear();
        }
        out
    }

    fn clear_browser_logs(&self) {
        if let Ok(mut logs) = self.console_logs.lock() {
            logs.clear();
        }
        if let Ok(mut logs) = self.network_logs.lock() {
            logs.clear();
        }
    }

    fn register_eval_request(&self) -> (u64, mpsc::Receiver<Result<JsonValue, String>>) {
        let id = self.next_eval_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut pending = match self.pending_evals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        pending.insert(id, tx);
        (id, rx)
    }

    fn cancel_eval_request(&self, id: u64) {
        let mut pending = match self.pending_evals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        pending.remove(&id);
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
#[cfg(test)]
pub(crate) fn is_allowed_center_webview_navigation(url: &str) -> bool {
    is_allowed_center_webview_navigation_with_http(url, false)
}

/// Navigation allowlist supporting `owo-ui://`, `owo-mux://`, `owo-artifact://`, plus `http://`/`https://`/`about:blank` when `allow_http` is enabled for a Browser session.
pub(crate) fn is_allowed_center_webview_navigation_with_http(url: &str, allow_http: bool) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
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
    if allow_http {
        let lower = trimmed.to_ascii_lowercase();
        if lower == "about:blank"
            || (lower.starts_with("http://") && trimmed.len() > "http://".len())
            || (lower.starts_with("https://") && trimmed.len() > "https://".len())
        {
            return true;
        }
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

/// Maximum number of warm native `WKWebView` instances retained in the Center Stage LRU pool.
pub(crate) const MAX_POOLED_WEBVIEWS: usize = 8;

/// Pool slot key identifying a warm native `WKWebView` in [`CenterStageWebViewHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum WebViewPoolKey {
    /// Dedicated warm `WKWebView` slot for a `WebViewSession` or `BuiltInWebViewSession`.
    Session(SessionId),
    /// Shared slot for ephemeral local HTML `Artifact` and arbitrary `Browser` (`http(s)://`) views.
    Ephemeral,
}

/// Outcome of activating a [`WebViewPoolKey`] in [`WebViewSlotPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotActivationOutcome {
    /// Slot already held a warm `WKWebView` at the exact same URI; no `load_url` was issued.
    WarmHit,
    /// Slot held a warm `WKWebView` at a different URI (or reload was forced); `load_url` was issued.
    Reloaded,
    /// Slot is not mounted yet and will be lazily created on the next `sync_bounds`.
    Cold,
}

/// Minimal native WebView operations required by [`WebViewSlotPool`], enabling deterministic
/// pure-Rust unit tests without spawning a real AppKit `WKWebView`.
trait PooledWebView {
    fn load_url(&self, uri: &str) -> Result<(), String>;
    fn reload(&self) -> Result<(), String>;
    fn set_bounds(&self, bounds: WebViewBounds) -> Result<(), String>;
    fn set_visible(&self, visible: bool) -> Result<(), String>;
    fn focus_parent(&self) -> Result<(), String>;
    fn set_background_color(&self, rgba: (u8, u8, u8, u8)) -> Result<(), String>;
    fn evaluate_script(&self, script: &str) -> Result<(), String>;
}

impl PooledWebView for WebView {
    fn load_url(&self, uri: &str) -> Result<(), String> {
        WebView::load_url(self, uri).map_err(|err| err.to_string())
    }

    fn reload(&self) -> Result<(), String> {
        WebView::reload(self).map_err(|err| err.to_string())
    }

    fn set_bounds(&self, bounds: WebViewBounds) -> Result<(), String> {
        WebView::set_bounds(self, webview_bounds_to_rect(bounds)).map_err(|err| err.to_string())
    }

    fn set_visible(&self, visible: bool) -> Result<(), String> {
        WebView::set_visible(self, visible).map_err(|err| err.to_string())
    }

    fn focus_parent(&self) -> Result<(), String> {
        WebView::focus_parent(self).map_err(|err| err.to_string())
    }

    fn set_background_color(&self, rgba: (u8, u8, u8, u8)) -> Result<(), String> {
        WebView::set_background_color(self, rgba).map_err(|err| err.to_string())
    }

    fn evaluate_script(&self, script: &str) -> Result<(), String> {
        WebView::evaluate_script(self, script).map_err(|err| err.to_string())
    }
}

/// Per-slot metadata tracked for each warm pooled `WKWebView`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WebViewSlotMeta {
    loaded_uri: String,
    last_used_seq: u64,
    synced_bounds: Option<WebViewBounds>,
    hidden: bool,
}

struct WebViewSlotEntry<W> {
    webview: W,
    meta: WebViewSlotMeta,
}

/// Bounded LRU pool of warm `WKWebView` instances keyed by [`WebViewPoolKey`].
struct WebViewSlotPool<W> {
    entries: HashMap<WebViewPoolKey, WebViewSlotEntry<W>>,
    capacity: usize,
    next_seq: u64,
}

impl<W> WebViewSlotPool<W> {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity: capacity.max(1),
            next_seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn contains(&self, key: WebViewPoolKey) -> bool {
        self.entries.contains_key(&key)
    }

    fn get(&self, key: WebViewPoolKey) -> Option<&W> {
        self.entries.get(&key).map(|entry| &entry.webview)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn meta(&self, key: WebViewPoolKey) -> Option<&WebViewSlotMeta> {
        self.entries.get(&key).map(|entry| &entry.meta)
    }
}

impl<W: PooledWebView> WebViewSlotPool<W> {
    /// Hides a single entry if currently visible, collapsing it to `0×0` so AppKit/`CoreDrag`
    /// cannot intercept Center Stage drops over terminals.
    fn hide_entry(
        entry: &mut WebViewSlotEntry<W>,
        restore_parent_focus: bool,
    ) -> Option<String> {
        if entry.meta.hidden {
            return None;
        }
        let mut last_error = None;
        match entry.webview.set_visible(false) {
            Ok(()) => {
                entry.meta.hidden = true;
                entry.meta.synced_bounds = None;
                if let Err(err) = entry.webview.set_bounds(COLLAPSED_WEBVIEW_BOUNDS) {
                    last_error = Some(format!(
                        "failed to collapse hidden center webview bounds: {err}"
                    ));
                }
                if restore_parent_focus && let Err(err) = entry.webview.focus_parent() {
                    last_error = Some(format!(
                        "failed to restore parent focus after hiding center webview: {err}"
                    ));
                }
            }
            Err(err) => {
                last_error = Some(format!("failed to toggle center webview visibility: {err}"));
            }
        }
        last_error
    }

    /// Hides every currently visible pooled entry except `keep_key`.
    fn hide_others(&mut self, keep_key: WebViewPoolKey) -> Option<String> {
        let mut last_error = None;
        for (&key, entry) in &mut self.entries {
            if key != keep_key
                && let Some(err) = Self::hide_entry(entry, false)
            {
                last_error = Some(err);
            }
        }
        last_error
    }

    /// Hides every currently visible pooled entry, optionally restoring parent focus once.
    fn hide_all(&mut self, restore_parent_focus: bool) -> Option<String> {
        let mut last_error = None;
        let mut focused_parent = false;
        for entry in self.entries.values_mut() {
            if !entry.meta.hidden {
                let want_focus = restore_parent_focus && !focused_parent;
                if let Some(err) = Self::hide_entry(entry, want_focus) {
                    last_error = Some(err);
                }
                if want_focus {
                    focused_parent = true;
                }
            }
        }
        last_error
    }

    /// Switches active attention to `key` for `uri`.
    ///
    /// Hides any other visible pooled WebView. On a warm hit with matching URI (and `!force_reload`),
    /// skips `load_url` entirely so DOM/scroll state is preserved with zero flicker.
    fn activate_slot(
        &mut self,
        key: WebViewPoolKey,
        uri: &str,
        force_reload: bool,
    ) -> Result<SlotActivationOutcome, String> {
        let _ = self.hide_others(key);
        let seq = self.next_seq();
        let Some(entry) = self.entries.get_mut(&key) else {
            return Ok(SlotActivationOutcome::Cold);
        };
        entry.meta.last_used_seq = seq;
        if !force_reload && entry.meta.loaded_uri == uri {
            return Ok(SlotActivationOutcome::WarmHit);
        }
        entry.webview.load_url(uri)?;
        entry.meta.loaded_uri = uri.to_string();
        Ok(SlotActivationOutcome::Reloaded)
    }

    /// Inserts a newly mounted `webview` into `key`, evicting the least-recently-used non-active
    /// entry first if the pool is at capacity.
    fn insert_mounted(
        &mut self,
        key: WebViewPoolKey,
        webview: W,
        loaded_uri: String,
        bounds: WebViewBounds,
    ) -> Option<WebViewPoolKey> {
        let mut evicted = None;
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(victim_key) = self
                .entries
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, entry)| entry.meta.last_used_seq)
                .map(|(k, _)| *k)
        {
            self.entries.remove(&victim_key);
            evicted = Some(victim_key);
        }
        let seq = self.next_seq();
        self.entries.insert(
            key,
            WebViewSlotEntry {
                webview,
                meta: WebViewSlotMeta {
                    loaded_uri,
                    last_used_seq: seq,
                    synced_bounds: Some(bounds),
                    hidden: false,
                },
            },
        );
        evicted
    }

    /// Syncs logical bounds and visibility for `active_key`, hiding all other pooled entries.
    fn sync_active_bounds(
        &mut self,
        active_key: Option<WebViewPoolKey>,
        should_show: bool,
        bounds: WebViewBounds,
    ) -> Result<(), String> {
        if !should_show || bounds.width == 0 || bounds.height == 0 {
            if let Some(err) = self.hide_all(true) {
                return Err(err);
            }
            return Ok(());
        }
        let Some(key) = active_key else {
            if let Some(err) = self.hide_all(true) {
                return Err(err);
            }
            return Ok(());
        };
        let _ = self.hide_others(key);
        let seq = self.next_seq();
        let Some(entry) = self.entries.get_mut(&key) else {
            return Ok(());
        };
        entry.meta.last_used_seq = seq;
        if entry.meta.synced_bounds != Some(bounds) {
            entry
                .webview
                .set_bounds(bounds)
                .map_err(|err| format!("failed to position center webview: {err}"))?;
            entry.meta.synced_bounds = Some(bounds);
        }
        if entry.meta.hidden {
            entry
                .webview
                .set_visible(true)
                .map_err(|err| format!("failed to toggle center webview visibility: {err}"))?;
            entry.meta.hidden = false;
        }
        Ok(())
    }

    /// Explicitly reloads the mounted entry at `key`, if present.
    fn reload_slot(&mut self, key: WebViewPoolKey, uri: Option<&str>) -> Result<bool, String> {
        let Some(entry) = self.entries.get_mut(&key) else {
            return Ok(false);
        };
        if let Some(target_uri) = uri {
            entry.webview.load_url(target_uri)?;
            entry.meta.loaded_uri = target_uri.to_string();
        } else {
            entry.webview.reload()?;
        }
        Ok(true)
    }

    /// Evicts and drops the pooled WebView for `key`, restoring parent focus if it was visible.
    fn evict(&mut self, key: WebViewPoolKey, restore_parent_focus: bool) -> bool {
        let Some(entry) = self.entries.remove(&key) else {
            return false;
        };
        if restore_parent_focus && !entry.meta.hidden {
            let _ = entry.webview.focus_parent();
        }
        true
    }

    /// Pushes background color and live CSS theme tokens across all warm pooled `WKWebView`s so
    /// switching to a background tab never flashes the previous theme.
    fn apply_theme_to_all(&self, theme: ThemeColors) {
        let rgba = webview_background_rgba(theme);
        let script = build_live_theme_sync_script(theme);
        for entry in self.entries.values() {
            if let Err(err) = entry.webview.set_background_color(rgba) {
                eprintln!("owo-mux failed to update center webview background color: {err}");
            }
            if (entry.meta.loaded_uri.starts_with("owo-ui://")
                || entry.meta.loaded_uri.starts_with("owo-mux://"))
                && let Err(err) = entry.webview.evaluate_script(&script)
            {
                eprintln!("owo-mux failed to push live theme tokens to center webview: {err}");
            }
        }
    }

    /// Drops every pooled `WKWebView`, restoring parent focus if any was visible.
    fn clear(&mut self) {
        for entry in self.entries.values() {
            if !entry.meta.hidden {
                let _ = entry.webview.focus_parent();
                break;
            }
        }
        self.entries.clear();
    }
}

/// Manages a bounded LRU pool of native macOS `WKWebView`s occupying the Center Stage pane when a non-Terminal view is active.
pub(crate) struct CenterStageWebViewHost {
    /// Active Center Stage view (`Terminal`, `WebViewSession`, `BuiltInWebViewSession`, or `Artifact`).
    active_view: CenterStageView,
    /// Ordered deduplicated list of currently open ephemeral artifact sidebar tabs.
    open_tabs: OpenCenterTabList,
    /// Bounded LRU pool of warm `wry::WebView`s keyed by session or ephemeral slot.
    pool: WebViewSlotPool<WebView>,
    /// Shared protocol handler state (active theme + authorized local artifact root + spawn cooldown).
    protocol_state: Arc<CenterWebViewProtocolState>,
    /// Active URI loaded or queued for loading into the active slot's `WKWebView`.
    active_uri: Option<String>,
    /// Last non-empty logical Center Stage viewport bounds reported by GPUI `sync_bounds`.
    last_viewport_bounds: Option<WebViewBounds>,
    /// True while any modal or center-overlapping popover occludes the native `WKWebView`.
    occluded: bool,
    /// True in headless `sim_mode` where GPUI chrome renders without spawning a real `WKWebView`.
    sim_mode: bool,
    /// Latest user-visible host error shown in the Center Stage chrome, if any.
    last_error: Option<String>,
    /// Per-slot last JSON state snapshot pushed to built-in `owo-mux://` surfaces (for dedup & tests).
    last_pushed_snapshots: HashMap<WebViewPoolKey, JsonValue>,
    /// Active arbitrary Browser `(url, title)` when navigated to `http://`, `https://`, or `about:blank`.
    browser_url_title: Option<(String, String)>,
    /// Unified Browser navigation history stack for `browser.back` / `browser.forward`.
    browser_history: Vec<String>,
    /// Current cursor index inside `browser_history`.
    browser_history_index: Option<usize>,
}

impl CenterStageWebViewHost {
    /// Creates an idle Center Stage host defaulted to `CenterStageView::Terminal` with zero WebKit allocation.
    pub(crate) fn new(theme: ThemeColors, sim_mode: bool) -> Self {
        Self {
            active_view: CenterStageView::Terminal,
            open_tabs: OpenCenterTabList::new(),
            pool: WebViewSlotPool::new(MAX_POOLED_WEBVIEWS),
            protocol_state: Arc::new(CenterWebViewProtocolState::new(theme)),
            active_uri: None,
            last_viewport_bounds: None,
            occluded: false,
            sim_mode,
            last_error: None,
            last_pushed_snapshots: HashMap::new(),
            browser_url_title: None,
            browser_history: Vec::new(),
            browser_history_index: None,
        }
    }

    /// Returns the pool slot key for the currently active non-Terminal view, or `None` for Terminal.
    pub(crate) fn active_pool_key(&self) -> Option<WebViewPoolKey> {
        if self.is_terminal() {
            return None;
        }
        match self.active_view.webview_session_id() {
            Some(session_id) => Some(WebViewPoolKey::Session(session_id)),
            None => Some(WebViewPoolKey::Ephemeral),
        }
    }

    fn active_webview(&self) -> Option<&WebView> {
        let key = self.active_pool_key()?;
        self.pool.get(key)
    }

    /// Registers a thread-safe wakeup callback triggered whenever JS posts a valid IPC message.
    pub(crate) fn set_ipc_wakeup(&mut self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        self.protocol_state.set_ipc_wakeup(wakeup);
    }

    /// Drains all validated JS -> Rust IPC messages queued from built-in `owo-mux://` views.
    pub(crate) fn drain_ipc_messages(&self) -> Vec<BuiltInWebViewMessage> {
        self.protocol_state.drain_ipc_messages()
    }

    /// Returns the last JSON snapshot pushed to the active built-in `owo-mux://` surface (for tests).
    #[cfg(test)]
    pub(crate) fn last_pushed_snapshot(&self) -> Option<&JsonValue> {
        let key = self.active_pool_key()?;
        self.last_pushed_snapshots.get(&key)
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
        self.active_view.is_terminal() && self.browser_url_title.is_none()
    }

    /// Returns the active Browser URL (`http(s)://`, `owo-ui://`, `owo-mux://`, or `owo-artifact://`), if any.
    pub(crate) fn active_browser_url(&self) -> Option<&str> {
        self.browser_url_title
            .as_ref()
            .map(|(url, _)| url.as_str())
            .or(self.active_uri.as_deref())
    }

    /// Returns the active arbitrary Browser `(url, title)` pair when an `http(s)://` / `about:blank` page is loaded.
    pub(crate) fn browser_url_title(&self) -> Option<&(String, String)> {
        self.browser_url_title.as_ref()
    }

    /// Returns the active arbitrary Browser title when an `http(s)://` / `about:blank` page is loaded.
    #[cfg(test)]
    pub(crate) fn active_browser_title(&self) -> Option<&str> {
        self.browser_url_title
            .as_ref()
            .map(|(_, title)| title.as_str())
    }

    /// Pushes `uri` onto the Browser history stack, truncating any forward entries.
    fn record_browser_history(&mut self, uri: String) {
        if let Some(idx) = self.browser_history_index {
            if self.browser_history.get(idx).is_some_and(|cur| cur == &uri) {
                return;
            }
            self.browser_history.truncate(idx + 1);
        }
        self.browser_history.push(uri);
        self.browser_history_index = Some(self.browser_history.len() - 1);
    }

    /// Navigates the unified Browser (`WKWebView`) to a validated `http(s)://`, `about:blank`, `owo-artifact://`, or local HTML/WASM path.
    pub(crate) fn browser_navigate(
        &mut self,
        url: String,
        title: Option<String>,
    ) -> Result<JsonValue, CoreError> {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.starts_with('/') || trimmed.starts_with("~/") {
            let expanded = expand_tilde_path(trimmed)
                .map_err(|err| CoreError::backend("browser.navigate", err.to_string()))?;
            let html_path = if expanded.is_dir() {
                expanded.join("index.html")
            } else {
                expanded
            };
            let display_title = title.unwrap_or_else(|| {
                html_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Artifact")
                    .to_string()
            });
            self.browser_url_title = None;
            self.protocol_state.set_allow_http_navigation(false);
            self.protocol_state.clear_browser_logs();
            self.open_local_artifact(html_path, display_title.clone())?;
            let effective_uri = self.active_uri.clone().unwrap_or_else(|| url.clone());
            self.record_browser_history(effective_uri.clone());
            let mut out = BTreeMap::new();
            out.insert("ok".into(), JsonValue::Bool(true));
            out.insert("url".into(), JsonValue::String(effective_uri));
            out.insert("title".into(), JsonValue::String(display_title));
            out.insert(
                "can_go_back".into(),
                JsonValue::Bool(self.browser_history_index.is_some_and(|i| i > 0)),
            );
            out.insert("can_go_forward".into(), JsonValue::Bool(false));
            return Ok(JsonValue::Object(out));
        }

        if lower == "about:blank" || lower.starts_with("http://") || lower.starts_with("https://") {
            let display_title = title.unwrap_or_else(|| trimmed.to_string());
            self.protocol_state.set_artifact_root(None);
            self.protocol_state.clear_ipc_queue();
            self.protocol_state.clear_browser_logs();
            self.protocol_state.set_allow_http_navigation(true);
            self.active_view = CenterStageView::Terminal;
            self.browser_url_title = Some((trimmed.to_string(), display_title.clone()));
            self.active_uri = Some(trimmed.to_string());
            self.last_error = None;
            self.last_pushed_snapshots
                .remove(&WebViewPoolKey::Ephemeral);
            self.record_browser_history(trimmed.to_string());
            if let Err(err) = self
                .pool
                .activate_slot(WebViewPoolKey::Ephemeral, trimmed, true)
            {
                let msg = format!("failed to navigate browser to {trimmed}: {err}");
                self.last_error = Some(msg.clone());
                return Err(CoreError::backend("browser.navigate", msg));
            }
            self.apply_native_visibility();
            let mut out = BTreeMap::new();
            out.insert("ok".into(), JsonValue::Bool(true));
            out.insert("url".into(), JsonValue::String(trimmed.to_string()));
            out.insert("title".into(), JsonValue::String(display_title));
            out.insert(
                "can_go_back".into(),
                JsonValue::Bool(self.browser_history_index.is_some_and(|i| i > 0)),
            );
            out.insert("can_go_forward".into(), JsonValue::Bool(false));
            return Ok(JsonValue::Object(out));
        }

        Err(CoreError::backend(
            "browser.navigate",
            format!("unsupported browser target `{trimmed}`"),
        ))
    }

    /// Navigates backward in the Browser history stack (or calls `window.history.back()`).
    pub(crate) fn browser_back(&mut self) -> Result<JsonValue, CoreError> {
        let Some(idx) = self.browser_history_index.filter(|i| *i > 0) else {
            return Err(CoreError::backend(
                "browser.back",
                "cannot navigate back: no previous history entry",
            ));
        };
        let next_idx = idx - 1;
        let target_url = self.browser_history[next_idx].clone();
        self.browser_history_index = Some(next_idx);
        self.load_history_entry(&target_url)?;
        let mut out = BTreeMap::new();
        out.insert("ok".into(), JsonValue::Bool(true));
        out.insert("url".into(), JsonValue::String(target_url));
        out.insert("can_go_back".into(), JsonValue::Bool(next_idx > 0));
        out.insert("can_go_forward".into(), JsonValue::Bool(true));
        Ok(JsonValue::Object(out))
    }

    /// Navigates forward in the Browser history stack (or calls `window.history.forward()`).
    pub(crate) fn browser_forward(&mut self) -> Result<JsonValue, CoreError> {
        let Some(idx) = self
            .browser_history_index
            .filter(|i| *i + 1 < self.browser_history.len())
        else {
            return Err(CoreError::backend(
                "browser.forward",
                "cannot navigate forward: no next history entry",
            ));
        };
        let next_idx = idx + 1;
        let target_url = self.browser_history[next_idx].clone();
        self.browser_history_index = Some(next_idx);
        self.load_history_entry(&target_url)?;
        let mut out = BTreeMap::new();
        out.insert("ok".into(), JsonValue::Bool(true));
        out.insert("url".into(), JsonValue::String(target_url));
        out.insert("can_go_back".into(), JsonValue::Bool(true));
        out.insert(
            "can_go_forward".into(),
            JsonValue::Bool(next_idx + 1 < self.browser_history.len()),
        );
        Ok(JsonValue::Object(out))
    }

    fn load_history_entry(&mut self, uri: &str) -> Result<(), CoreError> {
        let lower = uri.to_ascii_lowercase();
        let is_http =
            lower == "about:blank" || lower.starts_with("http://") || lower.starts_with("https://");
        self.protocol_state.set_allow_http_navigation(is_http);
        self.active_uri = Some(uri.to_string());
        if is_http {
            self.browser_url_title = Some((uri.to_string(), uri.to_string()));
        }
        if let Some(key) = self.active_pool_key()
            && let Err(err) = self.pool.activate_slot(key, uri, true)
        {
            return Err(CoreError::backend(
                "browser.history",
                format!("failed to load history entry {uri}: {err}"),
            ));
        }
        self.apply_native_visibility();
        Ok(())
    }

    /// Returns buffered `console.*` entries captured from the live `WKWebView`.
    pub(crate) fn browser_console_logs(&self, level: Option<&str>, clear: bool) -> JsonValue {
        let entries = self.protocol_state.read_console_logs(level, clear);
        let mut out = BTreeMap::new();
        out.insert("ok".into(), JsonValue::Bool(true));
        out.insert("count".into(), JsonValue::Integer(entries.len() as i64));
        out.insert("entries".into(), JsonValue::Array(entries));
        JsonValue::Object(out)
    }

    /// Returns buffered `fetch`/`XHR` network entries captured from the live `WKWebView`.
    pub(crate) fn browser_network_log(&self, clear: bool) -> JsonValue {
        let entries = self.protocol_state.read_network_logs(clear);
        let mut out = BTreeMap::new();
        out.insert("ok".into(), JsonValue::Bool(true));
        out.insert("count".into(), JsonValue::Integer(entries.len() as i64));
        out.insert("entries".into(), JsonValue::Array(entries));
        JsonValue::Object(out)
    }

    /// Cancels an in-flight `browser.eval_js` request ID after timeout so its channel is released.
    pub(crate) fn cancel_eval_request(&self, id: u64) {
        self.protocol_state.cancel_eval_request(id);
    }

    /// Evaluates a JavaScript body asynchronously via `WKWebView.evaluate_script` + `WKScriptMessageHandler` reply channel.
    fn run_browser_script_async(
        &self,
        context: &'static str,
        js_body: &str,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        if self.is_terminal() {
            return Err(CoreError::backend(context, "no active browser session"));
        }
        let Some(webview) = self.active_webview() else {
            return Err(CoreError::backend(
                context,
                "browser WKWebView is not mounted yet",
            ));
        };
        let (req_id, rx) = self.protocol_state.register_eval_request();
        let wrapper = format!(
            "(function(){{var __id={req_id};try{{Promise.resolve((function(){{{js_body}}})()).then(function(v){{if(window.__owoBrowserReply){{window.__owoBrowserReply(__id,true,v,null);}}}},function(e){{if(window.__owoBrowserReply){{window.__owoBrowserReply(__id,false,null,e);}}}});}}catch(e){{if(window.__owoBrowserReply){{window.__owoBrowserReply(__id,false,null,e);}}}}}})();"
        );
        if let Err(err) = webview.evaluate_script(&wrapper) {
            self.protocol_state.cancel_eval_request(req_id);
            return Err(CoreError::backend(
                context,
                format!("evaluate_script failed: {err}"),
            ));
        }
        Ok((req_id, rx))
    }

    /// Evaluates a controlled JavaScript expression in the active Browser `WKWebView`.
    pub(crate) fn browser_eval_js_async(
        &self,
        expr: &str,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let encoded = JsonValue::String(expr.to_string()).to_json_string();
        let body = format!("return (0, eval)({encoded});");
        self.run_browser_script_async("browser.eval_js", &body)
    }

    /// Captures a structured DOM and visible text snapshot from the active Browser `WKWebView`.
    pub(crate) fn browser_dom_snapshot_async(
        &self,
        max_chars: Option<usize>,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let cap = max_chars.unwrap_or(DEFAULT_DOM_SNAPSHOT_MAX_CHARS);
        let body = format!(
            "var body=document.body;var text=body&&body.innerText?body.innerText:'';var html=document.documentElement?document.documentElement.outerHTML:'';return {{url:String(location.href||''),title:String(document.title||''),ready_state:String(document.readyState||''),text:text.slice(0,{cap}),html_len:html.length,truncated:text.length>{cap}}};"
        );
        self.run_browser_script_async("browser.dom_snapshot", &body)
    }

    /// Dispatches a DOM click by CSS selector or viewport `(x, y)` coordinates inside the active Browser `WKWebView`.
    pub(crate) fn browser_click_async(
        &self,
        selector: Option<&str>,
        x: Option<i64>,
        y: Option<i64>,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let body = if let Some(sel) = selector {
            let sel_json = JsonValue::String(sel.to_string()).to_json_string();
            format!(
                "var el=document.querySelector({sel_json});if(!el){{throw new Error('selector not found: '+{sel_json});}}if(typeof el.focus==='function')el.focus();el.click();return {{clicked:true,selector:{sel_json},tag:el.tagName||''}};"
            )
        } else {
            let cx = x.unwrap_or(0);
            let cy = y.unwrap_or(0);
            format!(
                "var el=document.elementFromPoint({cx},{cy});if(!el){{throw new Error('no element at ({cx},{cy})');}}var opts={{bubbles:true,cancelable:true,clientX:{cx},clientY:{cy}}};el.dispatchEvent(new MouseEvent('mousedown',opts));el.dispatchEvent(new MouseEvent('mouseup',opts));el.dispatchEvent(new MouseEvent('click',opts));if(typeof el.click==='function')el.click();return {{clicked:true,x:{cx},y:{cy},tag:el.tagName||''}};"
            )
        };
        self.run_browser_script_async("browser.click", &body)
    }

    /// Types text into the focused element or target CSS selector inside the active Browser `WKWebView`.
    pub(crate) fn browser_type_async(
        &self,
        text: &str,
        selector: Option<&str>,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let text_json = JsonValue::String(text.to_string()).to_json_string();
        let sel_setup = match selector {
            Some(sel) => {
                let sel_json = JsonValue::String(sel.to_string()).to_json_string();
                format!(
                    "var el=document.querySelector({sel_json});if(!el){{throw new Error('selector not found: '+{sel_json});}}if(typeof el.focus==='function')el.focus();"
                )
            }
            None => "var el=document.activeElement||document.body;".to_string(),
        };
        let body = format!(
            "{sel_setup}var txt={text_json};if(el&&('value' in el)){{el.value=String(el.value||'')+txt;el.dispatchEvent(new Event('input',{{bubbles:true}}));el.dispatchEvent(new Event('change',{{bubbles:true}}));}}else if(el&&el.isContentEditable){{el.textContent=String(el.textContent||'')+txt;el.dispatchEvent(new Event('input',{{bubbles:true}}));}}return {{typed_len:txt.length,tag:el&&el.tagName||''}};"
        );
        self.run_browser_script_async("browser.type", &body)
    }

    /// Dispatches a keyboard `keydown` + `keyup` sequence (with optional `duration_ms` hold) in the active Browser `WKWebView`.
    pub(crate) fn browser_key_async(
        &self,
        code: &str,
        duration_ms: Option<u64>,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let code_json = JsonValue::String(code.to_string()).to_json_string();
        let hold = duration_ms.unwrap_or(0);
        let body = format!(
            "var target=document.activeElement||document.body||window;var c={code_json};var init={{key:c,code:c,bubbles:true,cancelable:true}};target.dispatchEvent(new KeyboardEvent('keydown',init));if({hold}>0){{return new Promise(function(resolve){{setTimeout(function(){{target.dispatchEvent(new KeyboardEvent('keyup',init));resolve({{code:c,duration_ms:{hold}}});}},{hold});}});}}target.dispatchEvent(new KeyboardEvent('keyup',init));return {{code:c,duration_ms:0}};"
        );
        self.run_browser_script_async("browser.key", &body)
    }

    /// Scrolls the active Browser `WKWebView` window or targeted scrollable element.
    pub(crate) fn browser_scroll_async(
        &self,
        delta_x: i64,
        delta_y: i64,
        selector: Option<&str>,
    ) -> Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError> {
        let body = match selector {
            Some(sel) => {
                let sel_json = JsonValue::String(sel.to_string()).to_json_string();
                format!(
                    "var el=document.querySelector({sel_json});if(!el){{throw new Error('selector not found: '+{sel_json});}}el.scrollBy({delta_x},{delta_y});return {{scroll_x:el.scrollLeft||0,scroll_y:el.scrollTop||0}};"
                )
            }
            None => format!(
                "window.scrollBy({delta_x},{delta_y});return {{scroll_x:window.scrollX||0,scroll_y:window.scrollY||0}};"
            ),
        };
        self.run_browser_script_async("browser.scroll", &body)
    }

    /// Captures a live PNG screenshot of the active Browser `WKWebView` viewport via native `WKWebView.takeSnapshotWithConfiguration:`.
    #[cfg(target_os = "macos")]
    pub(crate) fn browser_screenshot_async(
        &self,
        output: Option<String>,
        on_done: Box<dyn FnOnce(Result<JsonValue, CoreError>) + 'static>,
    ) {
        use std::cell::RefCell;

        use block2::RcBlock;
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSImage;
        use objc2_foundation::NSError;
        use objc2_web_kit::WKSnapshotConfiguration;
        use wry::WebViewExtMacOS;

        if self.is_terminal() {
            on_done(Err(CoreError::backend(
                "browser.screenshot",
                "no active browser session",
            )));
            return;
        }
        let Some(webview) = self.active_webview() else {
            on_done(Err(CoreError::backend(
                "browser.screenshot",
                "browser WKWebView is not mounted yet",
            )));
            return;
        };
        let Some(mtm) = MainThreadMarker::new() else {
            on_done(Err(CoreError::backend(
                "browser.screenshot",
                "browser.screenshot must run on the AppKit main thread",
            )));
            return;
        };
        let output_path = match resolve_browser_screenshot_path(output.as_deref()) {
            Ok(path) => path,
            Err(err) => {
                on_done(Err(err));
                return;
            }
        };
        let wk_webview = webview.webview();
        let callback = RefCell::new(Some(on_done));
        let completion = RcBlock::new(move |image_ptr: *mut NSImage, error_ptr: *mut NSError| {
            let Some(finish) = callback.borrow_mut().take() else {
                return;
            };
            let result = if !error_ptr.is_null() {
                let err = unsafe { &*error_ptr };
                Err(CoreError::backend(
                    "browser.screenshot",
                    format!("WKWebView snapshot failed: {}", err.localizedDescription()),
                ))
            } else if image_ptr.is_null() {
                Err(CoreError::backend(
                    "browser.screenshot",
                    "WKWebView snapshot returned a null NSImage",
                ))
            } else {
                let ns_image = unsafe { &*image_ptr };
                write_ns_image_png(ns_image, &output_path)
            };
            finish(result);
        });
        unsafe {
            let config = WKSnapshotConfiguration::new(mtm);
            config.setAfterScreenUpdates(true);
            wk_webview.takeSnapshotWithConfiguration_completionHandler(Some(&config), &completion);
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn browser_screenshot_async(
        &self,
        _output: Option<String>,
        on_done: Box<dyn FnOnce(Result<JsonValue, CoreError>) + 'static>,
    ) {
        on_done(Err(CoreError::backend(
            "browser.screenshot",
            "native WKWebView screenshot capture is only supported on macOS",
        )));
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

    /// Updates the theme palette used for offline fallback HTML rendering and live-syncs every warm `owo-ui://`/`owo-mux://` `WKWebView` in the pool.
    pub(crate) fn set_theme(&mut self, theme: ThemeColors) {
        self.protocol_state.set_theme(theme);
        self.pool.apply_theme_to_all(theme);
    }

    /// Shows webview Session `session_id`'s `owo-ui://` page in Center Stage (no sidebar tab: the Session is its row).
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

    fn navigate_webview_session(
        &mut self,
        view: CenterStageView,
        uri: String,
        error_context: &'static str,
    ) -> Result<(), CoreError> {
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.clear_ipc_queue();
        self.protocol_state.set_allow_http_navigation(false);
        self.browser_url_title = None;
        self.active_view = view;
        self.active_uri = Some(uri.clone());
        self.record_browser_history(uri.clone());
        self.last_error = None;
        if let Some(key) = self.active_pool_key() {
            match self.pool.activate_slot(key, &uri, false) {
                Ok(SlotActivationOutcome::WarmHit) => {}
                Ok(SlotActivationOutcome::Reloaded | SlotActivationOutcome::Cold) => {
                    self.last_pushed_snapshots.remove(&key);
                }
                Err(err) => {
                    let msg = format!("failed to navigate center webview to {uri}: {err}");
                    self.last_error = Some(msg.clone());
                    return Err(CoreError::backend(error_context, msg));
                }
            }
        }
        self.apply_native_visibility();
        Ok(())
    }

    /// Evicts and drops the pooled `WKWebView` for closed Session `session_id`, if present.
    pub(crate) fn evict_session(&mut self, session_id: SessionId) -> bool {
        let key = WebViewPoolKey::Session(session_id);
        self.last_pushed_snapshots.remove(&key);
        let evicted = self.pool.evict(key, true);
        if self.active_view.webview_session_id() == Some(session_id) {
            self.active_view = CenterStageView::Terminal;
            self.active_uri = None;
        }
        evicted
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
        let Some(active_key) = self.active_pool_key() else {
            return Ok(false);
        };
        if !force && self.last_pushed_snapshots.get(&active_key) == Some(snapshot) {
            return Ok(false);
        }
        let script = encode_built_in_webview_update_script(snapshot);
        if !self.sim_mode
            && let Some(webview) = self.pool.get(active_key)
            && let Err(err) = webview.evaluate_script(&script)
        {
            let msg = format!("failed to push built-in webview state: {err}");
            self.last_error = Some(msg.clone());
            return Err(CoreError::backend("push built-in webview state", msg));
        }
        self.last_error = None;
        self.last_pushed_snapshots
            .insert(active_key, snapshot.clone());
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
        self.protocol_state.set_artifact_root(Some(root_dir));
        self.protocol_state.clear_ipc_queue();
        self.open_tabs.open(view.clone());
        self.active_view = view;
        self.active_uri = Some(uri.clone());
        self.last_error = None;
        self.last_pushed_snapshots
            .remove(&WebViewPoolKey::Ephemeral);
        if let Err(err) = self
            .pool
            .activate_slot(WebViewPoolKey::Ephemeral, &uri, true)
        {
            let msg = format!("failed to load artifact in center webview: {err}");
            self.last_error = Some(msg.clone());
            return Err(CoreError::backend("open center artifact", msg));
        }
        self.apply_native_visibility();
        Ok(())
    }

    /// Switches Center Stage back to `CenterStageView::Terminal` and hides all pooled native `WKWebView`s while keeping them warm.
    pub(crate) fn show_terminal(&mut self) -> bool {
        let was_active = !self.is_terminal();
        self.active_view = CenterStageView::Terminal;
        self.browser_url_title = None;
        self.active_uri = None;
        self.last_error = None;
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.set_allow_http_navigation(false);
        self.protocol_state.clear_ipc_queue();
        self.apply_native_visibility();
        was_active
    }

    /// Closes the active artifact tab or arbitrary Browser URL, returning to `Terminal` and releasing the WebView if no tabs remain.
    pub(crate) fn close_active_tab(&mut self) -> bool {
        if self.browser_url_title.is_some() {
            self.show_terminal();
            self.teardown_webview_if_no_tabs_remain();
            return true;
        }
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
        if self.open_tabs.is_empty() && self.browser_url_title.is_none() {
            self.last_pushed_snapshots
                .remove(&WebViewPoolKey::Ephemeral);
            self.pool.evict(WebViewPoolKey::Ephemeral, true);
        }
    }

    /// Reloads the currently active Center Stage `WKWebView` page.
    pub(crate) fn reload(&mut self) -> Result<(), CoreError> {
        if self.is_terminal() {
            return Ok(());
        }
        if let Some(key) = self.active_pool_key() {
            if let Err(err) = self.pool.reload_slot(key, self.active_uri.as_deref()) {
                let msg = format!("failed to reload center webview: {err}");
                self.last_error = Some(msg.clone());
                return Err(CoreError::backend("reload center webview", msg));
            }
            self.last_pushed_snapshots.remove(&key);
        }
        self.last_error = None;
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

    /// Updates modal/overlay occlusion state, immediately hiding all pooled `WKWebView`s when occluded
    /// and restoring the active warm `WKWebView` without reloading when un-occluded.
    pub(crate) fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        self.apply_native_visibility();
    }

    /// Returns `true` when the native `WKWebView` should currently be visible on screen.
    pub(crate) fn should_show_native_webview(&self) -> bool {
        !self.sim_mode && !self.is_terminal() && !self.occluded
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

    /// Eagerly mounts the active slot's `WKWebView` inside `window` using current viewport dimensions so headless `browser.*` commands work before the first paint frame.
    pub(crate) fn ensure_mounted_for_window(&mut self, window: &Window) {
        if self.active_webview().is_some() || !self.should_show_native_webview() {
            return;
        }
        let vp = window.viewport_size();
        let top_inset = crate::theme::INSET_CANVAS_PADDING_PX
            + crate::theme::PANEL_HEADER_HEIGHT_PX
            + crate::theme::INSET_CANVAS_GAP_PX
            + CENTER_STAGE_HEADER_HEIGHT_PX;
        let left_inset = crate::theme::INSET_CANVAS_PADDING_PX
            + crate::theme::SIDEBAR_WIDTH_PX
            + crate::theme::INSET_CANVAS_GAP_PX;
        let width = (f32::from(vp.width) - left_inset - crate::theme::INSET_CANVAS_PADDING_PX)
            .round()
            .max(320.0) as u32;
        let height = (f32::from(vp.height)
            - top_inset
            - crate::theme::INSET_CANVAS_GAP_PX
            - crate::panels::STATUS_BAR_HEIGHT_PX
            - crate::theme::INSET_CANVAS_PADDING_PX)
            .round()
            .max(240.0) as u32;
        let bounds = WebViewBounds {
            x: left_inset.round() as i32,
            y: top_inset.round() as i32,
            width,
            height,
        };
        self.sync_bounds(bounds, window);
    }

    /// Lazily mounts the active slot's `wry::WebView` inside `window` and syncs logical viewport bounds.
    pub(crate) fn sync_bounds(&mut self, bounds: WebViewBounds, window: &Window) {
        if !self.should_show_native_webview() || bounds.width == 0 || bounds.height == 0 {
            if let Some(err) = self.pool.hide_all(true) {
                self.last_error = Some(err);
            }
            return;
        }
        self.last_viewport_bounds = Some(bounds);
        let Some(active_key) = self.active_pool_key() else {
            if let Some(err) = self.pool.hide_all(true) {
                self.last_error = Some(err);
            }
            return;
        };
        if !self.pool.contains(active_key) {
            if let Some(err) = self.pool.hide_others(active_key) {
                self.last_error = Some(err);
            }
            if let Err(err) = self.mount_pooled_webview(active_key, bounds, window) {
                self.last_error = Some(err.to_string());
            }
            return;
        }
        if let Err(err) = self.pool.sync_active_bounds(Some(active_key), true, bounds) {
            self.last_error = Some(err);
        }
    }

    /// Tears down all pooled native `WKWebView`s and clears open sidebar tabs cleanly on app shutdown.
    pub(crate) fn shutdown(&mut self) {
        self.pool.clear();
        self.open_tabs.clear();
        self.active_view = CenterStageView::Terminal;
        self.active_uri = None;
        self.last_viewport_bounds = None;
        self.last_pushed_snapshots.clear();
        self.protocol_state.set_artifact_root(None);
        self.protocol_state.clear_ipc_queue();
    }

    fn apply_native_visibility(&mut self) {
        let active_key = self.active_pool_key();
        if !self.should_show_native_webview() || active_key.is_none() {
            if let Some(err) = self.pool.hide_all(true) {
                self.last_error = Some(err);
            }
            return;
        }
        if let Some(key) = active_key {
            if let Some(err) = self.pool.hide_others(key) {
                self.last_error = Some(err);
            }
            if let Some(bounds) = self.last_viewport_bounds
                && bounds.width > 0
                && bounds.height > 0
                && self.pool.contains(key)
                && let Err(err) = self.pool.sync_active_bounds(Some(key), true, bounds)
            {
                self.last_error = Some(err);
            }
        }
    }

    fn mount_pooled_webview(
        &mut self,
        key: WebViewPoolKey,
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

        let rect = webview_bounds_to_rect(bounds);

        let initial_theme = self.protocol_state.current_theme();
        let webview = WebViewBuilder::new()
            .with_bounds(rect)
            .with_background_color(webview_background_rgba(initial_theme))
            .with_initialization_script(BROWSER_BRIDGE_INIT_SCRIPT)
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
                if ipc_state.try_handle_browser_bridge_ipc(req.body()) {
                    return;
                }
                let origin = req.uri().to_string();
                if let Err(err) = ipc_state.enqueue_ipc_payload(&origin, req.body()) {
                    eprintln!("owo-mux ignored invalid built-in webview IPC message: {err}");
                }
            })
            .with_navigation_handler(move |url| {
                is_allowed_center_webview_navigation_with_http(
                    &url,
                    nav_state.allows_http_navigation(),
                )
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

        if let Some(evicted_key) = self.pool.insert_mounted(key, webview, initial_url, bounds) {
            self.last_pushed_snapshots.remove(&evicted_key);
        }
        self.last_error = None;
        self.last_pushed_snapshots.remove(&key);
        self.protocol_state.clear_ipc_queue();
        Ok(())
    }
}

/// Resolves and ensures the parent directory for a `browser.screenshot` PNG output path.
#[cfg(target_os = "macos")]
fn resolve_browser_screenshot_path(explicit: Option<&str>) -> Result<PathBuf, CoreError> {
    let path = match explicit {
        Some(raw) => expand_tilde_path(raw)
            .map_err(|err| CoreError::backend("browser.screenshot", err.to_string()))?,
        None => {
            let home = std::env::var_os("HOME").ok_or_else(|| {
                CoreError::backend("browser.screenshot", "HOME environment variable is unset")
            })?;
            let dir = PathBuf::from(home).join("Library/Caches/owo-mux/screenshots");
            let epoch_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            dir.join(format!("browser-{epoch_ms}.png"))
        }
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            CoreError::backend(
                "browser.screenshot",
                format!(
                    "failed to create screenshot directory {}: {err}",
                    parent.display()
                ),
            )
        })?;
    }
    Ok(path)
}

/// Encodes a native AppKit `NSImage` snapshot into PNG bytes and writes them to `output_path`.
#[cfg(target_os = "macos")]
fn write_ns_image_png(
    ns_image: &objc2_app_kit::NSImage,
    output_path: &Path,
) -> Result<JsonValue, CoreError> {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
    use objc2_foundation::NSDictionary;

    let tiff = ns_image.TIFFRepresentation().ok_or_else(|| {
        CoreError::backend(
            "browser.screenshot",
            "NSImage did not produce a TIFF representation",
        )
    })?;
    let rep = NSBitmapImageRep::imageRepWithData(&tiff).ok_or_else(|| {
        CoreError::backend(
            "browser.screenshot",
            "failed to build NSBitmapImageRep from snapshot",
        )
    })?;
    let width = rep.pixelsWide();
    let height = rep.pixelsHigh();
    let props = NSDictionary::new();
    let png_data = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
    }
    .ok_or_else(|| {
        CoreError::backend(
            "browser.screenshot",
            "NSBitmapImageRep PNG encoding returned null",
        )
    })?;
    let bytes = png_data.to_vec();
    if bytes.is_empty() {
        return Err(CoreError::backend(
            "browser.screenshot",
            "encoded PNG snapshot was empty",
        ));
    }
    fs::write(output_path, &bytes).map_err(|err| {
        CoreError::backend(
            "browser.screenshot",
            format!("failed to write {}: {err}", output_path.display()),
        )
    })?;
    let mut out = BTreeMap::new();
    out.insert("ok".into(), JsonValue::Bool(true));
    out.insert(
        "path".into(),
        JsonValue::String(output_path.display().to_string()),
    );
    out.insert("width".into(), JsonValue::Integer(width as i64));
    out.insert("height".into(), JsonValue::Integer(height as i64));
    out.insert("bytes".into(), JsonValue::Integer(bytes.len() as i64));
    Ok(JsonValue::Object(out))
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

/// Renders the Center Stage `WKWebView` container: `40 px` sub-bar + native WebView viewport slot.
pub(crate) fn render_center_stage_webview_panel(
    host: &CenterStageWebViewHost,
    is_sharing_artifact: bool,
    sim_mode: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let view = host.active_view();
    let spec = resolve_center_sub_bar_spec(view, host.browser_url_title());
    let title = spec.title;
    let placeholder_subtitle = spec.placeholder_subtitle;
    let artifact_browser_path = view.artifact_path().map(Path::to_path_buf);
    let is_artifact = spec.is_artifact;
    let header_subtitle = spec.subtitle;
    let error_banner = host.last_error().map(ToOwned::to_owned);
    let shell_entity = cx.entity().clone();

    let show_webview_actions = spec.show_webview_actions;
    let show_pop_out = spec.show_pop_out;
    let header = div()
        .id("center-stage-header")
        .flex_shrink_0()
        .w_full()
        .h(px(CENTER_STAGE_HEADER_HEIGHT_PX))
        .px_3()
        .bg(rgb(colors.bg_panel))
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(match spec.icon {
                    CenterSubBarIcon::Terminal => {
                        render_session_terminal_icon(colors.accent_primary, 14.0)
                    }
                    CenterSubBarIcon::Browser => {
                        render_session_browser_icon(colors.accent_primary, 14.0)
                    }
                    CenterSubBarIcon::App => render_session_app_icon(colors.accent_primary, 14.0),
                    CenterSubBarIcon::Artifact => {
                        render_document_page_vector_icon(colors.accent_primary, 14.0)
                    }
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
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
        .when(show_webview_actions, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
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
                                    .h(px(24.0))
                                    .px_2()
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .bg(rgb(colors.bg_surface))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .hover(|style| {
                                        style
                                            .bg(rgb(colors.bg_surface_hover))
                                            .border_color(rgb(colors.border_accent))
                                    })
                                    .tooltip(simple_upward_tooltip_builder(share_tooltip, colors))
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
                                    .child(render_link_icon(
                                        if is_sharing_artifact {
                                            colors.text_muted
                                        } else {
                                            colors.text_secondary
                                        },
                                        12.0,
                                    ))
                                    .child(share_label),
                            )
                        })
                    })
                    .when(show_pop_out, |el| {
                        el.child(
                            div()
                                .id("center-stage-open-browser")
                                .flex_shrink_0()
                                .h(px(24.0))
                                .w(px(24.0))
                                .rounded(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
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
                                .tooltip(simple_upward_tooltip_builder(
                                    "Pop out in external browser",
                                    colors,
                                ))
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .whitespace_nowrap()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.pop_out_active_center_stage_view(cx);
                                    }),
                                )
                                .child(render_pop_out_icon(colors.text_secondary, 13.0)),
                        )
                    })
                    .child(
                        div()
                            .id("center-stage-reload")
                            .flex_shrink_0()
                            .h(px(24.0))
                            .w(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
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
                            .tooltip(simple_upward_tooltip_builder("Reload surface", colors))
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
                            .child(render_refresh_icon(colors.text_secondary, 13.0)),
                    )
                    .child(
                        div()
                            .id("center-stage-close-tab")
                            .flex_shrink_0()
                            .h(px(24.0))
                            .w(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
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
                            .tooltip(simple_upward_tooltip_builder(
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
                            .child(render_close_icon(colors.text_secondary, 12.0)),
                    ),
            )
        });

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
        is_allowed_center_webview_navigation, is_allowed_center_webview_navigation_with_http,
        webview_background_rgba,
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
        let req = Request::builder().uri("owo-ui://config/").body(Vec::new())?;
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
        let req = Request::builder().uri("owo-ui://config/").body(Vec::new())?;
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
                if let Ok(handle) =
                    spawn_single_http_listener(path, "<h1>Lazy Fallback</h1>")
                {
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
    fn webview_header_background_and_live_theme_sync_script_match_contract()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            CENTER_STAGE_HEADER_HEIGHT_PX,
            crate::theme::ROW2_SUB_BAR_HEIGHT_PX
        );
        assert_eq!(CENTER_STAGE_HEADER_HEIGHT_PX, 40.0);
        assert!(!super::center_sub_bar_shows_webview_actions(
            &CenterStageView::Terminal,
            false,
        ));
        assert!(super::center_sub_bar_shows_webview_actions(
            &CenterStageView::Terminal,
            true,
        ));
        assert!(super::center_sub_bar_shows_webview_actions(
            &CenterStageView::BuiltInWebViewSession {
                session_id: SessionId::new(1),
                surface: MuxBuiltInSurface::SystemMonitor,
            },
            false,
        ));
        assert!(super::center_sub_bar_shows_webview_actions(
            &CenterStageView::Artifact {
                path: PathBuf::from("/tmp/demo.html"),
                title: "demo.html".into(),
            },
            false,
        ));

        let term_spec = super::resolve_center_sub_bar_spec(&CenterStageView::Terminal, None);
        assert_eq!(term_spec.icon, super::CenterSubBarIcon::Terminal);
        assert_eq!(term_spec.title, "Terminal");
        assert!(!term_spec.show_webview_actions);
        assert!(!term_spec.show_pop_out);

        let browser_named = super::resolve_center_sub_bar_spec(
            &CenterStageView::Terminal,
            Some(&("https://example.com/".into(), "Example Docs".into())),
        );
        assert_eq!(browser_named.icon, super::CenterSubBarIcon::Browser);
        assert_eq!(browser_named.title, "Example Docs");
        assert_eq!(
            browser_named.subtitle.as_deref(),
            Some("https://example.com/")
        );
        assert!(browser_named.show_webview_actions);
        assert!(browser_named.show_pop_out);
        assert!(!browser_named.is_artifact);

        let browser_url_only = super::resolve_center_sub_bar_spec(
            &CenterStageView::Terminal,
            Some(&("https://example.com/".into(), "https://example.com/".into())),
        );
        assert_eq!(browser_url_only.icon, super::CenterSubBarIcon::Browser);
        assert_eq!(browser_url_only.title, "https://example.com/");
        assert_eq!(browser_url_only.subtitle, None);
        assert!(browser_url_only.show_webview_actions);
        assert!(browser_url_only.show_pop_out);

        let builtin_spec = super::resolve_center_sub_bar_spec(
            &CenterStageView::BuiltInWebViewSession {
                session_id: SessionId::new(2),
                surface: MuxBuiltInSurface::SystemMonitor,
            },
            None,
        );
        assert_eq!(builtin_spec.icon, super::CenterSubBarIcon::App);
        assert_eq!(builtin_spec.title, "System Monitor");
        assert!(builtin_spec.show_webview_actions);
        assert!(!builtin_spec.show_pop_out);

        let blank_browser_spec = super::resolve_center_sub_bar_spec(
            &CenterStageView::Terminal,
            Some(&("about:blank".into(), "Blank".into())),
        );
        assert!(blank_browser_spec.show_webview_actions);
        assert!(!blank_browser_spec.show_pop_out);

        let owo_ui_spec = super::resolve_center_sub_bar_spec(
            &CenterStageView::WebViewSession {
                session_id: SessionId::new(3),
                target: OwOUiWebViewTarget::new(OwOUiSurface::Mux, Some("settings"))?,
            },
            None,
        );
        assert_eq!(owo_ui_spec.icon, super::CenterSubBarIcon::App);
        assert!(owo_ui_spec.show_webview_actions);
        assert!(owo_ui_spec.show_pop_out);

        let artifact_spec = super::resolve_center_sub_bar_spec(
            &CenterStageView::Artifact {
                path: PathBuf::from("/tmp/demo.html"),
                title: "demo.html".into(),
            },
            None,
        );
        assert_eq!(artifact_spec.icon, super::CenterSubBarIcon::Artifact);
        assert_eq!(artifact_spec.title, "demo.html");
        assert_eq!(artifact_spec.subtitle.as_deref(), Some("/tmp/demo.html"));
        assert!(artifact_spec.show_webview_actions);
        assert!(artifact_spec.show_pop_out);
        assert!(artifact_spec.is_artifact);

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
        Ok(())
    }

    #[test]
    fn browser_bridge_ipc_buffers_console_network_and_eval_replies()
    -> Result<(), Box<dyn std::error::Error>> {
        let theme = ThemeColors::from_preset(owo_mux_core::ThemePreset::OwoBrass);
        let state = CenterWebViewProtocolState::new(theme);

        assert!(!is_allowed_center_webview_navigation_with_http(
            "http://127.0.0.1:8080/",
            false
        ));
        assert!(is_allowed_center_webview_navigation_with_http(
            "http://127.0.0.1:8080/",
            true
        ));
        assert!(is_allowed_center_webview_navigation_with_http(
            "https://example.com/",
            true
        ));
        assert!(is_allowed_center_webview_navigation_with_http(
            "about:blank",
            true
        ));
        assert!(!is_allowed_center_webview_navigation_with_http(
            "javascript:alert(1)",
            true
        ));
        assert!(!is_allowed_center_webview_navigation_with_http(
            "file:///etc/passwd",
            true
        ));

        assert!(state.try_handle_browser_bridge_ipc(
            r#"{"__owoBrowserBridge":"console","level":"warn","message":"hi warn","ts":100}"#
        ));
        assert!(state.try_handle_browser_bridge_ipc(
            r#"{"__owoBrowserBridge":"console","level":"error","message":"boom","ts":101}"#
        ));
        assert_eq!(state.read_console_logs(None, false).len(), 2);
        assert_eq!(state.read_console_logs(Some("error"), false).len(), 1);
        assert_eq!(state.read_console_logs(None, true).len(), 2);
        assert_eq!(state.read_console_logs(None, false).len(), 0);

        assert!(state.try_handle_browser_bridge_ipc(
            r#"{"__owoBrowserBridge":"network","method":"GET","url":"http://127.0.0.1/api","status":200,"ok":true,"duration_ms":12,"ts":200}"#
        ));
        assert_eq!(state.read_network_logs(false).len(), 1);
        assert_eq!(state.read_network_logs(true).len(), 1);
        assert_eq!(state.read_network_logs(false).len(), 0);

        let (req_id, rx) = state.register_eval_request();
        let reply = format!(
            r#"{{"__owoBrowserBridge":"eval_result","id":{req_id},"ok":true,"value":42}}"#
        );
        assert!(state.try_handle_browser_bridge_ipc(&reply));
        assert_eq!(rx.try_recv().ok(), Some(Ok(JsonValue::Integer(42))));

        assert!(!state.try_handle_browser_bridge_ipc(
            r#"{"type":"ready","surface":"kanban"}"#
        ));

        let mut host = CenterStageWebViewHost::new(theme, true);
        assert!(host.is_terminal());
        let nav1 =
            host.browser_navigate("http://127.0.0.1:3000/".into(), Some("App".into()))?;
        assert_eq!(nav1.get("ok").and_then(JsonValue::as_bool), Some(true));
        assert!(!host.is_terminal());
        assert_eq!(host.active_browser_url(), Some("http://127.0.0.1:3000/"));
        assert_eq!(host.active_browser_title(), Some("App"));
        let _ = host.browser_navigate("https://example.com/".into(), None)?;
        let back = host.browser_back()?;
        assert_eq!(
            back.get("url").and_then(JsonValue::as_str),
            Some("http://127.0.0.1:3000/")
        );
        let fwd = host.browser_forward()?;
        assert_eq!(
            fwd.get("url").and_then(JsonValue::as_str),
            Some("https://example.com/")
        );
        assert!(host.close_active_tab());
        assert!(host.is_terminal());
        assert!(!host.close_active_tab());
        Ok(())
    }

    #[derive(Default)]
    struct MockWebViewLog {
        load_urls: Vec<String>,
        reloads: usize,
        bounds: Vec<super::WebViewBounds>,
        visibility: Vec<bool>,
        focus_parent_calls: usize,
        background_colors: Vec<(u8, u8, u8, u8)>,
        scripts: Vec<String>,
        dropped: bool,
    }

    struct MockWebView {
        log: Arc<std::sync::Mutex<MockWebViewLog>>,
    }

    impl MockWebView {
        fn new() -> (Self, Arc<std::sync::Mutex<MockWebViewLog>>) {
            let log = Arc::new(std::sync::Mutex::new(MockWebViewLog::default()));
            (
                Self {
                    log: Arc::clone(&log),
                },
                log,
            )
        }
    }

    impl Drop for MockWebView {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.log.lock() {
                guard.dropped = true;
            }
        }
    }

    impl super::PooledWebView for MockWebView {
        fn load_url(&self, uri: &str) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .load_urls
                .push(uri.to_string());
            Ok(())
        }

        fn reload(&self) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .reloads += 1;
            Ok(())
        }

        fn set_bounds(&self, bounds: super::WebViewBounds) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .bounds
                .push(bounds);
            Ok(())
        }

        fn set_visible(&self, visible: bool) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .visibility
                .push(visible);
            Ok(())
        }

        fn focus_parent(&self) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .focus_parent_calls += 1;
            Ok(())
        }

        fn set_background_color(&self, rgba: (u8, u8, u8, u8)) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .background_colors
                .push(rgba);
            Ok(())
        }

        fn evaluate_script(&self, script: &str) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .scripts
                .push(script.to_string());
            Ok(())
        }
    }

    #[test]
    fn hiding_center_webview_collapses_bounds_to_zero_and_restores_on_reshow()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{COLLAPSED_WEBVIEW_BOUNDS, WebViewBounds, WebViewPoolKey, WebViewSlotPool};

        let center_bounds = WebViewBounds {
            x: 240,
            y: 88,
            width: 960,
            height: 700,
        };
        let key = WebViewPoolKey::Session(SessionId::new(42));
        let mut pool = WebViewSlotPool::new(super::MAX_POOLED_WEBVIEWS);
        let (mock, log) = MockWebView::new();
        assert_eq!(
            pool.insert_mounted(key, mock, "owo-ui://mux/".into(), center_bounds),
            None
        );
        assert_eq!(
            pool.meta(key).and_then(|m| m.synced_bounds),
            Some(center_bounds)
        );
        assert_eq!(pool.meta(key).map(|m| m.hidden), Some(false));

        // Switching back to terminal hides the WKWebView, collapses bounds to 0x0, clears
        // synced_bounds, and restores parent focus.
        pool.sync_active_bounds(None, false, center_bounds)
            .map_err(std::io::Error::other)?;
        {
            let guard = log.lock().map_err(|_| "lock poisoned")?;
            assert_eq!(guard.bounds, vec![COLLAPSED_WEBVIEW_BOUNDS]);
            assert_eq!(guard.visibility, vec![false]);
            assert_eq!(guard.focus_parent_calls, 1);
            assert!(guard.load_urls.is_empty());
        }
        assert_eq!(pool.meta(key).and_then(|m| m.synced_bounds), None);
        assert_eq!(pool.meta(key).map(|m| m.hidden), Some(true));

        // Re-showing the warm WebView with the exact same Center Stage bounds re-applies real
        // bounds and reveals it without reloading.
        assert_eq!(
            pool.activate_slot(key, "owo-ui://mux/", false)
                .map_err(std::io::Error::other)?,
            super::SlotActivationOutcome::WarmHit
        );
        pool.sync_active_bounds(Some(key), true, center_bounds)
            .map_err(std::io::Error::other)?;
        {
            let guard = log.lock().map_err(|_| "lock poisoned")?;
            assert_eq!(guard.bounds, vec![COLLAPSED_WEBVIEW_BOUNDS, center_bounds]);
            assert_eq!(guard.visibility, vec![false, true]);
            assert_eq!(guard.focus_parent_calls, 1);
            assert!(guard.load_urls.is_empty());
        }
        assert_eq!(
            pool.meta(key).and_then(|m| m.synced_bounds),
            Some(center_bounds)
        );
        assert_eq!(pool.meta(key).map(|m| m.hidden), Some(false));
        Ok(())
    }

    #[test]
    fn warm_pool_switch_between_sessions_and_terminal_never_reloads()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{
            COLLAPSED_WEBVIEW_BOUNDS, SlotActivationOutcome, WebViewBounds, WebViewPoolKey,
            WebViewSlotPool,
        };

        let bounds = WebViewBounds {
            x: 240,
            y: 88,
            width: 960,
            height: 700,
        };
        let key_a = WebViewPoolKey::Session(SessionId::new(1));
        let key_b = WebViewPoolKey::Session(SessionId::new(2));
        let mut pool = WebViewSlotPool::new(super::MAX_POOLED_WEBVIEWS);

        // Cold mount Session A
        assert_eq!(
            pool.activate_slot(key_a, "owo-ui://mux/", false)
                .map_err(std::io::Error::other)?,
            SlotActivationOutcome::Cold
        );
        let (mock_a, log_a) = MockWebView::new();
        pool.insert_mounted(key_a, mock_a, "owo-ui://mux/".into(), bounds);

        // Switch to Session B (cold) -> A is hidden & collapsed
        assert_eq!(
            pool.activate_slot(key_b, "owo-mux://kanban/", false)
                .map_err(std::io::Error::other)?,
            SlotActivationOutcome::Cold
        );
        assert_eq!(pool.meta(key_a).map(|m| m.hidden), Some(true));
        let (mock_b, log_b) = MockWebView::new();
        pool.insert_mounted(key_b, mock_b, "owo-mux://kanban/".into(), bounds);

        // Switch back to Session A (warm hit!) -> B hidden, A revealed, 0 load_url calls on A
        assert_eq!(
            pool.activate_slot(key_a, "owo-ui://mux/", false)
                .map_err(std::io::Error::other)?,
            SlotActivationOutcome::WarmHit
        );
        pool.sync_active_bounds(Some(key_a), true, bounds)
            .map_err(std::io::Error::other)?;
        assert_eq!(pool.meta(key_b).map(|m| m.hidden), Some(true));
        assert_eq!(pool.meta(key_a).map(|m| m.hidden), Some(false));

        // Switch A -> Terminal -> A -> still 0 load_url calls on A
        pool.hide_all(true);
        assert_eq!(pool.meta(key_a).map(|m| m.hidden), Some(true));
        assert_eq!(
            pool.activate_slot(key_a, "owo-ui://mux/", false)
                .map_err(std::io::Error::other)?,
            SlotActivationOutcome::WarmHit
        );
        pool.sync_active_bounds(Some(key_a), true, bounds)
            .map_err(std::io::Error::other)?;

        {
            let a = log_a.lock().map_err(|_| "lock poisoned")?;
            assert!(
                a.load_urls.is_empty(),
                "warm switch must never call load_url"
            );
            assert_eq!(
                a.bounds,
                vec![
                    COLLAPSED_WEBVIEW_BOUNDS,
                    bounds,
                    COLLAPSED_WEBVIEW_BOUNDS,
                    bounds
                ]
            );
            assert_eq!(a.visibility, vec![false, true, false, true]);
        }
        {
            let b = log_b.lock().map_err(|_| "lock poisoned")?;
            assert!(b.load_urls.is_empty());
            assert_eq!(b.bounds, vec![COLLAPSED_WEBVIEW_BOUNDS]);
            assert_eq!(b.visibility, vec![false]);
        }

        // Explicit reload on active slot calls load_url once.
        assert!(
            pool.reload_slot(key_a, Some("owo-ui://mux/"))
                .map_err(std::io::Error::other)?
        );
        let a = log_a.lock().map_err(|_| "lock poisoned")?;
        assert_eq!(a.load_urls, vec!["owo-ui://mux/".to_string()]);
        Ok(())
    }

    #[test]
    fn pool_enforces_bounded_lru_cap_and_evicts_least_recently_used_non_active_slot()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{MAX_POOLED_WEBVIEWS, WebViewBounds, WebViewPoolKey, WebViewSlotPool};

        assert_eq!(MAX_POOLED_WEBVIEWS, 8);
        let bounds = WebViewBounds {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let mut pool = WebViewSlotPool::new(MAX_POOLED_WEBVIEWS);
        let mut logs = Vec::new();

        for i in 1..=MAX_POOLED_WEBVIEWS as u64 {
            let key = WebViewPoolKey::Session(SessionId::new(i));
            let (mock, log) = MockWebView::new();
            let evicted = pool.insert_mounted(key, mock, format!("owo-ui://mux/?s={i}"), bounds);
            assert_eq!(evicted, None);
            logs.push((i, log));
        }
        assert_eq!(pool.len(), MAX_POOLED_WEBVIEWS);

        // Touch Session 1 so Session 2 becomes the least-recently-used entry.
        let key_1 = WebViewPoolKey::Session(SessionId::new(1));
        assert_eq!(
            pool.activate_slot(key_1, "owo-ui://mux/?s=1", false)
                .map_err(std::io::Error::other)?,
            super::SlotActivationOutcome::WarmHit
        );

        // Mounting Session 9 must evict Session 2 (the LRU non-active slot) and drop its WebView.
        let key_9 = WebViewPoolKey::Session(SessionId::new(9));
        let (mock_9, _log_9) = MockWebView::new();
        let evicted = pool.insert_mounted(key_9, mock_9, "owo-ui://mux/?s=9".into(), bounds);
        assert_eq!(evicted, Some(WebViewPoolKey::Session(SessionId::new(2))));
        assert_eq!(pool.len(), MAX_POOLED_WEBVIEWS);
        assert!(pool.contains(key_1));
        assert!(!pool.contains(WebViewPoolKey::Session(SessionId::new(2))));
        assert!(pool.contains(key_9));

        assert!(
            logs[1]
                .1
                .lock()
                .map_err(|_| "lock poisoned")?
                .dropped,
            "evicted LRU WKWebView must be dropped immediately"
        );
        assert!(
            !logs[0]
                .1
                .lock()
                .map_err(|_| "lock poisoned")?
                .dropped,
            "recently touched Session 1 must stay warm"
        );
        Ok(())
    }

    #[test]
    fn evict_session_drops_webview_and_modal_occlusion_hides_and_restores_without_reload()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{COLLAPSED_WEBVIEW_BOUNDS, WebViewBounds, WebViewPoolKey, WebViewSlotPool};

        let bounds = WebViewBounds {
            x: 100,
            y: 50,
            width: 900,
            height: 600,
        };
        let key = WebViewPoolKey::Session(SessionId::new(77));
        let mut pool = WebViewSlotPool::new(super::MAX_POOLED_WEBVIEWS);
        let (mock, log) = MockWebView::new();
        pool.insert_mounted(key, mock, "owo-mux://kanban/".into(), bounds);

        // Modal occlusion hides and collapses without reloading.
        assert!(pool.hide_all(true).is_none());
        assert_eq!(pool.meta(key).map(|m| m.hidden), Some(true));
        pool.sync_active_bounds(Some(key), true, bounds)
            .map_err(std::io::Error::other)?;
        assert_eq!(pool.meta(key).map(|m| m.hidden), Some(false));
        {
            let guard = log.lock().map_err(|_| "lock poisoned")?;
            assert!(guard.load_urls.is_empty());
            assert_eq!(guard.bounds, vec![COLLAPSED_WEBVIEW_BOUNDS, bounds]);
            assert_eq!(guard.visibility, vec![false, true]);
            assert_eq!(guard.focus_parent_calls, 1);
            assert!(!guard.dropped);
        }

        // Closing the session evicts and drops the pooled WKWebView immediately.
        assert!(pool.evict(key, true));
        assert!(!pool.contains(key));
        assert!(!pool.evict(key, true));
        {
            let guard = log.lock().map_err(|_| "lock poisoned")?;
            assert!(guard.dropped);
            assert_eq!(guard.focus_parent_calls, 2);
        }
        Ok(())
    }

    #[test]
    fn theme_updates_propagate_to_all_warm_owo_ui_and_owo_mux_slots_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{WebViewBounds, WebViewPoolKey, WebViewSlotPool};

        let bounds = WebViewBounds {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let mut pool = WebViewSlotPool::new(super::MAX_POOLED_WEBVIEWS);

        let (m_ui, log_ui) = MockWebView::new();
        let (m_mux, log_mux) = MockWebView::new();
        let (m_art, log_art) = MockWebView::new();
        pool.insert_mounted(
            WebViewPoolKey::Session(SessionId::new(1)),
            m_ui,
            "owo-ui://mux/".into(),
            bounds,
        );
        pool.insert_mounted(
            WebViewPoolKey::Session(SessionId::new(2)),
            m_mux,
            "owo-mux://kanban/".into(),
            bounds,
        );
        pool.insert_mounted(
            WebViewPoolKey::Ephemeral,
            m_art,
            "owo-artifact://local/report.html".into(),
            bounds,
        );

        let theme = ThemeColors::from_preset(owo_mux_core::ThemePreset::OwoBrass);
        pool.apply_theme_to_all(theme);

        assert_eq!(log_ui.lock().map_err(|_| "lock")?.background_colors.len(), 1);
        assert_eq!(log_ui.lock().map_err(|_| "lock")?.scripts.len(), 1);
        assert_eq!(log_mux.lock().map_err(|_| "lock")?.background_colors.len(), 1);
        assert_eq!(log_mux.lock().map_err(|_| "lock")?.scripts.len(), 1);
        assert_eq!(log_art.lock().map_err(|_| "lock")?.background_colors.len(), 1);
        assert_eq!(
            log_art.lock().map_err(|_| "lock")?.scripts.len(),
            0,
            "artifact/external pages must not receive OwO CSS token injection"
        );
        Ok(())
    }

    #[test]
    fn center_stage_host_evict_session_clears_active_view_and_per_slot_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let theme = ThemeColors::from_preset(owo_mux_core::ThemePreset::OwoBrass);
        let mut host = CenterStageWebViewHost::new(theme, true);
        let s1 = SessionId::new(101);
        let s2 = SessionId::new(102);

        host.show_built_in_webview_session(s1, MuxBuiltInSurface::Kanban)?;
        assert_eq!(host.active_pool_key(), Some(super::WebViewPoolKey::Session(s1)));
        let snap1 = JsonValue::String("snap-1".into());
        assert!(host.push_built_in_state_snapshot(&snap1, false)?);
        assert_eq!(host.last_pushed_snapshot(), Some(&snap1));

        host.show_built_in_webview_session(s2, MuxBuiltInSurface::SystemMonitor)?;
        assert_eq!(host.active_pool_key(), Some(super::WebViewPoolKey::Session(s2)));
        let snap2 = JsonValue::String("snap-2".into());
        assert!(host.push_built_in_state_snapshot(&snap2, false)?);
        assert_eq!(host.last_pushed_snapshot(), Some(&snap2));

        // Evicting active s2 returns host to Terminal and clears s2's snapshot.
        host.evict_session(s2);
        assert!(host.is_terminal());
        assert_eq!(host.active_pool_key(), None);
        assert_eq!(host.last_pushed_snapshot(), None);
        Ok(())
    }

    #[test]
    fn center_stage_sub_bar_omits_redundant_status_dot() -> Result<(), owo_mux_core::CoreError> {
        let src = include_str!("center_webview.rs");
        let prod = src
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing prod section"))?;
        assert!(
            prod.contains("\"center-stage-header\""),
            "Center Stage Row 2 sub-bar header must still render"
        );
        assert!(
            !prod.contains("\"center-stage-status-dot\"") && !prod.contains("status_dot_color"),
            "Center Stage Row 2 sub-bar must not render the retired 6px status dot"
        );
        Ok(())
    }

    #[test]
    fn parse_owo_ui_browser_pop_out_uri_accepts_canonical_and_local_forms_and_rejects_unsafe()
    -> Result<(), owo_mux_core::CoreError> {
        let mux = super::parse_owo_ui_browser_pop_out_uri("owo-ui://mux/")?;
        assert_eq!(mux, OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?);

        let mux_fragment = super::parse_owo_ui_browser_pop_out_uri("owo-ui://mux/#/settings")?;
        assert_eq!(
            mux_fragment,
            OwOUiWebViewTarget::new(OwOUiSurface::Mux, Some("settings"))?
        );

        let local_surface = super::parse_owo_ui_browser_pop_out_uri("owo-ui://local/config")?;
        assert_eq!(
            local_surface,
            OwOUiWebViewTarget::new(OwOUiSurface::Config, None)?
        );

        let local_route =
            super::parse_owo_ui_browser_pop_out_uri("owo-ui://local/speak/setup/keys")?;
        assert_eq!(
            local_route,
            OwOUiWebViewTarget::new(OwOUiSurface::Speak, Some("setup/keys"))?
        );

        for bad in [
            "",
            "https://example.com/",
            "owo-ui://unknown/",
            "owo-ui://local/-flag",
            "owo-ui://local/mux/../etc",
            "owo-ui://mux/#/../secret",
            "owo-ui://local/mux;rm -rf /",
            "owo-ui://local/mux\n--flag",
        ] {
            assert!(
                super::parse_owo_ui_browser_pop_out_uri(bad).is_err(),
                "expected invalid owo-ui URI to be rejected: {bad:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn build_owo_ui_browser_pop_out_args_formats_safe_argv_and_rejects_invalid_paths()
    -> Result<(), owo_mux_core::CoreError> {
        let bare = OwOUiWebViewTarget::new(OwOUiSurface::Config, None)?;
        assert_eq!(
            super::build_owo_ui_browser_pop_out_args(&bare)?,
            vec!["ui", "config", "--browser"]
        );

        let nested = OwOUiWebViewTarget::new(OwOUiSurface::Mux, Some("appearance"))?;
        assert_eq!(
            super::build_owo_ui_browser_pop_out_args(&nested)?,
            vec!["ui", "mux/appearance", "--browser"]
        );

        let bad_target = OwOUiWebViewTarget {
            surface: OwOUiSurface::Mux,
            path: Some("../escape".into()),
        };
        assert!(super::build_owo_ui_browser_pop_out_args(&bad_target).is_err());

        let bad_ws_target = OwOUiWebViewTarget {
            surface: OwOUiSurface::Mux,
            path: Some("tab --evil".into()),
        };
        assert!(super::build_owo_ui_browser_pop_out_args(&bad_ws_target).is_err());
        Ok(())
    }

    #[test]
    fn resolve_center_stage_pop_out_action_covers_every_center_stage_variant()
    -> Result<(), owo_mux_core::CoreError> {
        assert_eq!(
            super::resolve_center_stage_pop_out_action(&CenterStageView::Terminal, None),
            super::CenterStagePopOutAction::None
        );
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::Terminal,
                Some("about:blank"),
            ),
            super::CenterStagePopOutAction::None
        );
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::Terminal,
                Some("https://example.com/docs"),
            ),
            super::CenterStagePopOutAction::ExternalUrl("https://example.com/docs".into())
        );
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::Terminal,
                Some("http://127.0.0.1:8080/app"),
            ),
            super::CenterStagePopOutAction::ExternalUrl("http://127.0.0.1:8080/app".into())
        );
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::Terminal,
                Some("owo-ui://local/speak"),
            ),
            super::CenterStagePopOutAction::OwoUi(OwOUiWebViewTarget::new(
                OwOUiSurface::Speak,
                None
            )?)
        );

        let owo_target = OwOUiWebViewTarget::new(OwOUiSurface::Mux, Some("general"))?;
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::WebViewSession {
                    session_id: SessionId::new(10),
                    target: owo_target.clone(),
                },
                Some("owo-ui://mux/#/general"),
            ),
            super::CenterStagePopOutAction::OwoUi(owo_target)
        );

        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::BuiltInWebViewSession {
                    session_id: SessionId::new(11),
                    surface: MuxBuiltInSurface::SystemMonitor,
                },
                Some("owo-mux://system-monitor/"),
            ),
            super::CenterStagePopOutAction::None
        );

        let artifact_path = PathBuf::from("/Volumes/Tabletop/.tmp/report.html");
        assert_eq!(
            super::resolve_center_stage_pop_out_action(
                &CenterStageView::Artifact {
                    path: artifact_path.clone(),
                    title: "report.html".into(),
                },
                None,
            ),
            super::CenterStagePopOutAction::Artifact(artifact_path)
        );
        Ok(())
    }

    #[test]
    fn spawn_owo_ui_in_external_browser_reports_error_when_binary_missing()
    -> Result<(), owo_mux_core::CoreError> {
        let target = OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?;
        let Err(err) = super::spawn_owo_ui_in_external_browser(
            std::path::Path::new("/nonexistent/owo-cli-binary-for-test"),
            &target,
        ) else {
            return Err(owo_mux_core::CoreError::backend(
                "test",
                "missing binary must return Err",
            ));
        };
        assert!(err.contains("failed to launch"));
        Ok(())
    }

    #[test]
    fn center_stage_webview_header_buttons_use_upward_tooltips()
    -> Result<(), owo_mux_core::CoreError> {
        let src = include_str!("center_webview.rs");
        let prod = src
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing prod section"))?;
        assert!(
            !prod.contains("simple_tooltip_builder("),
            "Center Stage WebView header must not use downward simple_tooltip_builder (clips behind WKWebView)"
        );
        assert_eq!(
            prod.matches("simple_upward_tooltip_builder(").count(),
            4,
            "all 4 Center Stage WebView header buttons (Share, Pop out, Reload, Close) must use upward tooltips"
        );
        Ok(())
    }
}
