//! Unified Browser (`WKWebView`) session URL validation, `browser.*` control commands,
//! bounded console/network telemetry ring buffers, and native `WKUserScript` bridge builders.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use crate::control::{CapabilityTier, ControlError, canonical_mcp_tool_name};
use crate::domain::SessionId;
use crate::error::CoreError;
use crate::json::{JsonValue, parse_json};
use crate::owo_ui::{
    OWO_ARTIFACT_SCHEME, OWO_MUX_SCHEME, OWO_UI_SCHEME, parse_owo_artifact_request_path,
    parse_owo_mux_request_surface, parse_owo_ui_request_target,
};

/// Maximum accepted byte length for a Browser Session URL.
pub const MAX_BROWSER_URL_BYTES: usize = 4_096;
/// Maximum accepted byte length for a CSS selector passed to `browser.*` tools.
pub const MAX_BROWSER_SELECTOR_BYTES: usize = 1_024;
/// Maximum accepted byte length for text typed via `browser.type`.
pub const MAX_BROWSER_TYPE_TEXT_BYTES: usize = 16 * 1024;
/// Maximum accepted byte length for a JavaScript expression passed to `browser.eval_js`.
pub const MAX_BROWSER_EVAL_JS_BYTES: usize = 64 * 1024;
/// Maximum hold duration in milliseconds for `browser.key`.
pub const MAX_BROWSER_KEY_DURATION_MS: u64 = 5_000;
/// Maximum retained console log entries per Browser host ring buffer.
pub const MAX_BROWSER_CONSOLE_LOGS: usize = 512;
/// Maximum retained network log entries per Browser host ring buffer.
pub const MAX_BROWSER_NETWORK_LOGS: usize = 512;
/// Maximum byte length retained for a single console or network log message/URL.
pub const MAX_BROWSER_LOG_FIELD_BYTES: usize = 4_096;
/// Default character cap for `browser.dom_snapshot`.
pub const DEFAULT_DOM_SNAPSHOT_MAX_CHARS: usize = 16_384;
/// Maximum character cap for `browser.dom_snapshot`.
pub const MAX_DOM_SNAPSHOT_MAX_CHARS: usize = 65_536;
/// Default maximum entry count returned by `browser.console_logs` and `browser.network_log`.
pub const DEFAULT_BROWSER_LOG_LIMIT: usize = 100;
/// Maximum width in pixels accepted for `browser.screenshot`.
pub const MAX_BROWSER_SCREENSHOT_WIDTH_PX: u32 = 3_840;
/// Minimum width in pixels accepted for `browser.screenshot`.
pub const MIN_BROWSER_SCREENSHOT_WIDTH_PX: u32 = 64;

/// Native `WKUserScript` installed at document start to bridge `console.*`, `fetch`/`XHR`,
/// and `browser.*` eval results over `window.ipc.postMessage` without ObjC swizzles.
pub const BROWSER_DEBUG_INIT_SCRIPT: &str = r#"(function(){
  if (window.__owoBrowserBridgeInstalled) return;
  window.__owoBrowserBridgeInstalled = true;
  const post = function(payload) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === 'function') {
        window.ipc.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  };
  const stringifyArg = function(v) {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return v.stack || v.message || String(v);
    try { return JSON.stringify(v); } catch (_) { return String(v); }
  };
  ['debug', 'log', 'info', 'warn', 'error'].forEach(function(level) {
    const orig = console[level];
    console[level] = function() {
      try {
        const msg = Array.prototype.slice.call(arguments).map(stringifyArg).join(' ');
        post({ __owo_browser: 'console', level: level, message: msg.slice(0, 4096), url: String(location.href || ''), timestamp_ms: Date.now() });
      } catch (_) {}
      if (typeof orig === 'function') return orig.apply(this, arguments);
    };
  });
  window.addEventListener('error', function(ev) {
    post({ __owo_browser: 'console', level: 'error', message: String(ev && ev.message || 'uncaught error').slice(0, 4096), url: String(location.href || ''), timestamp_ms: Date.now() });
  });
  window.addEventListener('unhandledrejection', function(ev) {
    post({ __owo_browser: 'console', level: 'error', message: ('unhandledrejection: ' + stringifyArg(ev && ev.reason)).slice(0, 4096), url: String(location.href || ''), timestamp_ms: Date.now() });
  });
  if (typeof window.fetch === 'function') {
    const origFetch = window.fetch.bind(window);
    window.fetch = function(input, init) {
      const started = Date.now();
      const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      const url = String(typeof input === 'string' ? input : (input && input.url) || '').slice(0, 4096);
      return origFetch(input, init).then(function(resp) {
        post({ __owo_browser: 'network', method: method, url: url, status: resp.status || 0, duration_ms: Math.max(0, Date.now() - started), error: null, timestamp_ms: Date.now() });
        return resp;
      }, function(err) {
        post({ __owo_browser: 'network', method: method, url: url, status: 0, duration_ms: Math.max(0, Date.now() - started), error: stringifyArg(err).slice(0, 1024), timestamp_ms: Date.now() });
        throw err;
      });
    };
  }
  if (typeof XMLHttpRequest === 'function' && XMLHttpRequest.prototype) {
    const origOpen = XMLHttpRequest.prototype.open;
    const origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function(method, url) {
      this.__owoMethod = String(method || 'GET').toUpperCase();
      this.__owoUrl = String(url || '').slice(0, 4096);
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      const started = Date.now();
      const xhr = this;
      xhr.addEventListener('loadend', function() {
        post({ __owo_browser: 'network', method: xhr.__owoMethod || 'GET', url: xhr.__owoUrl || '', status: xhr.status || 0, duration_ms: Math.max(0, Date.now() - started), error: xhr.status === 0 ? 'network error' : null, timestamp_ms: Date.now() });
      });
      return origSend.apply(this, arguments);
    };
  }
  window.__owoBrowserReply = function(reqId, ok, value, error) {
    post({ __owo_browser: 'eval_result', req_id: reqId, ok: !!ok, value: value === undefined ? null : value, error: error ? String(error).slice(0, 4096) : null });
  };
})();"#;

