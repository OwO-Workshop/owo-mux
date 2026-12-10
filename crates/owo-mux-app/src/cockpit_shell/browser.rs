//! Unified Browser (`WKWebView`) session actions and Tier 1 `browser.*` control RPC execution.

use super::*;
use owo_mux_core::{
    BrowserCommand, build_browser_click_script, build_browser_dom_snapshot_script,
    build_browser_eval_js_script, build_browser_key_script, build_browser_scroll_script,
    build_browser_type_script, encode_base64, session_id_to_json,
};

/// Default timeout in milliseconds for `browser.*` JavaScript evaluation replies.
const BROWSER_EVAL_TIMEOUT_MS: u64 = 8_000;
/// Polling step in milliseconds while awaiting an async `browser.*` JS reply on the background executor.
const BROWSER_EVAL_POLL_STEP_MS: u64 = 15;
/// Maximum raw PNG byte count returned inline as base64 in `browser.screenshot` (stays below 1 MiB socket cap).
const MAX_INLINE_BROWSER_SCREENSHOT_PNG_BYTES: usize = 600 * 1024;

impl CockpitShell {
    /// Opens or focuses a unified Browser (`WKWebView`) Session for validated `url`, ensuring the
    /// right-hand Coupled Agent Driver drawer is visible.
    pub(super) fn open_browser_session(
        &mut self,
        url: String,
        session_id: Option<SessionId>,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(SessionId, bool), CoreError> {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let (target_id, created) = if let Some(id) = session_id {
            let validated = self.runtime.set_browser_session_url(id, url)?;
            let _ = validated;
            self.runtime.focus_session(id)?;
            (id, false)
        } else if let Some(active_id) = previous_active
            && self.runtime.controller().browser_url(active_id).is_some()
        {
            self.runtime.set_browser_session_url(active_id, url)?;
            (active_id, false)
        } else {
            self.runtime.open_browser_session(url, title)?
        };
        if self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_none()
        {
            let _ = self.runtime.toggle_right_drawer();
        }
        self.sync_center_stage_to_active_session(cx);
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::RIGHT_DRAWER)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
        Ok((target_id, created))
    }