/// Validates a Browser Session URL, allowing `http://`, `https://`, `owo-ui://`, `owo-mux://`,
/// and `owo-artifact://` while rejecting `javascript:`, `file://`, `data:`, and control characters.
pub fn validate_browser_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: "url".into(),
            message: "browser URL cannot be empty".into(),
        });
    }
    if trimmed.len() > MAX_BROWSER_URL_BYTES {
        return Err(CoreError::InvalidConfig {
            key: "url".into(),
            message: format!("browser URL exceeds maximum length of {MAX_BROWSER_URL_BYTES} bytes"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::InvalidConfig {
            key: "url".into(),
            message: "browser URL cannot contain control characters".into(),
        });
    }

    let ui_prefix = format!("{OWO_UI_SCHEME}://");
    if trimmed
        .get(..ui_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&ui_prefix))
    {
        parse_owo_ui_request_target(trimmed)?;
        return Ok(trimmed.to_string());
    }

    let mux_prefix = format!("{OWO_MUX_SCHEME}://");
    if trimmed
        .get(..mux_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&mux_prefix))
    {
        parse_owo_mux_request_surface(trimmed)?;
        return Ok(trimmed.to_string());
    }

    let artifact_prefix = format!("{OWO_ARTIFACT_SCHEME}://");
    if trimmed
        .get(..artifact_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(&artifact_prefix))
    {
        parse_owo_artifact_request_path(trimmed)?;
        return Ok(trimmed.to_string());
    }

    let rest = if let Some(after) = trimmed
        .get(..7)
        .filter(|head| head.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    {
        after
    } else if let Some(after) = trimmed
        .get(..8)
        .filter(|head| head.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
    {
        after
    } else {
        return Err(CoreError::InvalidConfig {
            key: "url".into(),
            message:
                "browser URL must use http://, https://, owo-ui://, owo-mux://, or owo-artifact://"
                    .into(),
        });
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return Err(CoreError::InvalidConfig {
            key: "url".into(),
            message: "browser URL must include a non-empty host".into(),
        });
    }
    Ok(trimmed.to_string())
}

/// Derives a concise default Sidebar title for a Browser Session from its validated URL.
pub fn default_browser_session_title(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((_, rest)) = trimmed.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
        if !authority.is_empty() {
            return format!("Browser · {authority}");
        }
    }
    "Browser".to_string()
}

/// Severity level for a captured Browser `console.*` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserConsoleLevel {
    /// `console.debug`
    Debug,
    /// `console.log`
    Log,
    /// `console.info`
    Info,
    /// `console.warn`
    Warn,
    /// `console.error` / uncaught errors
    Error,
}

impl BrowserConsoleLevel {
    /// Parses a console severity string case-insensitively.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "log" => Some(Self::Log),
            "info" => Some(Self::Info),
            "warn" | "warning" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Lowercase wire identifier for JSON payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Log => "log",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// Single captured `console.*` event from a live `WKWebView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConsoleEntry {
    /// Severity level (`debug`, `log`, `info`, `warn`, `error`).
    pub level: BrowserConsoleLevel,
    /// Bounded console message text.
    pub message: String,
    /// Document URL at capture time.
    pub url: String,
    /// Client-side Unix epoch timestamp in milliseconds.
    pub timestamp_ms: u64,
}

impl BrowserConsoleEntry {
    /// Serializes this entry into a JSON object for `browser.console_logs`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "level".into(),
            JsonValue::String(self.level.as_str().into()),
        );
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("url".into(), JsonValue::String(self.url.clone()));
        map.insert(
            "timestamp_ms".into(),
            JsonValue::Integer(self.timestamp_ms.min(i64::MAX as u64) as i64),
        );
        JsonValue::Object(map)
    }
}

/// Single captured `fetch` / `XMLHttpRequest` network event from a live `WKWebView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserNetworkEntry {
    /// Uppercase HTTP method (`GET`, `POST`, etc.).
    pub method: String,
    /// Bounded request URL.
    pub url: String,
    /// HTTP status code (`0` when network request failed before response).
    pub status: u16,
    /// Elapsed request duration in milliseconds.
    pub duration_ms: u64,
    /// Optional error message when the request rejected.
    pub error: Option<String>,
    /// Client-side Unix epoch timestamp in milliseconds.
    pub timestamp_ms: u64,
}

impl BrowserNetworkEntry {
    /// Serializes this entry into a JSON object for `browser.network_log`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("method".into(), JsonValue::String(self.method.clone()));
        map.insert("url".into(), JsonValue::String(self.url.clone()));
        map.insert("status".into(), JsonValue::Integer(i64::from(self.status)));
        map.insert(
            "duration_ms".into(),
            JsonValue::Integer(self.duration_ms.min(i64::MAX as u64) as i64),
        );
        map.insert(
            "error".into(),
            self.error
                .as_ref()
                .map_or(JsonValue::Null, |err| JsonValue::String(err.clone())),
        );
        map.insert(
            "timestamp_ms".into(),
            JsonValue::Integer(self.timestamp_ms.min(i64::MAX as u64) as i64),
        );
        JsonValue::Object(map)
    }
}

/// Bounded ring buffers retaining console and network telemetry captured from the live `WKWebView`.
#[derive(Debug, Default)]
pub struct BrowserTelemetryBuffer {
    console_logs: VecDeque<BrowserConsoleEntry>,
    network_logs: VecDeque<BrowserNetworkEntry>,
}

impl BrowserTelemetryBuffer {
    /// Creates an empty telemetry buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a console entry, evicting the oldest entry if at `MAX_BROWSER_CONSOLE_LOGS`.
    pub fn push_console(&mut self, entry: BrowserConsoleEntry) {
        if self.console_logs.len() >= MAX_BROWSER_CONSOLE_LOGS {
            self.console_logs.pop_front();
        }
        self.console_logs.push_back(entry);
    }

    /// Appends a network entry, evicting the oldest entry if at `MAX_BROWSER_NETWORK_LOGS`.
    pub fn push_network(&mut self, entry: BrowserNetworkEntry) {
        if self.network_logs.len() >= MAX_BROWSER_NETWORK_LOGS {
            self.network_logs.pop_front();
        }
        self.network_logs.push_back(entry);
    }

    /// Queries the most recent `limit` console entries matching optional `level`, clearing if requested.
    pub fn query_console(
        &mut self,
        level: Option<BrowserConsoleLevel>,
        limit: usize,
        clear: bool,
    ) -> Vec<BrowserConsoleEntry> {
        let capped = limit.clamp(1, MAX_BROWSER_CONSOLE_LOGS);
        let mut matched: Vec<BrowserConsoleEntry> = self
            .console_logs
            .iter()
            .filter(|entry| level.is_none_or(|wanted| entry.level == wanted))
            .cloned()
            .collect();
        if matched.len() > capped {
            matched = matched.split_off(matched.len() - capped);
        }
        if clear {
            self.console_logs.clear();
        }
        matched
    }

    /// Queries the most recent `limit` network entries, clearing if requested.
    pub fn query_network(&mut self, limit: usize, clear: bool) -> Vec<BrowserNetworkEntry> {
        let capped = limit.clamp(1, MAX_BROWSER_NETWORK_LOGS);
        let len = self.network_logs.len();
        let skip = len.saturating_sub(capped);
        let result = self.network_logs.iter().skip(skip).cloned().collect();
        if clear {
            self.network_logs.clear();
        }
        result
    }

    /// Clears all buffered console and network logs.
    pub fn clear_all(&mut self) {
        self.console_logs.clear();
        self.network_logs.clear();
    }
}

/// Decoded message posted from `BROWSER_DEBUG_INIT_SCRIPT` over `window.ipc.postMessage`.
#[derive(Debug, Clone, PartialEq)]
pub enum BrowserBridgeMessage {
    /// Captured `console.*` event.
    Console(BrowserConsoleEntry),
    /// Captured `fetch`/`XHR` network event.
    Network(BrowserNetworkEntry),
    /// Completion result for an in-flight `browser.*` JS evaluation request.
    EvalResult {
        /// Monotonic request ID assigned by the host.
        req_id: u64,
        /// `true` when the JS action succeeded without throwing.
        ok: bool,
        /// JSON result payload (or `JsonValue::Null`).
        value: JsonValue,
        /// Error message when `ok == false`.
        error: Option<String>,
    },
}

/// Truncates `raw` cleanly on a UTF-8 char boundary to at most `max_bytes`.
fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_string()
}

/// Parses a `window.ipc.postMessage` JSON payload if it carries `"__owo_browser"`, returning `None`
/// for non-browser messages (such as built-in `owo-mux://` surface IPC).
pub fn parse_browser_bridge_ipc(raw: &str) -> Option<BrowserBridgeMessage> {
    let value = parse_json(raw).ok()?;
    let obj = value.as_object()?;
    let kind = obj.get("__owo_browser").and_then(JsonValue::as_str)?;
    match kind {
        "console" => {
            let level = obj
                .get("level")
                .and_then(JsonValue::as_str)
                .and_then(BrowserConsoleLevel::parse)
                .unwrap_or(BrowserConsoleLevel::Log);
            let message = truncate_utf8(
                obj.get("message").and_then(JsonValue::as_str).unwrap_or(""),
                MAX_BROWSER_LOG_FIELD_BYTES,
            );
            let url = truncate_utf8(
                obj.get("url").and_then(JsonValue::as_str).unwrap_or(""),
                MAX_BROWSER_LOG_FIELD_BYTES,
            );
            let timestamp_ms = obj
                .get("timestamp_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            Some(BrowserBridgeMessage::Console(BrowserConsoleEntry {
                level,
                message,
                url,
                timestamp_ms,
            }))
        }
        "network" => {
            let method = truncate_utf8(
                obj.get("method")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("GET"),
                16,
            );
            let url = truncate_utf8(
                obj.get("url").and_then(JsonValue::as_str).unwrap_or(""),
                MAX_BROWSER_LOG_FIELD_BYTES,
            );
            let status = obj
                .get("status")
                .and_then(JsonValue::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(0);
            let duration_ms = obj
                .get("duration_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let error = obj
                .get("error")
                .and_then(JsonValue::as_str)
                .map(|s| truncate_utf8(s, MAX_BROWSER_LOG_FIELD_BYTES));
            let timestamp_ms = obj
                .get("timestamp_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            Some(BrowserBridgeMessage::Network(BrowserNetworkEntry {
                method,
                url,
                status,
                duration_ms,
                error,
                timestamp_ms,
            }))
        }
        "eval_result" => {
            let req_id = obj.get("req_id").and_then(JsonValue::as_u64)?;
            let ok = obj.get("ok").and_then(JsonValue::as_bool).unwrap_or(false);
            let value = obj.get("value").cloned().unwrap_or(JsonValue::Null);
            let error = obj
                .get("error")
                .and_then(JsonValue::as_str)
                .map(|s| truncate_utf8(s, MAX_BROWSER_LOG_FIELD_BYTES));
            Some(BrowserBridgeMessage::EvalResult {
                req_id,
                ok,
                value,
                error,
            })
        }
        _ => None,
    }
}

/// Validated Tier 1 `browser.*` control command routed over `control.sock` and MCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserCommand {
    /// Navigate active or specified Browser Session to `url` (opening a Browser Session if needed).
    Navigate {
        /// Validated destination URL (`http://`, `https://`, `owo-ui://`, `owo-mux://`, `owo-artifact://`).
        url: String,
        /// Optional existing Browser Session to target.
        session_id: Option<SessionId>,
        /// Optional Sidebar title when creating a new Browser Session.
        title: Option<String>,
    },
    /// Reload the active Browser Session.
    Reload {
        /// Optional target Browser Session.
        session_id: Option<SessionId>,
    },
    /// Navigate backward in the active Browser Session's history.
    Back {
        /// Optional target Browser Session.
        session_id: Option<SessionId>,
    },
    /// Navigate forward in the active Browser Session's history.
    Forward {
        /// Optional target Browser Session.
        session_id: Option<SessionId>,
    },
    /// Click a DOM element by CSS selector or viewport `(x, y)` coordinates.
    Click {
        /// Optional CSS selector to click.
        selector: Option<String>,
        /// Optional viewport X coordinate in CSS pixels.
        x: Option<i32>,
        /// Optional viewport Y coordinate in CSS pixels.
        y: Option<i32>,
    },
    /// Type text into the focused element or a matched CSS selector.
    Type {
        /// Text to insert.
        text: String,
        /// Optional CSS selector to focus before typing.
        selector: Option<String>,
        /// Clear existing input value before typing when `true`.
        clear: bool,
    },
    /// Dispatch a keyboard keydown/keyup sequence with optional hold duration.
    Key {
        /// DOM `KeyboardEvent.code` (for example `"Space"`, `"ArrowRight"`, `"KeyW"`).
        code: String,
        /// Optional `KeyboardEvent.key` override.
        key: Option<String>,
        /// Hold duration in milliseconds between `keydown` and `keyup` (`0..=5000`).
        duration_ms: u64,
    },
    /// Scroll the viewport or a matched container element.
    Scroll {
        /// Optional CSS selector for a scrollable container.
        selector: Option<String>,
        /// Optional absolute X target (`scrollTo`).
        x: Option<i32>,
        /// Optional absolute Y target (`scrollTo`).
        y: Option<i32>,
        /// Relative horizontal delta (`scrollBy`).
        delta_x: i32,
        /// Relative vertical delta (`scrollBy`).
        delta_y: i32,
    },
    /// Capture a live PNG screenshot of the active `WKWebView` viewport.
    Screenshot {
        /// Optional output file path; when omitted, returns base64 PNG inline.
        output: Option<PathBuf>,
        /// Optional maximum snapshot width in logical points (`64..=3840`).
        max_width: Option<u32>,
    },
    /// Capture a structured DOM and text snapshot from the active `WKWebView`.
    DomSnapshot {
        /// Optional root CSS selector (defaults to `document.body`).
        selector: Option<String>,
        /// Maximum text characters returned (`1..=65536`).
        max_chars: usize,
    },
    /// Read buffered `console.*` logs from the active `WKWebView`.
    ConsoleLogs {
        /// Optional severity filter.
        level: Option<BrowserConsoleLevel>,
        /// Maximum entries to return (`1..=512`).
        limit: usize,
        /// Clear buffer after reading when `true`.
        clear: bool,
    },
    /// Read buffered `fetch`/`XHR` network logs from the active `WKWebView`.
    NetworkLog {
        /// Maximum entries to return (`1..=512`).
        limit: usize,
        /// Clear buffer after reading when `true`.
        clear: bool,
    },
    /// Evaluate a JavaScript expression in the active `WKWebView` and return its JSON result.
    EvalJs {
        /// JavaScript expression or async body to evaluate.
        expr: String,
    },
}