    /// Executes one validated Tier 1 `browser.*` control command against the live Center Stage `WKWebView`.
    pub(super) fn execute_control_browser_command(
        &mut self,
        command: BrowserCommand,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        match command {
            BrowserCommand::Navigate {
                url,
                session_id,
                title,
            } => {
                let res = self
                    .open_browser_session(url.clone(), session_id, title, cx)
                    .map(|(id, created)| {
                        let mut out = BTreeMap::new();
                        out.insert("ok".into(), JsonValue::Bool(true));
                        out.insert("session_id".into(), session_id_to_json(id));
                        out.insert("created".into(), JsonValue::Bool(created));
                        out.insert("url".into(), JsonValue::String(url));
                        out.insert(
                            "center_view".into(),
                            self.center_webview.active_view().to_json(),
                        );
                        out.insert(
                            "coupled_driver_active".into(),
                            JsonValue::Bool(!self.center_webview.is_terminal()),
                        );
                        JsonValue::Object(out)
                    })
                    .map_err(ControlError::Core);
                let _ = reply.send(res);
            }
            BrowserCommand::Reload { session_id } => {
                if let Some(id) = session_id {
                    if let Err(err) = self.runtime.focus_session(id) {
                        let _ = reply.send(Err(ControlError::Core(err)));
                        return;
                    }
                    self.sync_center_stage_to_active_session(cx);
                }
                let res = self
                    .center_webview
                    .reload()
                    .map(|()| control_ok_payload("action", "browser_reload"))
                    .map_err(ControlError::Core);
                let _ = reply.send(res);
            }
            BrowserCommand::Back { session_id } => {
                if let Some(id) = session_id {
                    if let Err(err) = self.runtime.focus_session(id) {
                        let _ = reply.send(Err(ControlError::Core(err)));
                        return;
                    }
                    self.sync_center_stage_to_active_session(cx);
                }
                let res = self
                    .center_webview
                    .go_back()
                    .map(|()| control_ok_payload("action", "browser_back"))
                    .map_err(ControlError::Core);
                let _ = reply.send(res);
            }
            BrowserCommand::Forward { session_id } => {
                if let Some(id) = session_id {
                    if let Err(err) = self.runtime.focus_session(id) {
                        let _ = reply.send(Err(ControlError::Core(err)));
                        return;
                    }
                    self.sync_center_stage_to_active_session(cx);
                }
                let res = self
                    .center_webview
                    .go_forward()
                    .map(|()| control_ok_payload("action", "browser_forward"))
                    .map_err(ControlError::Core);
                let _ = reply.send(res);
            }
            BrowserCommand::ConsoleLogs {
                level,
                limit,
                clear,
            } => {
                let entries = self.center_webview.query_console_logs(level, limit, clear);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "logs".into(),
                    JsonValue::Array(entries.iter().map(|e| e.to_json()).collect()),
                );
                let _ = reply.send(Ok(JsonValue::Object(out)));
            }
            BrowserCommand::NetworkLog { limit, clear } => {
                let entries = self.center_webview.query_network_log(limit, clear);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "requests".into(),
                    JsonValue::Array(entries.iter().map(|e| e.to_json()).collect()),
                );
                let _ = reply.send(Ok(JsonValue::Object(out)));
            }
            BrowserCommand::Click { selector, x, y } => {
                self.dispatch_async_browser_eval(
                    move |req_id| build_browser_click_script(req_id, selector.as_deref(), x, y),
                    BROWSER_EVAL_TIMEOUT_MS,
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::Type {
                text,
                selector,
                clear,
            } => {
                self.dispatch_async_browser_eval(
                    move |req_id| {
                        build_browser_type_script(req_id, &text, selector.as_deref(), clear)
                    },
                    BROWSER_EVAL_TIMEOUT_MS,
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::Key {
                code,
                key,
                duration_ms,
            } => {
                self.dispatch_async_browser_eval(
                    move |req_id| {
                        build_browser_key_script(req_id, &code, key.as_deref(), duration_ms)
                    },
                    BROWSER_EVAL_TIMEOUT_MS.saturating_add(duration_ms),
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::Scroll {
                selector,
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.dispatch_async_browser_eval(
                    move |req_id| {
                        build_browser_scroll_script(
                            req_id,
                            selector.as_deref(),
                            x,
                            y,
                            delta_x,
                            delta_y,
                        )
                    },
                    BROWSER_EVAL_TIMEOUT_MS,
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::DomSnapshot {
                selector,
                max_chars,
            } => {
                self.dispatch_async_browser_eval(
                    move |req_id| {
                        build_browser_dom_snapshot_script(req_id, selector.as_deref(), max_chars)
                    },
                    BROWSER_EVAL_TIMEOUT_MS,
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::EvalJs { expr } => {
                self.dispatch_async_browser_eval(
                    move |req_id| build_browser_eval_js_script(req_id, &expr),
                    BROWSER_EVAL_TIMEOUT_MS,
                    reply,
                    timed_out,
                    cx,
                );
            }
            BrowserCommand::Screenshot { output, max_width } => {
                let reply_cb = reply.clone();
                let capture_res = self.center_webview.capture_webview_png(
                    max_width,
                    Box::new(move |result| {
                        if timed_out.load(Ordering::SeqCst) {
                            return;
                        }
                        let payload = match result {
                            Ok((png_bytes, width, height)) => {
                                let byte_len = png_bytes.len();
                                let mut out = BTreeMap::new();
                                out.insert("ok".into(), JsonValue::Bool(true));
                                out.insert("width".into(), JsonValue::Integer(i64::from(width)));
                                out.insert("height".into(), JsonValue::Integer(i64::from(height)));
                                out.insert("bytes".into(), JsonValue::Integer(byte_len as i64));
                                if let Some(path) = output {
                                    if let Some(parent) = path.parent()
                                        && !parent.as_os_str().is_empty()
                                    {
                                        let _ = std::fs::create_dir_all(parent);
                                    }
                                    match std::fs::write(&path, &png_bytes) {
                                        Ok(()) => {
                                            out.insert(
                                                "path".into(),
                                                JsonValue::String(
                                                    path.to_string_lossy().into_owned(),
                                                ),
                                            );
                                            Ok(JsonValue::Object(out))
                                        }
                                        Err(err) => Err(ControlError::ExecutionFailed(format!(
                                            "failed to write browser screenshot to {}: {err}",
                                            path.display()
                                        ))),
                                    }
                                } else if byte_len <= MAX_INLINE_BROWSER_SCREENSHOT_PNG_BYTES {
                                    out.insert(
                                        "png_base64".into(),
                                        JsonValue::String(encode_base64(&png_bytes)),
                                    );
                                    Ok(JsonValue::Object(out))
                                } else {
                                    Err(ControlError::ExecutionFailed(format!(
                                        "browser screenshot ({byte_len} bytes) exceeds inline cap; pass `output` path or smaller `max_width`"
                                    )))
                                }
                            }
                            Err(err) => Err(ControlError::Core(err)),
                        };
                        let _ = reply_cb.send(payload);
                    }),
                );
                if let Err(err) = capture_res {
                    let _ = reply.send(Err(ControlError::Core(err)));
                }
            }
        }
    }

    /// Evaluates a `browser.*` JS action and awaits its IPC completion without blocking the GPUI thread.
    fn dispatch_async_browser_eval(
        &mut self,
        build_script: impl FnOnce(u64) -> String,
        timeout_ms: u64,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let (req_id, rx) = match self.center_webview.eval_browser_script(build_script) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        cx.spawn(async move |this, cx| {
            loop {
                if timed_out.load(Ordering::SeqCst) {
                    let _ = this.update(cx, |shell, _| {
                        shell.center_webview.cancel_pending_eval(req_id);
                    });
                    return;
                }
                match rx.try_recv() {
                    Ok(Ok(value)) => {
                        let _ = reply.send(Ok(value));
                        return;
                    }
                    Ok(Err(err_msg)) => {
                        let _ = reply.send(Err(ControlError::ExecutionFailed(err_msg)));
                        return;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let _ = reply.send(Err(ControlError::ExecutionFailed(
                            "browser JS evaluation channel closed before reply".into(),
                        )));
                        return;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        if Instant::now() >= deadline {
                            let _ = this.update(cx, |shell, _| {
                                shell.center_webview.cancel_pending_eval(req_id);
                            });
                            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                                "browser JS evaluation timed out after {timeout_ms}ms"
                            ))));
                            return;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(BROWSER_EVAL_POLL_STEP_MS))
                            .await;
                    }
                }
            }
        })
        .detach();
    }
}