impl BrowserCommand {
    /// Canonical snake_case tool name without the `owo_mux_` prefix.
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "browser_navigate",
            Self::Reload { .. } => "browser_reload",
            Self::Back { .. } => "browser_back",
            Self::Forward { .. } => "browser_forward",
            Self::Click { .. } => "browser_click",
            Self::Type { .. } => "browser_type",
            Self::Key { .. } => "browser_key",
            Self::Scroll { .. } => "browser_scroll",
            Self::Screenshot { .. } => "browser_screenshot",
            Self::DomSnapshot { .. } => "browser_dom_snapshot",
            Self::ConsoleLogs { .. } => "browser_console_logs",
            Self::NetworkLog { .. } => "browser_network_log",
            Self::EvalJs { .. } => "browser_eval_js",
        }
    }

    /// Capability tier required to execute this browser command.
    pub const fn capability_tier(&self) -> CapabilityTier {
        match self {
            Self::Navigate { .. }
            | Self::Reload { .. }
            | Self::Back { .. }
            | Self::Forward { .. } => CapabilityTier::Customize,
            Self::Click { .. }
            | Self::Type { .. }
            | Self::Key { .. }
            | Self::Scroll { .. }
            | Self::Screenshot { .. }
            | Self::DomSnapshot { .. }
            | Self::ConsoleLogs { .. }
            | Self::NetworkLog { .. }
            | Self::EvalJs { .. } => CapabilityTier::Orchestrate,
        }
    }

    /// Serializes this validated browser command back into JSON arguments for `control.sock` proxying.
    pub fn to_wire_params(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::Navigate {
                url,
                session_id,
                title,
            } => {
                map.insert("url".into(), JsonValue::String(url.clone()));
                if let Some(id) = session_id {
                    map.insert("session_id".into(), JsonValue::Integer(id.raw() as i64));
                }
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::Reload { session_id }
            | Self::Back { session_id }
            | Self::Forward { session_id } => {
                if let Some(id) = session_id {
                    map.insert("session_id".into(), JsonValue::Integer(id.raw() as i64));
                }
            }
            Self::Click { selector, x, y } => {
                if let Some(sel) = selector {
                    map.insert("selector".into(), JsonValue::String(sel.clone()));
                }
                if let Some(x) = x {
                    map.insert("x".into(), JsonValue::Integer(i64::from(*x)));
                }
                if let Some(y) = y {
                    map.insert("y".into(), JsonValue::Integer(i64::from(*y)));
                }
            }
            Self::Type {
                text,
                selector,
                clear,
            } => {
                map.insert("text".into(), JsonValue::String(text.clone()));
                if let Some(sel) = selector {
                    map.insert("selector".into(), JsonValue::String(sel.clone()));
                }
                if *clear {
                    map.insert("clear".into(), JsonValue::Bool(true));
                }
            }
            Self::Key {
                code,
                key,
                duration_ms,
            } => {
                map.insert("code".into(), JsonValue::String(code.clone()));
                if let Some(key) = key {
                    map.insert("key".into(), JsonValue::String(key.clone()));
                }
                if *duration_ms > 0 {
                    map.insert(
                        "duration_ms".into(),
                        JsonValue::Integer(*duration_ms as i64),
                    );
                }
            }
            Self::Scroll {
                selector,
                x,
                y,
                delta_x,
                delta_y,
            } => {
                if let Some(sel) = selector {
                    map.insert("selector".into(), JsonValue::String(sel.clone()));
                }
                if let Some(x) = x {
                    map.insert("x".into(), JsonValue::Integer(i64::from(*x)));
                }
                if let Some(y) = y {
                    map.insert("y".into(), JsonValue::Integer(i64::from(*y)));
                }
                if *delta_x != 0 {
                    map.insert("delta_x".into(), JsonValue::Integer(i64::from(*delta_x)));
                }
                if *delta_y != 0 {
                    map.insert("delta_y".into(), JsonValue::Integer(i64::from(*delta_y)));
                }
            }
            Self::Screenshot { output, max_width } => {
                if let Some(path) = output {
                    map.insert(
                        "output".into(),
                        JsonValue::String(path.to_string_lossy().into_owned()),
                    );
                }
                if let Some(w) = max_width {
                    map.insert("max_width".into(), JsonValue::Integer(i64::from(*w)));
                }
            }
            Self::DomSnapshot {
                selector,
                max_chars,
            } => {
                if let Some(sel) = selector {
                    map.insert("selector".into(), JsonValue::String(sel.clone()));
                }
                map.insert("max_chars".into(), JsonValue::Integer(*max_chars as i64));
            }
            Self::ConsoleLogs {
                level,
                limit,
                clear,
            } => {
                if let Some(lvl) = level {
                    map.insert("level".into(), JsonValue::String(lvl.as_str().into()));
                }
                map.insert("limit".into(), JsonValue::Integer(*limit as i64));
                if *clear {
                    map.insert("clear".into(), JsonValue::Bool(true));
                }
            }
            Self::NetworkLog { limit, clear } => {
                map.insert("limit".into(), JsonValue::Integer(*limit as i64));
                if *clear {
                    map.insert("clear".into(), JsonValue::Bool(true));
                }
            }
            Self::EvalJs { expr } => {
                map.insert("expr".into(), JsonValue::String(expr.clone()));
            }
        }
        JsonValue::Object(map)
    }
}

/// Normalizes either dotted (`browser.navigate`) or underscored (`browser_navigate`) tool names
/// (after stripping `owo_mux_`) into the canonical snake_case browser tool name.
pub fn normalize_browser_tool_name(stripped: &str) -> Option<&'static str> {
    match stripped {
        "browser.navigate" | "browser_navigate" => Some("browser_navigate"),
        "browser.reload" | "browser_reload" => Some("browser_reload"),
        "browser.back" | "browser_back" => Some("browser_back"),
        "browser.forward" | "browser_forward" => Some("browser_forward"),
        "browser.click" | "browser_click" => Some("browser_click"),
        "browser.type" | "browser_type" => Some("browser_type"),
        "browser.key" | "browser_key" => Some("browser_key"),
        "browser.scroll" | "browser_scroll" => Some("browser_scroll"),
        "browser.screenshot" | "browser_screenshot" => Some("browser_screenshot"),
        "browser.dom_snapshot" | "browser_dom_snapshot" => Some("browser_dom_snapshot"),
        "browser.console_logs" | "browser_console_logs" => Some("browser_console_logs"),
        "browser.network_log" | "browser_network_log" => Some("browser_network_log"),
        "browser.eval_js" | "browser_eval_js" => Some("browser_eval_js"),
        _ => None,
    }
}

/// Returns the capability tier for a stripped browser tool name (`Customize` for navigation,
/// `Orchestrate` for live DOM/input/JS/screenshot/telemetry inspection).
pub fn browser_tool_tier(stripped: &str) -> Option<CapabilityTier> {
    match normalize_browser_tool_name(stripped)? {
        "browser_navigate" | "browser_reload" | "browser_back" | "browser_forward" => {
            Some(CapabilityTier::Customize)
        }
        "browser_click"
        | "browser_type"
        | "browser_key"
        | "browser_scroll"
        | "browser_screenshot"
        | "browser_dom_snapshot"
        | "browser_console_logs"
        | "browser_network_log"
        | "browser_eval_js" => Some(CapabilityTier::Orchestrate),
        _ => None,
    }
}

fn require_non_empty_string_arg(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
    max_bytes: usize,
) -> Result<String, ControlError> {
    let raw =
        args.get(key)
            .and_then(JsonValue::as_str)
            .ok_or_else(|| ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("`{key}` must be a string"),
            })?;
    if raw.trim().is_empty() {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` cannot be empty"),
        });
    }
    if raw.len() > max_bytes {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` exceeds maximum length of {max_bytes} bytes"),
        });
    }
    Ok(raw.to_string())
}

fn optional_string_arg(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
    max_bytes: usize,
) -> Result<Option<String>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > max_bytes {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("`{key}` exceeds maximum length of {max_bytes} bytes"),
                });
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` must be a string"),
        }),
    }
}

fn optional_i32_coord_arg(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<i32>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Integer(val)) => {
            i32::try_from(*val)
                .map(Some)
                .map_err(|_| ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("`{key}` out of coordinate range"),
                })
        }
        Some(JsonValue::Float(val)) if val.is_finite() => {
            let rounded = val.round();
            if rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("`{key}` out of coordinate range"),
                });
            }
            Ok(Some(rounded as i32))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` must be a finite number"),
        }),
    }
}

fn optional_bool_arg(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
    default: bool,
) -> Result<bool, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::Bool(val)) => Ok(*val),
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` must be a boolean"),
        }),
    }
}

fn optional_u64_arg(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<u64>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => val
            .as_u64()
            .map(Some)
            .ok_or_else(|| ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("`{key}` must be a non-negative integer"),
            }),
    }
}

fn parse_optional_session_id(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<Option<SessionId>, ControlError> {
    match args.get("session_id") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => {
            let raw = val.as_u64().ok_or_else(|| ControlError::InvalidParams {
                tool: tool.into(),
                message: "`session_id` must be a positive integer".into(),
            })?;
            if raw == 0 {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: "`session_id` must be greater than 0".into(),
                });
            }
            Ok(Some(SessionId::new(raw)))
        }
    }
}

fn json_property_schema(kind: &str, description: &str) -> JsonValue {
    let mut prop = BTreeMap::new();
    prop.insert("type".into(), JsonValue::String(kind.into()));
    prop.insert("description".into(), JsonValue::String(description.into()));
    JsonValue::Object(prop)
}

fn json_object_schema(properties: &[(&str, JsonValue)], required: &[&str]) -> JsonValue {
    let mut props_map = BTreeMap::new();
    for (name, schema) in properties {
        props_map.insert((*name).to_string(), schema.clone());
    }
    let mut obj = BTreeMap::new();
    obj.insert("type".into(), JsonValue::String("object".into()));
    obj.insert("properties".into(), JsonValue::Object(props_map));
    if !required.is_empty() {
        obj.insert(
            "required".into(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|key| JsonValue::String((*key).to_string()))
                    .collect(),
            ),
        );
    }
    obj.insert("additionalProperties".into(), JsonValue::Bool(false));
    JsonValue::Object(obj)
}

/// Parses and validates a `browser.*` tool call into a typed [`BrowserCommand`].
pub fn parse_browser_command(
    canonical: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<BrowserCommand, ControlError> {
    match canonical {
        "browser_navigate" => {
            let raw_url =
                require_non_empty_string_arg(canonical, args, "url", MAX_BROWSER_URL_BYTES)?;
            let url =
                validate_browser_url(&raw_url).map_err(|err| ControlError::InvalidParams {
                    tool: canonical.into(),
                    message: err.to_string(),
                })?;
            let session_id = parse_optional_session_id(canonical, args)?;
            let title = optional_string_arg(canonical, args, "title", 128)?;
            Ok(BrowserCommand::Navigate {
                url,
                session_id,
                title,
            })
        }
        "browser_reload" => Ok(BrowserCommand::Reload {
            session_id: parse_optional_session_id(canonical, args)?,
        }),
        "browser_back" => Ok(BrowserCommand::Back {
            session_id: parse_optional_session_id(canonical, args)?,
        }),
        "browser_forward" => Ok(BrowserCommand::Forward {
            session_id: parse_optional_session_id(canonical, args)?,
        }),
        "browser_click" => {
            let selector =
                optional_string_arg(canonical, args, "selector", MAX_BROWSER_SELECTOR_BYTES)?;
            let x = optional_i32_coord_arg(canonical, args, "x")?;
            let y = optional_i32_coord_arg(canonical, args, "y")?;
            if selector.is_none() && (x.is_none() || y.is_none()) {
                return Err(ControlError::InvalidParams {
                    tool: canonical.into(),
                    message: "provide either `selector` or both `x` and `y`".into(),
                });
            }
            Ok(BrowserCommand::Click { selector, x, y })
        }
        "browser_type" => {
            let text = args
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| ControlError::InvalidParams {
                    tool: canonical.into(),
                    message: "`text` must be a string".into(),
                })?;
            if text.len() > MAX_BROWSER_TYPE_TEXT_BYTES {
                return Err(ControlError::InvalidParams {
                    tool: canonical.into(),
                    message: format!(
                        "`text` exceeds maximum length of {MAX_BROWSER_TYPE_TEXT_BYTES} bytes"
                    ),
                });
            }
            let selector =
                optional_string_arg(canonical, args, "selector", MAX_BROWSER_SELECTOR_BYTES)?;
            let clear = optional_bool_arg(canonical, args, "clear", false)?;
            Ok(BrowserCommand::Type {
                text: text.to_string(),
                selector,
                clear,
            })
        }
        "browser_key" => {
            let code = require_non_empty_string_arg(canonical, args, "code", 64)?;
            let key = optional_string_arg(canonical, args, "key", 64)?;
            let duration_ms = optional_u64_arg(canonical, args, "duration_ms")?
                .unwrap_or(0)
                .min(MAX_BROWSER_KEY_DURATION_MS);
            Ok(BrowserCommand::Key {
                code,
                key,
                duration_ms,
            })
        }
        "browser_scroll" => {
            let selector =
                optional_string_arg(canonical, args, "selector", MAX_BROWSER_SELECTOR_BYTES)?;
            let x = optional_i32_coord_arg(canonical, args, "x")?;
            let y = optional_i32_coord_arg(canonical, args, "y")?;
            let delta_x = optional_i32_coord_arg(canonical, args, "delta_x")?.unwrap_or(0);
            let delta_y = optional_i32_coord_arg(canonical, args, "delta_y")?.unwrap_or(0);
            Ok(BrowserCommand::Scroll {
                selector,
                x,
                y,
                delta_x,
                delta_y,
            })
        }
        "browser_screenshot" => {
            let output = optional_string_arg(canonical, args, "output", 2048)?.map(PathBuf::from);
            let max_width = match optional_u64_arg(canonical, args, "max_width")? {
                Some(raw) => {
                    let clamped = u32::try_from(raw)
                        .unwrap_or(MAX_BROWSER_SCREENSHOT_WIDTH_PX)
                        .clamp(
                            MIN_BROWSER_SCREENSHOT_WIDTH_PX,
                            MAX_BROWSER_SCREENSHOT_WIDTH_PX,
                        );
                    Some(clamped)
                }
                None => None,
            };
            Ok(BrowserCommand::Screenshot { output, max_width })
        }
        "browser_dom_snapshot" => {
            let selector =
                optional_string_arg(canonical, args, "selector", MAX_BROWSER_SELECTOR_BYTES)?;
            let max_chars = optional_u64_arg(canonical, args, "max_chars")?
                .map(|raw| usize::try_from(raw).unwrap_or(MAX_DOM_SNAPSHOT_MAX_CHARS))
                .unwrap_or(DEFAULT_DOM_SNAPSHOT_MAX_CHARS)
                .clamp(1, MAX_DOM_SNAPSHOT_MAX_CHARS);
            Ok(BrowserCommand::DomSnapshot {
                selector,
                max_chars,
            })
        }
        "browser_console_logs" => {
            let level = match optional_string_arg(canonical, args, "level", 32)? {
                Some(raw) => Some(BrowserConsoleLevel::parse(&raw).ok_or_else(|| {
                    ControlError::InvalidParams {
                        tool: canonical.into(),
                        message: format!(
                            "unknown console level `{raw}` (expected debug, log, info, warn, or error)"
                        ),
                    }
                })?),
                None => None,
            };
            let limit = optional_u64_arg(canonical, args, "limit")?
                .map(|raw| usize::try_from(raw).unwrap_or(MAX_BROWSER_CONSOLE_LOGS))
                .unwrap_or(DEFAULT_BROWSER_LOG_LIMIT)
                .clamp(1, MAX_BROWSER_CONSOLE_LOGS);
            let clear = optional_bool_arg(canonical, args, "clear", false)?;
            Ok(BrowserCommand::ConsoleLogs {
                level,
                limit,
                clear,
            })
        }
        "browser_network_log" => {
            let limit = optional_u64_arg(canonical, args, "limit")?
                .map(|raw| usize::try_from(raw).unwrap_or(MAX_BROWSER_NETWORK_LOGS))
                .unwrap_or(DEFAULT_BROWSER_LOG_LIMIT)
                .clamp(1, MAX_BROWSER_NETWORK_LOGS);
            let clear = optional_bool_arg(canonical, args, "clear", false)?;
            Ok(BrowserCommand::NetworkLog { limit, clear })
        }
        "browser_eval_js" => {
            let expr =
                require_non_empty_string_arg(canonical, args, "expr", MAX_BROWSER_EVAL_JS_BYTES)?;
            Ok(BrowserCommand::EvalJs { expr })
        }
        _ => Err(ControlError::UnknownTool(canonical.into())),
    }
}

/// Builds a JSON MCP tool descriptor entry for `tools/list`.
fn browser_tool_definition(
    action: &str,
    description: &str,
    properties: &[(&str, JsonValue)],
    required: &[&str],
) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "name".into(),
        JsonValue::String(canonical_mcp_tool_name(action)),
    );
    map.insert("description".into(), JsonValue::String(description.into()));
    map.insert(
        "inputSchema".into(),
        json_object_schema(properties, required),
    );
    JsonValue::Object(map)
}

/// Returns MCP tool definitions for all Tier 1 `browser.*` tools filtered by `allow_orchestrate`.
pub fn browser_mcp_tool_definitions(allow_orchestrate: bool) -> Vec<JsonValue> {
    let mut tools = vec![
        browser_tool_definition(
            "browser_navigate",
            "Navigate the active Browser (WKWebView) session to a validated URL (opening a Browser session when none is active). Alias: `browser.navigate`.",
            &[
                (
                    "url",
                    json_property_schema(
                        "string",
                        "Destination URL (http://, https://, owo-ui://, owo-mux://, or owo-artifact://).",
                    ),
                ),
                (
                    "session_id",
                    json_property_schema("integer", "Optional existing Browser Session ID."),
                ),
                (
                    "title",
                    json_property_schema(
                        "string",
                        "Optional Sidebar title when opening a new Browser Session.",
                    ),
                ),
            ],
            &["url"],
        ),
        browser_tool_definition(
            "browser_reload",
            "Reload the active Browser (WKWebView) session. Alias: `browser.reload`.",
            &[(
                "session_id",
                json_property_schema("integer", "Optional target Browser Session ID."),
            )],
            &[],
        ),
        browser_tool_definition(
            "browser_back",
            "Navigate back in the active Browser (WKWebView) session history. Alias: `browser.back`.",
            &[(
                "session_id",
                json_property_schema("integer", "Optional target Browser Session ID."),
            )],
            &[],
        ),
        browser_tool_definition(
            "browser_forward",
            "Navigate forward in the active Browser (WKWebView) session history. Alias: `browser.forward`.",
            &[(
                "session_id",
                json_property_schema("integer", "Optional target Browser Session ID."),
            )],
            &[],
        ),
    ];

    if allow_orchestrate {
        tools.extend([
            browser_tool_definition(
                "browser_click",
                "Click an element by CSS selector or viewport (x, y) coordinates in the active Browser (WKWebView) session. Alias: `browser.click`.",
                &[
                    ("selector", json_property_schema("string", "CSS selector for the target element.")),
                    ("x", json_property_schema("number", "Viewport X coordinate in CSS pixels.")),
                    ("y", json_property_schema("number", "Viewport Y coordinate in CSS pixels.")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_type",
                "Type text into the focused element or a CSS selector in the active Browser (WKWebView) session. Alias: `browser.type`.",
                &[
                    ("text", json_property_schema("string", "Text to insert.")),
                    ("selector", json_property_schema("string", "Optional CSS selector to focus before typing.")),
                    ("clear", json_property_schema("boolean", "Clear existing value before typing.")),
                ],
                &["text"],
            ),
            browser_tool_definition(
                "browser_key",
                "Dispatch a keyboard keydown/keyup sequence with optional hold duration (ms) in the active Browser (WKWebView) session. Alias: `browser.key`.",
                &[
                    ("code", json_property_schema("string", "KeyboardEvent.code (e.g. Space, ArrowRight, KeyW).")),
                    ("key", json_property_schema("string", "Optional KeyboardEvent.key value.")),
                    ("duration_ms", json_property_schema("integer", "Optional hold duration in milliseconds (0..=5000).")),
                ],
                &["code"],
            ),
            browser_tool_definition(
                "browser_scroll",
                "Scroll the viewport or a CSS-selected container in the active Browser (WKWebView) session. Alias: `browser.scroll`.",
                &[
                    ("selector", json_property_schema("string", "Optional CSS selector for a scrollable element.")),
                    ("x", json_property_schema("number", "Optional absolute scroll X target.")),
                    ("y", json_property_schema("number", "Optional absolute scroll Y target.")),
                    ("delta_x", json_property_schema("number", "Relative horizontal scroll delta.")),
                    ("delta_y", json_property_schema("number", "Relative vertical scroll delta.")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_screenshot",
                "Capture a live PNG screenshot of the active Browser (WKWebView) viewport via WKWebView takeSnapshot. Alias: `browser.screenshot`.",
                &[
                    ("output", json_property_schema("string", "Optional PNG output file path.")),
                    ("max_width", json_property_schema("integer", "Optional maximum snapshot width in points (64..=3840).")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_dom_snapshot",
                "Capture a structured DOM and text snapshot of the active Browser (WKWebView) page. Alias: `browser.dom_snapshot`.",
                &[
                    ("selector", json_property_schema("string", "Optional root CSS selector.")),
                    ("max_chars", json_property_schema("integer", "Maximum text characters to return.")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_console_logs",
                "Read captured console.* log entries from the active Browser (WKWebView) session. Alias: `browser.console_logs`.",
                &[
                    ("level", json_property_schema("string", "Optional severity filter (debug, log, info, warn, error).")),
                    ("limit", json_property_schema("integer", "Maximum log entries to return (1..=512).")),
                    ("clear", json_property_schema("boolean", "Clear buffered console logs after reading.")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_network_log",
                "Read captured fetch/XHR network log entries from the active Browser (WKWebView) session. Alias: `browser.network_log`.",
                &[
                    ("limit", json_property_schema("integer", "Maximum network entries to return (1..=512).")),
                    ("clear", json_property_schema("boolean", "Clear buffered network logs after reading.")),
                ],
                &[],
            ),
            browser_tool_definition(
                "browser_eval_js",
                "Evaluate a JavaScript expression in the active Browser (WKWebView) session and return its JSON result. Alias: `browser.eval_js`.",
                &[("expr", json_property_schema("string", "JavaScript expression to evaluate."))],
                &["expr"],
            ),
        ]);
    }
    tools
}

fn reply_helper_js() -> &'static str {
    "const __reply = function(ok, val, err) { \
       if (typeof window.__owoBrowserReply === 'function') { \
         window.__owoBrowserReply(__reqId, ok, val, err); \
       } else if (window.ipc && typeof window.ipc.postMessage === 'function') { \
         window.ipc.postMessage(JSON.stringify({ __owo_browser: 'eval_result', req_id: __reqId, ok: !!ok, value: val === undefined ? null : val, error: err ? String(err) : null })); \
       } \
     };"
}

/// Builds the JS payload for `browser.click`.
pub fn build_browser_click_script(
    req_id: u64,
    selector: Option<&str>,
    x: Option<i32>,
    y: Option<i32>,
) -> String {
    let sel_json = selector
        .map(|s| JsonValue::String(s.to_string()).to_json_string())
        .unwrap_or_else(|| "null".to_string());
    let x_json = x.map_or_else(|| "null".to_string(), |v| format!("{v}"));
    let y_json = y.map_or_else(|| "null".to_string(), |v| format!("{v}"));
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} try {{ \
          const sel = {sel_json}; const x = {x_json}; const y = {y_json}; \
          const el = sel !== null ? document.querySelector(sel) : document.elementFromPoint(x, y); \
          if (!el) {{ __reply(false, null, sel !== null ? ('selector not found: ' + sel) : ('no element at (' + x + ', ' + y + ')')); return; }} \
          if (typeof el.scrollIntoView === 'function') el.scrollIntoView({{ block: 'center', inline: 'center' }}); \
          const r = el.getBoundingClientRect ? el.getBoundingClientRect() : {{ left: 0, top: 0, width: 0, height: 0 }}; \
          const cx = x !== null ? x : (r.left + r.width / 2); \
          const cy = y !== null ? y : (r.top + r.height / 2); \
          ['pointerdown', 'mousedown', 'pointerup', 'mouseup'].forEach(function(type) {{ \
            el.dispatchEvent(new MouseEvent(type, {{ bubbles: true, cancelable: true, clientX: cx, clientY: cy, button: 0 }})); \
          }}); \
          if (typeof el.focus === 'function') el.focus(); \
          if (typeof el.click === 'function') el.click(); \
          else el.dispatchEvent(new MouseEvent('click', {{ bubbles: true, cancelable: true, clientX: cx, clientY: cy, button: 0 }})); \
          __reply(true, {{ ok: true, tag: String(el.tagName || '').toLowerCase(), id: el.id || null, text: String(el.innerText || el.textContent || '').trim().slice(0, 200), rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }} }}, null); \
        }} catch (e) {{ __reply(false, null, e && e.message ? e.message : String(e)); }} }})();",
        reply = reply_helper_js()
    )
}

/// Builds the JS payload for `browser.type`.
pub fn build_browser_type_script(
    req_id: u64,
    text: &str,
    selector: Option<&str>,
    clear: bool,
) -> String {
    let text_json = JsonValue::String(text.to_string()).to_json_string();
    let sel_json = selector
        .map(|s| JsonValue::String(s.to_string()).to_json_string())
        .unwrap_or_else(|| "null".to_string());
    let clear_js = if clear { "true" } else { "false" };
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} try {{ \
          const sel = {sel_json}; const text = {text_json}; const clear = {clear_js}; \
          const el = sel !== null ? document.querySelector(sel) : (document.activeElement || document.body); \
          if (!el) {{ __reply(false, null, 'target element not found'); return; }} \
          if (typeof el.focus === 'function') el.focus(); \
          if ('value' in el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) {{ \
            el.value = clear ? text : (String(el.value || '') + text); \
          }} else if (el.isContentEditable) {{ \
            el.textContent = clear ? text : (String(el.textContent || '') + text); \
          }} else {{ \
            el.textContent = clear ? text : (String(el.textContent || '') + text); \
          }} \
          el.dispatchEvent(new Event('input', {{ bubbles: true }})); \
          el.dispatchEvent(new Event('change', {{ bubbles: true }})); \
          __reply(true, {{ ok: true, tag: String(el.tagName || '').toLowerCase(), length: text.length }}, null); \
        }} catch (e) {{ __reply(false, null, e && e.message ? e.message : String(e)); }} }})();",
        reply = reply_helper_js()
    )
}

/// Builds the JS payload for `browser.key`.
pub fn build_browser_key_script(
    req_id: u64,
    code: &str,
    key: Option<&str>,
    duration_ms: u64,
) -> String {
    let code_json = JsonValue::String(code.to_string()).to_json_string();
    let key_json = JsonValue::String(key.unwrap_or(code).to_string()).to_json_string();
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} try {{ \
          const code = {code_json}; const key = {key_json}; const duration = {duration_ms}; \
          const target = document.activeElement || document.body || window; \
          const init = {{ code: code, key: key, bubbles: true, cancelable: true }}; \
          target.dispatchEvent(new KeyboardEvent('keydown', init)); \
          const finish = function() {{ \
            target.dispatchEvent(new KeyboardEvent('keyup', init)); \
            __reply(true, {{ ok: true, code: code, key: key, duration_ms: duration }}, null); \
          }}; \
          if (duration > 0) setTimeout(finish, duration); else finish(); \
        }} catch (e) {{ __reply(false, null, e && e.message ? e.message : String(e)); }} }})();",
        reply = reply_helper_js()
    )
}

/// Builds the JS payload for `browser.scroll`.
pub fn build_browser_scroll_script(
    req_id: u64,
    selector: Option<&str>,
    x: Option<i32>,
    y: Option<i32>,
    delta_x: i32,
    delta_y: i32,
) -> String {
    let sel_json = selector
        .map(|s| JsonValue::String(s.to_string()).to_json_string())
        .unwrap_or_else(|| "null".to_string());
    let x_json = x.map_or_else(|| "null".to_string(), |v| format!("{v}"));
    let y_json = y.map_or_else(|| "null".to_string(), |v| format!("{v}"));
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} try {{ \
          const sel = {sel_json}; const x = {x_json}; const y = {y_json}; const dx = {delta_x}; const dy = {delta_y}; \
          if (sel !== null) {{ \
            const el = document.querySelector(sel); \
            if (!el) {{ __reply(false, null, 'selector not found: ' + sel); return; }} \
            if (x !== null || y !== null) el.scrollTo(x !== null ? x : el.scrollLeft, y !== null ? y : el.scrollTop); \
            else el.scrollBy(dx, dy); \
            __reply(true, {{ ok: true, scroll_x: el.scrollLeft, scroll_y: el.scrollTop }}, null); \
          }} else {{ \
            if (x !== null || y !== null) window.scrollTo(x !== null ? x : window.scrollX, y !== null ? y : window.scrollY); \
            else window.scrollBy(dx, dy); \
            __reply(true, {{ ok: true, scroll_x: window.scrollX, scroll_y: window.scrollY }}, null); \
          }} \
        }} catch (e) {{ __reply(false, null, e && e.message ? e.message : String(e)); }} }})();",
        reply = reply_helper_js()
    )
}

/// Builds the JS payload for `browser.dom_snapshot`.
pub fn build_browser_dom_snapshot_script(
    req_id: u64,
    selector: Option<&str>,
    max_chars: usize,
) -> String {
    let sel_json = selector
        .map(|s| JsonValue::String(s.to_string()).to_json_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} try {{ \
          const sel = {sel_json}; const maxChars = {max_chars}; \
          const root = sel !== null ? document.querySelector(sel) : (document.body || document.documentElement); \
          if (!root) {{ __reply(false, null, 'root element not found'); return; }} \
          const text = String(root.innerText || root.textContent || '').trim().slice(0, maxChars); \
          const interactive = Array.prototype.slice.call(root.querySelectorAll('a,button,input,textarea,select,[role=\"button\"],[onclick]'), 0, 128).map(function(el) {{ \
            const r = el.getBoundingClientRect ? el.getBoundingClientRect() : {{ left: 0, top: 0, width: 0, height: 0 }}; \
            return {{ tag: String(el.tagName || '').toLowerCase(), id: el.id || null, role: el.getAttribute && el.getAttribute('role') || null, text: String(el.innerText || el.value || el.getAttribute && el.getAttribute('aria-label') || '').trim().slice(0, 120), href: el.href || null, rect: {{ x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) }} }}; \
          }}); \
          __reply(true, {{ url: String(location.href || ''), title: String(document.title || ''), ready_state: String(document.readyState || ''), viewport: {{ width: window.innerWidth || 0, height: window.innerHeight || 0 }}, text: text, interactive: interactive }}, null); \
        }} catch (e) {{ __reply(false, null, e && e.message ? e.message : String(e)); }} }})();",
        reply = reply_helper_js()
    )
}

/// Builds the JS payload for `browser.eval_js`.
pub fn build_browser_eval_js_script(req_id: u64, expr: &str) -> String {
    let expr_json = JsonValue::String(expr.to_string()).to_json_string();
    format!(
        "(function(){{ const __reqId = {req_id}; {reply} \
          Promise.resolve().then(function() {{ return (0, eval)({expr_json}); }}).then(function(res) {{ \
            let normalized = res; \
            if (typeof normalized === 'undefined') normalized = null; \
            else if (typeof normalized === 'bigint') normalized = normalized.toString(); \
            else if (typeof normalized === 'function' || typeof normalized === 'symbol') normalized = String(normalized); \
            __reply(true, {{ result: normalized }}, null); \
          }}, function(err) {{ \
            __reply(false, null, err && err.message ? err.message : String(err)); \
          }}); \
        }})();",
        reply = reply_helper_js()
    )
}
