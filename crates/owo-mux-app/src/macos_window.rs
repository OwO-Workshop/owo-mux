//! macOS AppKit window geometry, borderless full-screen, external app activation,
//! workspace notification observers, and zero-polling `StageRectHub` pub/sub.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use gpui::Window;
use owo_mux_core::{ExternalAppTarget, SessionId, StageRectSnapshot};
#[cfg(target_os = "macos")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::wakeup::WakeupSignal;

/// Logical macOS screen rectangle in AppKit/Cocoa bottom-left global coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CocoaRect {
    /// Left edge in logical Cocoa screen points.
    pub x: f64,
    /// Bottom edge in logical Cocoa screen points (`+Y` upward from primary display bottom).
    pub y: f64,
    /// Width in logical points.
    pub width: f64,
    /// Height in logical points.
    pub height: f64,
}

/// Center-stage rectangle in GPUI window-local top-left logical coordinates (`+Y` downward).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StageLocalBounds {
    /// Left offset from the window content view's left edge in logical points.
    pub x: f32,
    /// Top offset from the window content view's top edge in logical points.
    pub y: f32,
    /// Width of the center stage in logical points.
    pub width: f32,
    /// Height of the center stage in logical points.
    pub height: f32,
}

/// Global top-left logical macOS screen rectangle matching CoreGraphics `CGWindow` display coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TopLeftScreenRect {
    /// Left edge in global top-left logical screen points.
    pub x: i32,
    /// Top edge in global top-left logical screen points (`+Y` downward from primary display top).
    pub y: i32,
    /// Width in logical points.
    pub width: u32,
    /// Height in logical points.
    pub height: u32,
}

/// Identity of the currently frontmost macOS application reported by `NSWorkspace`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FrontmostAppInfo {
    /// Positive OS process identifier of the frontmost app, when available.
    pub pid: Option<u32>,
    /// macOS bundle identifier of the frontmost app, when available.
    pub bundle_id: Option<String>,
}

/// Snapshot of the main OwO Mux `NSWindow`'s content geometry, visibility, and native full-screen flag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowStageMetrics {
    /// Cocoa bottom-left screen rectangle of the `NSWindow`'s content view (`contentRectForFrameRect`).
    pub content_cocoa_frame: CocoaRect,
    /// Logical height of the primary macOS display (`NSScreen::screens()[0].frame.size.height`).
    pub primary_screen_height: f64,
    /// `true` when the OwO Mux window is visible (not hidden or miniaturized).
    pub mux_visible: bool,
    /// `true` strictly when macOS native green-button Full Screen (`NSWindowStyleMask::FullScreen`) is active.
    pub native_fullscreen: bool,
}

/// Saved AppKit window state restored when exiting non-native borderless full screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderlessFullScreenState {
    /// Window frame saved before entering borderless full screen.
    pub saved_frame: CocoaRect,
    /// Raw `NSWindowStyleMask` bitfield saved before entering borderless full screen.
    pub saved_style_mask: usize,
    /// Saved `titlebarAppearsTransparent` flag.
    pub saved_titlebar_transparent: bool,
    /// Raw `NSWindowTitleVisibility` value saved before entering borderless full screen.
    pub saved_title_visibility: isize,
    /// Saved `hasShadow` flag.
    pub saved_has_shadow: bool,
    /// Saved `isHidden` state of `NSWindowButton::CloseButton`.
    pub saved_close_button_hidden: bool,
    /// Saved `isHidden` state of `NSWindowButton::MiniaturizeButton`.
    pub saved_miniaturize_button_hidden: bool,
    /// Saved `isHidden` state of `NSWindowButton::ZoomButton`.
    pub saved_zoom_button_hidden: bool,
}

/// Converts an AppKit `NSWindow.windowNumber` (`NSInteger`) into a valid positive CoreGraphics `CGWindowID` (`u32`).
///
/// AppKit returns `<= 0` before a window has window-server backing; negative, zero, and values exceeding `u32::MAX`
/// return `None`.
pub fn validate_cg_window_id(window_number: isize) -> Option<u32> {
    u32::try_from(window_number).ok().filter(|&id| id > 0)
}

/// Rounds and clamps a finite `f64` coordinate into `i32`, returning `0` for non-finite inputs.
fn finite_round_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Rounds and clamps a finite non-negative `f64` dimension into `u32`, returning `0` for non-finite or negative inputs.
fn finite_round_u32(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    value.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// Converts a Cocoa bottom-left `NSWindow` content frame, primary display height, and GPUI local
/// center-stage bounds into global top-left logical macOS screen coordinates (`CGWindow`).
pub fn cocoa_window_and_stage_to_top_left_screen_rect(
    window_content_cocoa_frame: CocoaRect,
    primary_screen_height: f64,
    stage_local: StageLocalBounds,
) -> TopLeftScreenRect {
    let content_top =
        primary_screen_height - (window_content_cocoa_frame.y + window_content_cocoa_frame.height);
    let global_x = window_content_cocoa_frame.x + f64::from(stage_local.x);
    let global_y = content_top + f64::from(stage_local.y);
    TopLeftScreenRect {
        x: finite_round_i32(global_x),
        y: finite_round_i32(global_y),
        width: finite_round_u32(f64::from(stage_local.width)),
        height: finite_round_u32(f64::from(stage_local.height)),
    }
}

/// Computes `mux_frontmost` for a Session: `true` when OwO Mux OR the registered external app
/// (`pid` or `bundle_id`) is frontmost; `false` when any other macOS app is frontmost.
pub fn compute_mux_frontmost(
    frontmost: &FrontmostAppInfo,
    mux_pid: u32,
    window_is_active: bool,
    target: Option<&ExternalAppTarget>,
) -> bool {
    if frontmost.pid.is_none() && frontmost.bundle_id.is_none() {
        return window_is_active;
    }
    if frontmost.pid == Some(mux_pid) {
        return true;
    }
    if let Some(ext) = target {
        if ext.pid.is_some() && ext.pid == frontmost.pid {
            return true;
        }
        if let (Some(target_bundle), Some(front_bundle)) =
            (ext.bundle_id.as_deref(), frontmost.bundle_id.as_deref())
            && target_bundle.eq_ignore_ascii_case(front_bundle)
        {
            return true;
        }
    }
    false
}

/// Active `watch-stage` subscriber registered in `StageRectHub`.
struct StageSubscriber {
    /// Monotonic subscriber identifier used for RAII unsubscribe on drop.
    id: u64,
    /// Target Session identifier being watched.
    session_id: SessionId,
    /// `true` when the watched Session carried an `ExternalAppTarget` at subscription time.
    watched_external_app: bool,
    /// Last snapshot delivered to this subscriber for strict change deduplication.
    last_sent: StageRectSnapshot,
    /// Channel carrying changed snapshots (`Some`) or clean stream termination (`None`).
    tx: mpsc::Sender<Option<StageRectSnapshot>>,
    /// Optional non-blocking pipe write descriptor poked with 1 byte to wake `poll(2)` immediately.
    wake_fd: Option<i32>,
}

/// Synchronized state owned by `StageRectHub`.
struct StageRectHubState {
    /// OwO Mux process identifier for `mux_frontmost` comparison.
    mux_pid: u32,
    /// Latest GPUI window activation flag (fallback when OS frontmost info is absent).
    window_is_active: bool,
    /// Latest AppKit window geometry, visibility, and native full-screen metrics.
    window_metrics: Option<WindowStageMetrics>,
    /// Latest GPUI center-stage local bounds within the window content view.
    stage_local: StageLocalBounds,
    /// Latest OS frontmost application reported by `NSWorkspace`.
    frontmost: FrontmostAppInfo,
    /// Currently selected Session in `CockpitController`.
    active_session_id: Option<SessionId>,
    /// Map of every live Session ID to its optional `ExternalAppTarget`.
    sessions: HashMap<SessionId, Option<ExternalAppTarget>>,
    /// Next monotonic subscriber identifier.
    next_sub_id: u64,
    /// Active zero-polling `watch-stage` subscribers.
    subscribers: Vec<StageSubscriber>,
    /// Set to `true` on shutdown so new subscriptions fail cleanly.
    closed: bool,
}

impl StageRectHubState {
    /// Computes the current `StageRectSnapshot` for `session_id`, or `None` if `session_id` is absent.
    fn compute_snapshot(&self, session_id: SessionId) -> Option<StageRectSnapshot> {
        let target = self.sessions.get(&session_id)?;
        let selected = self.active_session_id == Some(session_id);
        let (rect, mux_visible, native_fullscreen) = match self.window_metrics {
            Some(metrics) => (
                cocoa_window_and_stage_to_top_left_screen_rect(
                    metrics.content_cocoa_frame,
                    metrics.primary_screen_height,
                    self.stage_local,
                ),
                metrics.mux_visible,
                metrics.native_fullscreen,
            ),
            None => (
                TopLeftScreenRect {
                    x: finite_round_i32(f64::from(self.stage_local.x)),
                    y: finite_round_i32(f64::from(self.stage_local.y)),
                    width: finite_round_u32(f64::from(self.stage_local.width)),
                    height: finite_round_u32(f64::from(self.stage_local.height)),
                },
                true,
                false,
            ),
        };
        let mux_frontmost = compute_mux_frontmost(
            &self.frontmost,
            self.mux_pid,
            self.window_is_active,
            target.as_ref(),
        );
        Some(StageRectSnapshot {
            session_id,
            selected,
            mux_visible,
            mux_frontmost,
            native_fullscreen,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
    }

    /// Recomputes snapshots for every active subscriber and pushes strictly on state/rect changes.
    fn notify_subscribers(&mut self) {
        let mut idx = 0usize;
        while idx < self.subscribers.len() {
            let session_id = self.subscribers[idx].session_id;
            let released_external_app = self.subscribers[idx].watched_external_app
                && self.sessions.get(&session_id).is_some_and(Option::is_none);
            if released_external_app {
                if let Some(mut next_snapshot) = self.compute_snapshot(session_id) {
                    next_snapshot.selected = false;
                    if next_snapshot != self.subscribers[idx].last_sent {
                        let _ = self.subscribers[idx].tx.send(Some(next_snapshot));
                    }
                }
                let removed = self.subscribers.swap_remove(idx);
                let _ = removed.tx.send(None);
                if let Some(fd) = removed.wake_fd {
                    poke_wake_fd(fd);
                }
                continue;
            }
            match self.compute_snapshot(session_id) {
                Some(next_snapshot) => {
                    if next_snapshot != self.subscribers[idx].last_sent {
                        self.subscribers[idx].last_sent = next_snapshot;
                        let wake_fd = self.subscribers[idx].wake_fd;
                        if self.subscribers[idx].tx.send(Some(next_snapshot)).is_err() {
                            self.subscribers.swap_remove(idx);
                            continue;
                        }
                        if let Some(fd) = wake_fd {
                            poke_wake_fd(fd);
                        }
                    }
                    idx += 1;
                }
                None => {
                    let removed = self.subscribers.swap_remove(idx);
                    let _ = removed.tx.send(None);
                    if let Some(fd) = removed.wake_fd {
                        poke_wake_fd(fd);
                    }
                }
            }
        }
    }
}

/// Writes one non-blocking wake byte to a self-pipe descriptor so `poll(2)` wakes immediately.
#[cfg(unix)]
fn poke_wake_fd(fd: i32) {
    unsafe extern "C" {
        fn write(fildes: std::ffi::c_int, buf: *const std::ffi::c_void, nbyte: usize) -> isize;
    }
    let byte: u8 = 1;
    let _ = unsafe { write(fd, (&byte as *const u8).cast::<std::ffi::c_void>(), 1) };
}

/// Non-Unix no-op stub for self-pipe wakeups.
#[cfg(not(unix))]
fn poke_wake_fd(_fd: i32) {}

/// RAII subscription handle for `watch-stage`, removing itself from `StageRectHub` on drop.
pub struct StageSubscription {
    /// Subscriber identifier registered inside `hub`.
    id: u64,
    /// Shared hub to unsubscribe from on drop.
    hub: Arc<StageRectHub>,
    /// Event receiver yielding changed snapshots (`Some`) or stream end (`None`).
    rx: mpsc::Receiver<Option<StageRectSnapshot>>,
}

impl StageSubscription {
    /// Blocks until the next changed `StageRectSnapshot` arrives (`None` on session close or shutdown).
    pub fn recv(&self) -> Option<StageRectSnapshot> {
        self.rx.recv().ok().flatten()
    }

    /// Attempts to dequeue a pending snapshot without blocking.
    pub fn try_recv(&self) -> Result<Option<StageRectSnapshot>, mpsc::TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for StageSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

/// Thread-safe, zero-polling pub/sub hub backing `stage-rect` and `watch-stage` over `control.sock`.
pub struct StageRectHub {
    /// Synchronized cockpit geometry, session registry, and active subscriber list.
    state: Mutex<StageRectHubState>,
    /// Optional coalescing wakeup signal fired when an external app terminates or disconnects `watch-stage`.
    lifecycle_wakeup: Option<WakeupSignal>,
}

impl StageRectHub {
    /// Creates an empty `StageRectHub` bound to OwO Mux's process ID `mux_pid`.
    pub fn new(mux_pid: u32) -> Self {
        Self::new_with_wakeup(mux_pid, None)
    }

    /// Creates an empty `StageRectHub` bound to `mux_pid` with an optional external-app lifecycle wakeup signal.
    pub fn new_with_wakeup(mux_pid: u32, lifecycle_wakeup: Option<WakeupSignal>) -> Self {
        Self {
            state: Mutex::new(StageRectHubState {
                mux_pid,
                window_is_active: true,
                window_metrics: None,
                stage_local: StageLocalBounds::default(),
                frontmost: FrontmostAppInfo::default(),
                active_session_id: None,
                sessions: HashMap::new(),
                next_sub_id: 1,
                subscribers: Vec::new(),
                closed: false,
            }),
            lifecycle_wakeup,
        }
    }

    /// Signals `lifecycle_wakeup` when at least one Session currently tracks an external desktop app.
    pub fn signal_external_app_lifecycle_wakeup(&self) {
        let Some(wakeup) = &self.lifecycle_wakeup else {
            return;
        };
        let has_external = self.lock_state().sessions.values().any(Option::is_some);
        if has_external {
            wakeup.signal();
        }
    }

    /// Acquires the inner state lock, recovering gracefully from poisoning.
    fn lock_state(&self) -> std::sync::MutexGuard<'_, StageRectHubState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Computes a point-in-time `StageRectSnapshot` for `session_id`, or `None` if unknown.
    pub fn snapshot(&self, session_id: SessionId) -> Option<StageRectSnapshot> {
        let state = self.lock_state();
        state.compute_snapshot(session_id)
    }

    /// Registers a zero-polling subscriber for `session_id` and returns `(subscription, initial_snapshot)`.
    ///
    /// Returns `None` if the hub is shut down or `session_id` does not exist.
    pub fn subscribe(
        self: &Arc<Self>,
        session_id: SessionId,
        wake_fd: Option<i32>,
    ) -> Option<(StageSubscription, StageRectSnapshot)> {
        let mut state = self.lock_state();
        if state.closed {
            return None;
        }
        let watched_external_app = state.sessions.get(&session_id).is_some_and(Option::is_some);
        let initial = state.compute_snapshot(session_id)?;
        let id = state.next_sub_id;
        state.next_sub_id = state.next_sub_id.saturating_add(1);
        let (tx, rx) = mpsc::channel();
        state.subscribers.push(StageSubscriber {
            id,
            session_id,
            watched_external_app,
            last_sent: initial,
            tx,
            wake_fd,
        });
        Some((
            StageSubscription {
                id,
                hub: Arc::clone(self),
                rx,
            },
            initial,
        ))
    }

    /// Removes subscriber `id` immediately and wakes external-app PID checks if it watched an external app.
    fn unsubscribe(&self, id: u64) {
        let should_wake = {
            let mut state = self.lock_state();
            if let Some(pos) = state.subscribers.iter().position(|sub| sub.id == id) {
                let removed = state.subscribers.swap_remove(pos);
                removed.watched_external_app && state.sessions.values().any(Option::is_some)
            } else {
                false
            }
        };
        if should_wake && let Some(wakeup) = &self.lifecycle_wakeup {
            wakeup.signal();
        }
    }

    /// Returns the count of currently attached `watch-stage` subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.lock_state().subscribers.len()
    }

    /// Returns a cloned copy of the tracked `ExternalAppTarget` for `session_id`, when present.
    pub fn external_app_target(&self, session_id: SessionId) -> Option<ExternalAppTarget> {
        self.lock_state()
            .sessions
            .get(&session_id)
            .and_then(Clone::clone)
    }

    /// Replaces the tracked session map and active session ID, notifying changed or closed watchers.
    pub fn update_sessions<I>(&self, active_session_id: Option<SessionId>, sessions: I)
    where
        I: IntoIterator<Item = (SessionId, Option<ExternalAppTarget>)>,
    {
        let mut state = self.lock_state();
        state.active_session_id = active_session_id;
        state.sessions = sessions.into_iter().collect();
        state.notify_subscribers();
    }

    /// Updates GPUI center-stage local bounds and notifies watchers if global rect changed.
    pub fn update_stage_local_bounds(&self, bounds: StageLocalBounds) {
        let mut state = self.lock_state();
        if state.stage_local == bounds {
            return;
        }
        state.stage_local = bounds;
        state.notify_subscribers();
    }

    /// Updates AppKit window metrics (`content_cocoa_frame`, `primary_screen_height`, `mux_visible`, `native_fullscreen`).
    pub fn update_window_metrics(&self, metrics: WindowStageMetrics) {
        let mut state = self.lock_state();
        if state.window_metrics == Some(metrics) {
            return;
        }
        state.window_metrics = Some(metrics);
        state.notify_subscribers();
    }

    /// Updates GPUI window activation flag (used as fallback when OS frontmost info is absent).
    pub fn update_window_active(&self, active: bool) {
        let mut state = self.lock_state();
        if state.window_is_active == active {
            return;
        }
        state.window_is_active = active;
        state.notify_subscribers();
    }

    /// Updates the OS frontmost application reported by `NSWorkspace`.
    pub fn update_frontmost(&self, frontmost: FrontmostAppInfo) {
        let mut state = self.lock_state();
        if state.frontmost == frontmost {
            return;
        }
        state.frontmost = frontmost;
        state.notify_subscribers();
    }

    /// Atomically updates both AppKit window metrics and OS frontmost app info, pushing at most one notification per subscriber.
    pub fn update_window_and_frontmost(
        &self,
        metrics: Option<WindowStageMetrics>,
        frontmost: FrontmostAppInfo,
    ) {
        let mut state = self.lock_state();
        let mut changed = false;
        if let Some(next_metrics) = metrics
            && state.window_metrics != Some(next_metrics)
        {
            state.window_metrics = Some(next_metrics);
            changed = true;
        }
        if state.frontmost != frontmost {
            state.frontmost = frontmost;
            changed = true;
        }
        if changed {
            state.notify_subscribers();
        }
    }

    /// Closes the hub and wakes every active subscriber to exit cleanly.
    pub fn shutdown(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        for subscriber in state.subscribers.drain(..) {
            let _ = subscriber.tx.send(None);
            if let Some(fd) = subscriber.wake_fd {
                poke_wake_fd(fd);
            }
        }
    }
}

/// Extracts the macOS CoreGraphics `CGWindowID` (`NSWindow.windowNumber`) for a realized GPUI `Window`.
///
/// Returns `None` on non-macOS targets, before AppKit realizes the window server surface, or if the
/// raw handle is unavailable.
pub fn cg_window_id_from_window(window: &Window) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let window_handle = HasWindowHandle::window_handle(window).ok()?;
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => {
                macos_ffi::cg_window_id_from_ns_view(appkit_handle.ns_view.as_ptr())
            }
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}

/// Restores AppKit `NSWindow.firstResponder` to `window`'s GPUI `NSView` when it has drifted onto a
/// child `WKWebView`, sheet, or window object, returning `true` when the GPUI view is first responder.
pub fn ensure_window_first_responder(window: &Window) -> bool {
    #[cfg(target_os = "macos")]
    {
        let Ok(window_handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => {
                ensure_window_first_responder_from_ns_view(appkit_handle.ns_view.as_ptr())
            }
            _ => false,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        false
    }
}

/// Restores AppKit `NSWindow.firstResponder` to `ns_view` when it is not already first responder.
pub fn ensure_window_first_responder_from_ns_view(ns_view: *mut std::ffi::c_void) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::ensure_window_first_responder_from_ns_view(ns_view)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ns_view;
        false
    }
}

/// Queries live AppKit window geometry, visibility, and native full-screen state for a realized GPUI `Window`.
pub fn query_window_stage_metrics(window: &Window) -> Option<WindowStageMetrics> {
    #[cfg(target_os = "macos")]
    {
        let window_handle = HasWindowHandle::window_handle(window).ok()?;
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => {
                macos_ffi::query_window_stage_metrics_from_ns_view(appkit_handle.ns_view.as_ptr())
            }
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}

/// Queries the currently frontmost macOS application via `NSWorkspace::sharedWorkspace()`.
pub fn query_frontmost_application() -> FrontmostAppInfo {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::query_frontmost_application()
    }
    #[cfg(not(target_os = "macos"))]
    {
        FrontmostAppInfo::default()
    }
}

/// Enters Ghostty/iTerm2-style non-native borderless full screen on the active display's regular Desktop Space.
///
/// Saves the window's normal frame and chrome settings, auto-hides the menu bar and Dock via
/// `NSApplicationPresentationOptions`, and resizes the window to fill 100% of `NSScreen::frame()`.
/// Returns `Ok(None)` without mutating state when macOS native green-button Full Screen is already active.
pub fn enter_borderless_full_screen(
    window: &Window,
) -> Result<Option<BorderlessFullScreenState>, String> {
    #[cfg(target_os = "macos")]
    {
        let window_handle = HasWindowHandle::window_handle(window)
            .map_err(|err| format!("window handle unavailable: {err}"))?;
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => {
                macos_ffi::enter_borderless_full_screen_from_ns_view(appkit_handle.ns_view.as_ptr())
            }
            _ => Ok(None),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Ok(None)
    }
}

/// Exits non-native borderless full screen, restoring default presentation options and the saved window frame.
pub fn exit_borderless_full_screen(
    window: &Window,
    saved: BorderlessFullScreenState,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let window_handle = HasWindowHandle::window_handle(window)
            .map_err(|err| format!("window handle unavailable: {err}"))?;
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => {
                macos_ffi::exit_borderless_full_screen_from_ns_view(
                    appkit_handle.ns_view.as_ptr(),
                    saved,
                )
            }
            _ => Ok(()),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, saved);
        Ok(())
    }
}

/// Restores default macOS `NSApplicationPresentationOptions` (called on shutdown if borderless full screen was active).
pub fn restore_default_presentation_options() {
    #[cfg(target_os = "macos")]
    macos_ffi::restore_default_presentation_options();
}

/// Safely activates/raises a validated external desktop application's real macOS window.
///
/// Uses `NSRunningApplication` (by `pid` or `bundle_id`) first, falling back to explicit-argv
/// `/usr/bin/open -b <bundle_id>` or `/usr/bin/open -a <app_name>` with `Stdio::null()`.
/// Strictly zero Screen Recording TCC, zero synthetic input events, and zero shell invocation.
pub fn activate_external_app(target: &ExternalAppTarget) -> Result<(), String> {
    let validated = target
        .validated()
        .map_err(|err| format!("invalid external app target: {err}"))?;
    #[cfg(target_os = "macos")]
    {
        macos_ffi::activate_external_app(&validated)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = validated;
        Ok(())
    }
}

/// Returns `true` when `pid` refers to a currently live OS process via `kill(pid, 0)`.
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return false;
    };
    if pid_i32 <= 0 {
        return false;
    }
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let result = unsafe { kill(pid_i32, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

/// Non-Unix conservative liveness fallback returning `false`.
#[cfg(not(unix))]
pub fn is_process_alive(_pid: u32) -> bool {
    false
}

/// RAII handle owning macOS `NSWorkspace` and `NSWindow` notification observers that keep `StageRectHub` synced at 0% idle CPU.
pub struct StageWorkspaceObserver {
    #[cfg(target_os = "macos")]
    inner: Option<macos_ffi::MacosWorkspaceObserver>,
}

impl StageWorkspaceObserver {
    /// Registers zero-polling `NSWorkspace` and `NSWindow` observers pushing geometry, visibility,
    /// native full-screen, and frontmost-app updates directly into `hub`.
    pub fn attach(window: &Window, hub: Arc<StageRectHub>) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            let window_handle = HasWindowHandle::window_handle(window).ok()?;
            match window_handle.as_raw() {
                RawWindowHandle::AppKit(appkit_handle) => {
                    let inner = macos_ffi::MacosWorkspaceObserver::attach(
                        appkit_handle.ns_view.as_ptr(),
                        hub,
                    )?;
                    Some(Self { inner: Some(inner) })
                }
                _ => None,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (window, hub);
            None
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for StageWorkspaceObserver {
    fn drop(&mut self) {
        let _ = self.inner.take();
    }
}

/// Which terminal pane in `CockpitShell` is targeted by a native AppKit drag-and-drop event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalDropTarget {
    /// Active center-stage terminal pane.
    CenterTerminal,
    /// Docked Right Panel `OwO Helper` terminal pane.
    HelperTerminal,
}

/// One resolved drop batch paired with its targeted terminal pane.
pub type TerminalDropBatch = (TerminalDropTarget, Vec<PathBuf>);

/// Synchronized state owned by `TerminalDropBridge`.
struct TerminalDropBridgeState {
    /// `true` when an active center-stage terminal session is visible and not occluded by a WebView or modal overlay.
    can_accept_center_drop: bool,
    /// Latest center-stage terminal bounds in GPUI window-local top-left coordinates.
    center_bounds: StageLocalBounds,
    /// `true` when the docked Right Panel Helper terminal is visible and not occluded by a modal overlay.
    can_accept_helper_drop: bool,
    /// Latest docked Helper terminal bounds in GPUI window-local top-left coordinates.
    helper_bounds: StageLocalBounds,
    /// Active AppKit drag-hover target, if any.
    drag_hover_target: Option<TerminalDropTarget>,
    /// Resolved local file paths queued by the AppKit drop bridge for `CockpitShell`.
    pending_drops: Vec<TerminalDropBatch>,
    /// Drop materialization errors queued for surfacing in `CockpitShell`.
    pending_errors: Vec<String>,
    /// Monotonic sequence number for timestamped raw-image PNG filenames and per-drop subdirs.
    next_image_sequence: u64,
}

/// Returns `true` when `(local_x, local_y)` lies within finite positive rectangle `b`.
fn bounds_contain_point(b: StageLocalBounds, local_x: f32, local_y: f32) -> bool {
    if !local_x.is_finite()
        || !local_y.is_finite()
        || !b.x.is_finite()
        || !b.y.is_finite()
        || !b.width.is_finite()
        || !b.height.is_finite()
        || b.width <= 0.0
        || b.height <= 0.0
    {
        return false;
    }
    local_x >= b.x && local_x < b.x + b.width && local_y >= b.y && local_y < b.y + b.height
}

/// Negotiates an AppKit `NSDragOperation` bitmask against `draggingSourceOperationMask`
/// in priority order (`Copy` -> `Generic` -> `Link` -> `Move`, falling back to `Copy` if empty).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn negotiate_drag_operation_bits(source_mask: usize) -> usize {
    const COPY: usize = 1;
    const LINK: usize = 2;
    const GENERIC: usize = 4;
    const MOVE: usize = 16;

    if source_mask & COPY != 0 {
        COPY
    } else if source_mask & GENERIC != 0 {
        GENERIC
    } else if source_mask & LINK != 0 {
        LINK
    } else if source_mask & MOVE != 0 {
        MOVE
    } else {
        COPY
    }
}

/// Returns `true` for transient macOS screenshot/promise staging paths (`TemporaryItems`,
/// `screencaptureui`, any `NSIRD_*` directory, or a sandboxed app container's `tmp` directory)
/// that must not short-circuit `NSFilePromiseReceiver` materialization when a file promise is present.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_transient_promise_path(path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let mut saw_container = false;
    for component in parent.components() {
        let std::path::Component::Normal(os_str) = component else {
            continue;
        };
        let lower = os_str.to_string_lossy().to_ascii_lowercase();
        if lower == "temporaryitems" || lower == "screencaptureui" || lower.starts_with("nsird_") {
            return true;
        }
        if lower == "containers" || lower == "group containers" {
            saw_container = true;
        } else if saw_container && lower == "tmp" {
            return true;
        }
    }
    false
}

/// Filters pasteboard file URLs to existing local filesystem entries (using `symlink_metadata` so
/// broken symlinks are preserved), deferring transient macOS staging paths only when the pasteboard
/// also advertises a file promise (`NSFilePromiseReceiver`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn filter_ready_file_url_paths(
    paths: Vec<PathBuf>,
    has_file_promises: bool,
) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok()
                && (!has_file_promises || !is_transient_promise_path(path))
        })
        .collect()
}

/// Shared state bridging AppKit `NSDraggingDestination` events for terminal drops
/// (`NSFilenamesPboardType`, `public.file-url`, `NSFilePromiseReceiver`, `NSImage::imageTypes()`,
/// Atomic snapshot of terminal/helper drop acceptance flags and target rectangles for rejection diagnostics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropTargetDiagnostics {
    pub can_accept_center: bool,
    pub center_bounds: StageLocalBounds,
    pub can_accept_helper: bool,
    pub helper_bounds: StageLocalBounds,
}

impl DropTargetDiagnostics {
    /// Formats a rejected drag/drop diagnostic message including drop location, acceptance flags, and target bounds.
    pub fn format_rejection(&self, op: &str, location: Option<(f32, f32)>) -> String {
        format!(
            "{op} rejected: loc={location:?} outside active terminal/helper target can_accept_center={} center_bounds={:?} can_accept_helper={} helper_bounds={:?}",
            self.can_accept_center,
            self.center_bounds,
            self.can_accept_helper,
            self.helper_bounds,
        )
    }
}

/// `public.png`, `public.tiff`, `public.jpeg`, `public.heic`, `public.webp`, `com.compuserve.gif`,
/// `public.image`) into `CockpitShell` without polling.
pub struct TerminalDropBridge {
    state: Mutex<TerminalDropBridgeState>,
    wakeup: WakeupSignal,
}

impl TerminalDropBridge {
    /// Creates a bridge wired to `wakeup` so drops and hover transitions notify the UI loop immediately.
    pub fn new(wakeup: WakeupSignal) -> Self {
        Self {
            state: Mutex::new(TerminalDropBridgeState {
                can_accept_center_drop: false,
                center_bounds: StageLocalBounds::default(),
                can_accept_helper_drop: false,
                helper_bounds: StageLocalBounds::default(),
                drag_hover_target: None,
                pending_drops: Vec::new(),
                pending_errors: Vec::new(),
                next_image_sequence: 1,
            }),
            wakeup,
        }
    }

    /// Updates whether the active center stage is an unobstructed terminal drop target.
    pub fn set_can_accept_terminal_drop(&self, can_accept: bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.can_accept_center_drop = can_accept;
        if !can_accept && guard.drag_hover_target == Some(TerminalDropTarget::CenterTerminal) {
            guard.drag_hover_target = None;
            drop(guard);
            self.wakeup.signal();
        }
    }

    /// Records the latest center-stage terminal drop target rectangle in GPUI window-local top-left points.
    pub fn set_terminal_bounds(&self, bounds: StageLocalBounds) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.center_bounds = bounds;
    }

    /// Updates whether the docked Right Panel Helper terminal is an unobstructed drop target.
    pub fn set_can_accept_helper_drop(&self, can_accept: bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.can_accept_helper_drop = can_accept;
        if !can_accept && guard.drag_hover_target == Some(TerminalDropTarget::HelperTerminal) {
            guard.drag_hover_target = None;
            drop(guard);
            self.wakeup.signal();
        }
    }

    /// Records the latest docked Helper terminal drop target rectangle in GPUI window-local top-left points.
    pub fn set_helper_bounds(&self, bounds: StageLocalBounds) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.helper_bounds = bounds;
    }

    /// Captures an atomic snapshot of drop acceptance flags and target bounds for diagnostic logs.
    pub fn diagnostic_snapshot(&self) -> DropTargetDiagnostics {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        DropTargetDiagnostics {
            can_accept_center: guard.can_accept_center_drop,
            center_bounds: guard.center_bounds,
            can_accept_helper: guard.can_accept_helper_drop,
            helper_bounds: guard.helper_bounds,
        }
    }

    /// Returns `(can_accept_center_drop, can_accept_helper_drop)` for regression tests.
    #[cfg(test)]
    pub fn acceptance_flags(&self) -> (bool, bool) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (guard.can_accept_center_drop, guard.can_accept_helper_drop)
    }

    /// Returns `(center_bounds, helper_bounds, (can_accept_center_drop, can_accept_helper_drop))`
    /// atomically for rejection diagnostics and tests.
    pub fn diagnostic_state(&self) -> (StageLocalBounds, StageLocalBounds, (bool, bool)) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            guard.center_bounds,
            guard.helper_bounds,
            (guard.can_accept_center_drop, guard.can_accept_helper_drop),
        )
    }

    /// Returns `(center_bounds, helper_bounds)` for headless DnD regression tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn drop_bounds(&self) -> (StageLocalBounds, StageLocalBounds) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (guard.center_bounds, guard.helper_bounds)
    }

    /// Returns which eligible terminal target contains `(local_x, local_y)`, if any.
    pub fn hit_test_target(&self, local_x: f32, local_y: f32) -> Option<TerminalDropTarget> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.can_accept_helper_drop
            && bounds_contain_point(guard.helper_bounds, local_x, local_y)
        {
            return Some(TerminalDropTarget::HelperTerminal);
        }
        if guard.can_accept_center_drop
            && bounds_contain_point(guard.center_bounds, local_x, local_y)
        {
            return Some(TerminalDropTarget::CenterTerminal);
        }
        None
    }

    /// Returns `true` when `(local_x, local_y)` lies inside any visible, unobstructed terminal drop target.
    pub fn point_hits_terminal(&self, local_x: f32, local_y: f32) -> bool {
        self.hit_test_target(local_x, local_y).is_some()
    }

    /// Returns `true` when at least one terminal pane (center or docked Helper) can accept a drop.
    pub fn can_accept_terminal_drop(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.can_accept_center_drop || guard.can_accept_helper_drop
    }

    /// Evaluates an AppKit drag event (`draggingEntered:` when `is_entry` is `true`,
    /// `draggingUpdated:` when `false`), updating the hover highlight from `hit_test_target`
    /// and returning whether AppKit should receive a negotiated non-`None` `NSDragOperation`.
    ///
    /// On window entry (`is_entry == true`), returns `true` whenever any terminal drop can be
    /// accepted and the pasteboard carries a supported payload—even if the pointer enters over
    /// chrome outside terminal bounds—so AppKit keeps delivering `draggingUpdated:` as the
    /// pointer moves into either terminal pane.
    pub fn evaluate_modern_drag(
        &self,
        is_entry: bool,
        has_supported_payload: bool,
        location: Option<(f32, f32)>,
    ) -> bool {
        let hit_target = if has_supported_payload {
            location.and_then(|(x, y)| self.hit_test_target(x, y))
        } else {
            None
        };
        self.set_drag_hover_target(hit_target);
        if is_entry {
            has_supported_payload && self.can_accept_terminal_drop()
        } else {
            hit_target.is_some()
        }
    }

    /// Updates the native drag-hover highlight target, signaling `wakeup` only on transitions.
    pub fn set_drag_hover_target(&self, target: Option<TerminalDropTarget>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.drag_hover_target != target {
            guard.drag_hover_target = target;
            drop(guard);
            self.wakeup.signal();
        }
    }

    /// Queues resolved local file paths for delivery to `target` in `CockpitShell` and wakes the UI loop.
    pub fn push_resolved_drop(&self, target: TerminalDropTarget, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.drag_hover_target = None;
        guard.pending_drops.push((target, paths));
        drop(guard);
        self.wakeup.signal();
    }

    /// Queues a materialization error for display in `CockpitShell` and wakes the UI loop.
    pub fn push_drop_error(&self, message: String) {
        if message.is_empty() {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.drag_hover_target = None;
        guard.pending_errors.push(message);
        drop(guard);
        self.wakeup.signal();
    }

    /// Allocates the next monotonic sequence number for a materialized screenshot PNG or per-drop dir.
    pub fn next_image_sequence(&self) -> u64 {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let seq = guard.next_image_sequence;
        guard.next_image_sequence = seq.saturating_add(1);
        seq
    }

    /// Drains all queued drops and errors along with the current native drag-hover target.
    pub fn drain_events(
        &self,
    ) -> (
        Option<TerminalDropTarget>,
        Vec<TerminalDropBatch>,
        Vec<String>,
    ) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let hover = guard.drag_hover_target;
        let drops = std::mem::take(&mut guard.pending_drops);
        let errors = std::mem::take(&mut guard.pending_errors);
        (hover, drops, errors)
    }
}

/// Notifies retained `NSFilePromiseReceiver`s of drag completion in headless `sim-harness` tests
/// where macOS `CoreDrag` is absent (`#617`).
#[cfg(all(target_os = "macos", feature = "sim-harness"))]
pub fn sim_notify_pending_file_promises_dragging_ended() {
    macos_ffi::sim_notify_pending_file_promises_dragging_ended();
}

/// Extracts ready local file URLs from `NSPasteboard::generalPasteboard()` for `Cmd+V` paste.
pub fn extract_general_pasteboard_file_url_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::extract_general_pasteboard_file_url_paths()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Materializes raw clipboard images (e.g. `Cmd+Ctrl+Shift+4` screenshots) from
/// `NSPasteboard::generalPasteboard()` for `Cmd+V` terminal paste when file URLs and plain text are absent.
pub fn extract_general_pasteboard_image_drop_paths(
    bridge: &TerminalDropBridge,
) -> Result<Vec<PathBuf>, String> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::extract_general_pasteboard_image_drop_paths(bridge)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bridge;
        Ok(Vec::new())
    }
}

/// Completion outcome returned by `PromiseBatchCoordinator::record_callback`.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
enum PromiseBatchOutcome<T> {
    /// More promise callbacks are still pending; retained resources remain alive.
    Pending,
    /// The final expected callback completed; caller delivers `paths`/`first_error` and releases `retained`.
    Completed {
        paths: Vec<PathBuf>,
        first_error: Option<String>,
        retained: Option<T>,
    },
    /// An extra callback arrived after normal completion (not watchdog expiry).
    Overflow(Option<PathBuf>),
    /// A late callback arrived after the 15s watchdog expired; must be ignored to prevent double-drops.
    ExpiredIgnored,
}

/// Snapshot returned once when the 15s watchdog expires an incomplete promise batch.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
struct ExpiredPromiseBatch<T> {
    paths: Vec<PathBuf>,
    first_error: Option<String>,
    retained: Option<T>,
}

/// Computes the expected callback count for one `NSFilePromiseReceiver`.
///
/// `NSFilePromiseReceiver.fileTypes()` lists the UTIs a single promised file conforms to
/// (e.g. `["public.png", "public.image"]`), not the number of files, so only `fileNames()`
/// counts promised files (defaulting to `1` when `fileNames()` is empty).
#[cfg(any(target_os = "macos", test))]
fn expected_promise_callbacks_for_file_names(file_names_len: usize) -> usize {
    file_names_len.max(1)
}

/// Maximum time to wait for a multi-file `NSFilePromiseReceiver` batch before cancelling pending
/// operations, flushing any partial paths or error, and releasing retained AppKit objects.
#[cfg(any(target_os = "macos", test))]
const FILE_PROMISE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Single-mutex state for an in-flight `NSFilePromiseReceiver` batch so `Pending`/`Completed`
/// transitions, collected paths, errors, and watchdog expiry are completely atomic and never race.
#[cfg(any(target_os = "macos", test))]
struct PromiseBatchState<T> {
    remaining: usize,
    completed: bool,
    expired: bool,
    paths: Vec<PathBuf>,
    first_error: Option<String>,
    retained: Option<T>,
}

/// Coordinates async `NSFilePromiseReceiver` callbacks and watchdog expiry under one mutex.
#[cfg(any(target_os = "macos", test))]
struct PromiseBatchCoordinator<T> {
    state: Mutex<PromiseBatchState<T>>,
    done_cv: std::sync::Condvar,
}

#[cfg(any(target_os = "macos", test))]
impl<T> PromiseBatchCoordinator<T> {
    /// Creates a coordinator keeping `payload` alive until `expected_callbacks` completions arrive
    /// or the watchdog expires, optionally pre-seeded with ready file-URL `initial_paths`.
    fn new(expected_callbacks: usize, initial_paths: Vec<PathBuf>, payload: T) -> Self {
        let completed = expected_callbacks == 0;
        let mut paths = Vec::with_capacity(initial_paths.len() + expected_callbacks);
        for path in initial_paths {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        Self {
            state: Mutex::new(PromiseBatchState {
                remaining: expected_callbacks,
                completed,
                expired: false,
                paths,
                first_error: None,
                retained: (!completed).then_some(payload),
            }),
            done_cv: std::sync::Condvar::new(),
        }
    }

    /// Records one completed promise callback atomically under the batch mutex.
    fn record_callback(
        &self,
        path: Option<PathBuf>,
        error: Option<String>,
    ) -> PromiseBatchOutcome<T> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.expired {
            return PromiseBatchOutcome::ExpiredIgnored;
        }
        if guard.completed {
            return PromiseBatchOutcome::Overflow(path);
        }
        if let Some(p) = path
            && !guard.paths.contains(&p)
        {
            guard.paths.push(p);
        }
        if guard.first_error.is_none() {
            guard.first_error = error;
        }
        guard.remaining = guard.remaining.saturating_sub(1);
        if guard.remaining == 0 {
            guard.completed = true;
            let paths = std::mem::take(&mut guard.paths);
            let first_error = guard.first_error.take();
            let retained = guard.retained.take();
            self.done_cv.notify_all();
            PromiseBatchOutcome::Completed {
                paths,
                first_error,
                retained,
            }
        } else {
            PromiseBatchOutcome::Pending
        }
    }

    /// Spawns a bounded watchdog thread that wakes immediately on normal completion or expires
    /// the batch once after `timeout`, passing the collected state and retained payload to `on_timeout`.
    fn spawn_watchdog(
        self: &Arc<Self>,
        timeout: std::time::Duration,
        on_timeout: impl FnOnce(ExpiredPromiseBatch<T>) + Send + 'static,
    ) where
        T: Send + 'static,
    {
        let coordinator = Arc::clone(self);
        if let Err(err) = std::thread::Builder::new()
            .name("owo-dnd-promise-watchdog".to_string())
            .spawn(move || {
                let deadline = std::time::Instant::now() + timeout;
                let mut guard = coordinator
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                while !guard.completed {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait_for = deadline.saturating_duration_since(now);
                    let (next_guard, wait_res) = coordinator
                        .done_cv
                        .wait_timeout(guard, wait_for)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard = next_guard;
                    if wait_res.timed_out() {
                        break;
                    }
                }
                if guard.completed {
                    return;
                }
                guard.completed = true;
                guard.expired = true;
                guard.remaining = 0;
                let expired = ExpiredPromiseBatch {
                    paths: std::mem::take(&mut guard.paths),
                    first_error: guard.first_error.take(),
                    retained: guard.retained.take(),
                };
                coordinator.done_cv.notify_all();
                drop(guard);
                on_timeout(expired);
            })
        {
            owo_mux_core::log_session_error(
                "dnd.file_promise",
                None,
                None,
                &format!("failed to spawn promise watchdog thread: {err}"),
            );
        }
    }

    /// Returns `true` once all callbacks have completed or the watchdog has expired the batch.
    #[cfg(test)]
    fn is_completed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .completed
    }

    /// Returns `true` while the retained payload is still held alive.
    #[cfg(test)]
    fn is_retained(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retained
            .is_some()
    }
}

/// RAII handle owning the AppKit `NSView` (`GPUIView`) terminal drag-and-drop bridge registration.
pub struct TerminalDropObserver {
    #[cfg(target_os = "macos")]
    _inner: macos_ffi::MacosTerminalDropObserver,
}

impl TerminalDropObserver {
    /// Registers dragged types (`NSFilenamesPboardType`, `public.file-url`,
    /// `NSFilePromiseReceiver`, `public.png`, `public.tiff`, `public.jpeg`, `public.heic`,
    /// `public.webp`, `public.image`) on `GPUIView` (unregistering `NSWindow`'s dragged types)
    /// and bridges terminal drops into `bridge`.
    pub fn attach(window: &Window, bridge: Arc<TerminalDropBridge>) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            let window_handle = match HasWindowHandle::window_handle(window) {
                Ok(handle) => handle,
                Err(err) => {
                    owo_mux_core::log_session_error(
                        "dnd.attach",
                        None,
                        None,
                        &format!("failed to read GPUI raw window handle: {err}"),
                    );
                    return None;
                }
            };
            match window_handle.as_raw() {
                RawWindowHandle::AppKit(appkit_handle) => {
                    Self::attach_ns_view_ptr(appkit_handle.ns_view.as_ptr(), bridge)
                }
                _ => {
                    owo_mux_core::log_session_error(
                        "dnd.attach",
                        None,
                        None,
                        "GPUI window handle was not AppKit; native drag-and-drop bridge disabled",
                    );
                    None
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (window, bridge);
            None
        }
    }

    /// Attaches the drag-and-drop observer directly to an AppKit `NSView` pointer on the main thread.
    #[cfg(target_os = "macos")]
    pub fn attach_ns_view_ptr(
        ns_view_ptr: *mut std::ffi::c_void,
        bridge: Arc<TerminalDropBridge>,
    ) -> Option<Self> {
        let inner = macos_ffi::MacosTerminalDropObserver::attach(ns_view_ptr, bridge)?;
        Some(Self { _inner: inner })
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::collections::{HashMap, HashSet};
    use std::ffi::{CStr, c_void};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::ptr::{self, NonNull};
    use std::sync::{Arc, Mutex, OnceLock};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel};
    use objc2::{AnyThread, ClassType, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationOptions, NSApplicationPresentationOptions,
        NSBitmapImageFileType, NSBitmapImageRep, NSDragOperation, NSFilePromiseReceiver, NSImage,
        NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeTIFF,
        NSPasteboardURLReadingFileURLsOnlyKey, NSRunningApplication, NSScreen, NSView, NSWindow,
        NSWindowButton, NSWindowDidChangeScreenNotification, NSWindowDidDeminiaturizeNotification,
        NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
        NSWindowDidMiniaturizeNotification, NSWindowDidMoveNotification,
        NSWindowDidResizeNotification, NSWindowStyleMask, NSWindowTitleVisibility,
        NSWindowWillEnterFullScreenNotification, NSWorkspace,
        NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidHideApplicationNotification,
        NSWorkspaceDidTerminateApplicationNotification,
        NSWorkspaceDidUnhideApplicationNotification,
    };
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSData, NSDictionary, NSError, NSNotification,
        NSNotificationCenter, NSNotificationName, NSNumber, NSObjectProtocol, NSOperationQueue,
        NSPoint, NSRect, NSSize, NSString, NSURL,
    };
    use owo_mux_core::ExternalAppTarget;

    use crate::file_drop::{
        create_per_drop_cache_subdir, default_drop_cache_dir, materialize_dropped_image_png,
        next_drop_id,
    };

    use super::{
        BorderlessFullScreenState, CocoaRect, ExpiredPromiseBatch, FILE_PROMISE_TIMEOUT,
        FrontmostAppInfo, PromiseBatchCoordinator, PromiseBatchOutcome, StageRectHub,
        TerminalDropBridge, TerminalDropTarget, WindowStageMetrics,
        expected_promise_callbacks_for_file_names, filter_ready_file_url_paths,
        negotiate_drag_operation_bits, validate_cg_window_id,
    };

    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *mut c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    extern "C" fn dispatch_trampoline<F: FnOnce()>(ctx: *mut c_void) {
        let f = unsafe { Box::from_raw(ctx.cast::<F>()) };
        f();
    }

    /// Dispatches `f` asynchronously onto macOS's GCD main queue (`dispatch_get_main_queue()`).
    fn dispatch_main_async<F: FnOnce() + Send + 'static>(f: F) {
        let ctx = Box::into_raw(Box::new(f)).cast::<c_void>();
        unsafe {
            dispatch_async_f(
                std::ptr::addr_of!(_dispatch_main_q).cast_mut(),
                ctx,
                dispatch_trampoline::<F>,
            );
        }
    }

    /// Queries `[[ns_view window] windowNumber]` on the AppKit main thread and validates it as a `CGWindowID`.
    pub(super) fn cg_window_id_from_ns_view(ns_view: *mut c_void) -> Option<u32> {
        let ns_window = ns_window_from_view_ptr(ns_view)?;
        validate_cg_window_id(ns_window.windowNumber())
    }

    /// Ensures `ns_view_ptr` is its owning `NSWindow`'s `firstResponder` on the AppKit main thread.
    pub(super) fn ensure_window_first_responder_from_ns_view(ns_view_ptr: *mut c_void) -> bool {
        let Some(_mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(view_ptr) = NonNull::new(ns_view_ptr.cast::<NSView>()) else {
            return false;
        };
        let ns_view: &NSView = unsafe { view_ptr.as_ref() };
        let Some(ns_window) = ns_view.window() else {
            return false;
        };
        if ns_window.firstResponder().is_some_and(|responder| {
            ptr::eq(
                Retained::as_ptr(&responder).cast::<c_void>(),
                ns_view_ptr.cast_const(),
            )
        }) {
            return true;
        }
        ns_window.makeFirstResponder(Some(ns_view))
    }

    /// Resolves the owning `NSWindow` for a raw GPUI `NSView` pointer on the AppKit main thread.
    fn ns_window_from_view_ptr(ns_view_ptr: *mut c_void) -> Option<Retained<NSWindow>> {
        let _mtm = MainThreadMarker::new()?;
        let view_ptr = NonNull::new(ns_view_ptr.cast::<NSView>())?;
        let ns_view: &NSView = unsafe { view_ptr.as_ref() };
        ns_view.window()
    }

    /// Converts an AppKit `NSRect` into our plain `CocoaRect`.
    const fn cocoa_rect_from_ns_rect(rect: NSRect) -> CocoaRect {
        CocoaRect {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    /// Converts our plain `CocoaRect` into an AppKit `NSRect`.
    const fn ns_rect_from_cocoa_rect(rect: CocoaRect) -> NSRect {
        NSRect::new(
            NSPoint::new(rect.x, rect.y),
            NSSize::new(rect.width, rect.height),
        )
    }

    /// Queries the primary display's logical height from `NSScreen::screens()[0]`.
    fn primary_screen_height(mtm: MainThreadMarker) -> Option<f64> {
        let screens = NSScreen::screens(mtm);
        screens
            .firstObject()
            .or_else(|| NSScreen::mainScreen(mtm))
            .map(|screen| screen.frame().size.height)
    }

    /// Queries live geometry, visibility, and native full-screen status for `ns_window`.
    fn query_metrics_for_ns_window(
        ns_window: &NSWindow,
        mtm: MainThreadMarker,
    ) -> Option<WindowStageMetrics> {
        let primary_height = primary_screen_height(mtm)?;
        let content_rect = ns_window.contentRectForFrameRect(ns_window.frame());
        let app = NSApplication::sharedApplication(mtm);
        let mux_visible = ns_window.isVisible() && !ns_window.isMiniaturized() && !app.isHidden();
        let native_fullscreen = ns_window
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen);
        Some(WindowStageMetrics {
            content_cocoa_frame: cocoa_rect_from_ns_rect(content_rect),
            primary_screen_height: primary_height,
            mux_visible,
            native_fullscreen,
        })
    }

    /// Queries `WindowStageMetrics` from a raw `NSView` pointer on the main thread.
    pub(super) fn query_window_stage_metrics_from_ns_view(
        ns_view_ptr: *mut c_void,
    ) -> Option<WindowStageMetrics> {
        let mtm = MainThreadMarker::new()?;
        let ns_window = ns_window_from_view_ptr(ns_view_ptr)?;
        query_metrics_for_ns_window(&ns_window, mtm)
    }

    /// Queries the currently frontmost macOS application via `NSWorkspace::sharedWorkspace()`.
    pub(super) fn query_frontmost_application() -> FrontmostAppInfo {
        let workspace = NSWorkspace::sharedWorkspace();
        let Some(app) = workspace.frontmostApplication() else {
            return FrontmostAppInfo::default();
        };
        let pid = u32::try_from(app.processIdentifier())
            .ok()
            .filter(|&id| id > 0);
        let bundle_id = app.bundleIdentifier().map(|ns| ns.to_string());
        FrontmostAppInfo { pid, bundle_id }
    }

    /// Standard macOS traffic-light buttons toggled during borderless full screen.
    const STANDARD_WINDOW_BUTTONS: [NSWindowButton; 3] = [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ];

    /// Reads the current `isHidden` state of the 3 standard macOS window traffic-light buttons.
    fn read_standard_window_buttons_hidden(ns_window: &NSWindow) -> [bool; 3] {
        STANDARD_WINDOW_BUTTONS.map(|button_kind| {
            ns_window
                .standardWindowButton(button_kind)
                .is_some_and(|button| button.isHidden())
        })
    }

    /// Sets per-button `isHidden` states for the 3 standard macOS window traffic-light buttons.
    fn set_standard_window_buttons_hidden(ns_window: &NSWindow, hidden_states: [bool; 3]) {
        for (button_kind, hidden) in STANDARD_WINDOW_BUTTONS.into_iter().zip(hidden_states) {
            if let Some(button) = ns_window.standardWindowButton(button_kind) {
                button.setHidden(hidden);
            }
        }
    }

    /// Enters non-native borderless full screen on the active display's regular Desktop Space.
    pub(super) fn enter_borderless_full_screen_from_ns_view(
        ns_view_ptr: *mut c_void,
    ) -> Result<Option<BorderlessFullScreenState>, String> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            "borderless full screen must run on the macOS main thread".to_string()
        })?;
        let Some(ns_window) = ns_window_from_view_ptr(ns_view_ptr) else {
            return Ok(None);
        };
        let current_mask = ns_window.styleMask();
        if current_mask.contains(NSWindowStyleMask::FullScreen) {
            return Ok(None);
        }
        let Some(screen) = ns_window.screen().or_else(|| NSScreen::mainScreen(mtm)) else {
            return Ok(None);
        };
        let [
            saved_close_button_hidden,
            saved_miniaturize_button_hidden,
            saved_zoom_button_hidden,
        ] = read_standard_window_buttons_hidden(&ns_window);
        let saved = BorderlessFullScreenState {
            saved_frame: cocoa_rect_from_ns_rect(ns_window.frame()),
            saved_style_mask: current_mask.bits(),
            saved_titlebar_transparent: ns_window.titlebarAppearsTransparent(),
            saved_title_visibility: ns_window.titleVisibility().0,
            saved_has_shadow: ns_window.hasShadow(),
            saved_close_button_hidden,
            saved_miniaturize_button_hidden,
            saved_zoom_button_hidden,
        };

        let app = NSApplication::sharedApplication(mtm);
        app.setPresentationOptions(
            NSApplicationPresentationOptions::AutoHideDock
                | NSApplicationPresentationOptions::AutoHideMenuBar,
        );
        ns_window.setStyleMask(current_mask | NSWindowStyleMask::FullSizeContentView);
        ns_window.setTitlebarAppearsTransparent(true);
        ns_window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        ns_window.setHasShadow(false);
        set_standard_window_buttons_hidden(&ns_window, [true; 3]);
        ns_window.setFrame_display(screen.frame(), true);
        ns_window.makeKeyAndOrderFront(None);

        Ok(Some(saved))
    }

    /// Exits non-native borderless full screen and restores saved window geometry and chrome.
    pub(super) fn exit_borderless_full_screen_from_ns_view(
        ns_view_ptr: *mut c_void,
        saved: BorderlessFullScreenState,
    ) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            "borderless full screen must run on the macOS main thread".to_string()
        })?;
        let app = NSApplication::sharedApplication(mtm);
        app.setPresentationOptions(NSApplicationPresentationOptions::Default);
        let Some(ns_window) = ns_window_from_view_ptr(ns_view_ptr) else {
            return Ok(());
        };
        if !ns_window
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen)
        {
            ns_window.setStyleMask(NSWindowStyleMask::from_bits_retain(saved.saved_style_mask));
            ns_window.setTitlebarAppearsTransparent(saved.saved_titlebar_transparent);
            ns_window.setTitleVisibility(NSWindowTitleVisibility(saved.saved_title_visibility));
            ns_window.setHasShadow(saved.saved_has_shadow);
            set_standard_window_buttons_hidden(
                &ns_window,
                [
                    saved.saved_close_button_hidden,
                    saved.saved_miniaturize_button_hidden,
                    saved.saved_zoom_button_hidden,
                ],
            );
            ns_window.setFrame_display(ns_rect_from_cocoa_rect(saved.saved_frame), true);
            ns_window.makeKeyAndOrderFront(None);
        }
        Ok(())
    }

    /// Restores default `NSApplicationPresentationOptions` on shutdown.
    pub(super) fn restore_default_presentation_options() {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.setPresentationOptions(NSApplicationPresentationOptions::Default);
        }
    }

    /// Safely activates an external app via `NSRunningApplication` or explicit-argv `/usr/bin/open`.
    pub(super) fn activate_external_app(target: &ExternalAppTarget) -> Result<(), String> {
        let activation_opts = NSApplicationActivationOptions::ActivateAllWindows;
        if let Some(pid) = target.pid
            && let Ok(pid_i32) = i32::try_from(pid)
            && let Some(app) =
                NSRunningApplication::runningApplicationWithProcessIdentifier(pid_i32)
            && !app.isTerminated()
            && app.activateWithOptions(activation_opts)
        {
            return Ok(());
        }

        if let Some(bundle_id) = target.bundle_id.as_deref() {
            let ns_bundle_id = NSString::from_str(bundle_id);
            let running =
                NSRunningApplication::runningApplicationsWithBundleIdentifier(&ns_bundle_id);
            for app in running.iter() {
                if !app.isTerminated() && app.activateWithOptions(activation_opts) {
                    return Ok(());
                }
            }
            return spawn_open_explicit(&["-b", bundle_id]);
        }

        if let Some(app_name) = target.app_name.as_deref() {
            return spawn_open_explicit(&["-a", app_name]);
        }

        Err("external app target is not running and has no bundle_id or app_name fallback".into())
    }

    /// Spawns `/usr/bin/open` with explicit argv and null stdio (never via a shell).
    fn spawn_open_explicit(args: &[&str]) -> Result<(), String> {
        Command::new("/usr/bin/open")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("failed to launch /usr/bin/open: {err}"))
    }

    /// Live macOS notification observer tokens removed cleanly on `Drop`.
    pub(super) struct MacosWorkspaceObserver {
        /// Observer tokens registered on `NSWorkspace::sharedWorkspace().notificationCenter()`.
        workspace_tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
        /// Observer tokens registered on `NSNotificationCenter::defaultCenter()`.
        window_tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
        /// Retained blocks keeping observer callbacks alive until deregistration.
        _blocks: Vec<RcBlock<dyn Fn(NonNull<NSNotification>)>>,
    }

    impl MacosWorkspaceObserver {
        /// Attaches `NSWorkspace` and `NSWindow` notification observers updating `hub` at 0% idle CPU.
        pub(super) fn attach(ns_view_ptr: *mut c_void, hub: Arc<StageRectHub>) -> Option<Self> {
            let _mtm = MainThreadMarker::new()?;
            let ns_window = ns_window_from_view_ptr(ns_view_ptr)?;
            let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
            let default_center = NSNotificationCenter::defaultCenter();

            let mut workspace_tokens = Vec::new();
            let mut window_tokens = Vec::new();
            let mut blocks = Vec::new();

            let workspace_names: [&NSNotificationName; 4] = unsafe {
                [
                    NSWorkspaceDidActivateApplicationNotification,
                    NSWorkspaceDidHideApplicationNotification,
                    NSWorkspaceDidUnhideApplicationNotification,
                    NSWorkspaceDidTerminateApplicationNotification,
                ]
            };
            for (idx, name) in workspace_names.into_iter().enumerate() {
                let is_terminate = idx == 3;
                let win_ref = Retained::clone(&ns_window);
                let hub_ref = Arc::clone(&hub);
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    let frontmost = query_frontmost_application();
                    let metrics = MainThreadMarker::new()
                        .and_then(|mtm| query_metrics_for_ns_window(&win_ref, mtm));
                    hub_ref.update_window_and_frontmost(metrics, frontmost);
                    if is_terminate {
                        hub_ref.signal_external_app_lifecycle_wakeup();
                    }
                });
                let token = unsafe {
                    workspace_center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        None,
                        None,
                        &block,
                    )
                };
                workspace_tokens.push(token);
                blocks.push(block);
            }

            let window_names: [(&NSNotificationName, bool); 8] = unsafe {
                [
                    (NSWindowDidMoveNotification, false),
                    (NSWindowDidResizeNotification, false),
                    (NSWindowDidChangeScreenNotification, false),
                    (NSWindowDidMiniaturizeNotification, false),
                    (NSWindowDidDeminiaturizeNotification, false),
                    (NSWindowWillEnterFullScreenNotification, true),
                    (NSWindowDidEnterFullScreenNotification, false),
                    (NSWindowDidExitFullScreenNotification, false),
                ]
            };
            let window_obj: &AnyObject = &ns_window;
            for (name, is_will_enter_fullscreen) in window_names {
                let win_ref = Retained::clone(&ns_window);
                let hub_ref = Arc::clone(&hub);
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    if is_will_enter_fullscreen && let Some(mtm) = MainThreadMarker::new() {
                        let app = NSApplication::sharedApplication(mtm);
                        if app.presentationOptions() != NSApplicationPresentationOptions::Default {
                            app.setPresentationOptions(NSApplicationPresentationOptions::Default);
                        }
                    }
                    let frontmost = query_frontmost_application();
                    let metrics = MainThreadMarker::new()
                        .and_then(|mtm| query_metrics_for_ns_window(&win_ref, mtm));
                    hub_ref.update_window_and_frontmost(metrics, frontmost);
                });
                let token = unsafe {
                    default_center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        Some(window_obj),
                        None,
                        &block,
                    )
                };
                window_tokens.push(token);
                blocks.push(block);
            }

            Some(Self {
                workspace_tokens,
                window_tokens,
                _blocks: blocks,
            })
        }
    }

    impl Drop for MacosWorkspaceObserver {
        fn drop(&mut self) {
            let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
            for token in self.workspace_tokens.drain(..) {
                let obj: &AnyObject = token.as_ref();
                unsafe { workspace_center.removeObserver(obj) };
            }
            let default_center = NSNotificationCenter::defaultCenter();
            for token in self.window_tokens.drain(..) {
                let obj: &AnyObject = token.as_ref();
                unsafe { default_center.removeObserver(obj) };
            }
        }
    }

    type DraggingEnteredImp =
        unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSDragOperation;
    type DraggingUpdatedImp =
        unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSDragOperation;
    type DraggingExitedImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);
    type PrepareDragImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool;
    type PerformDragImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool;
    type ConcludeDragImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);
    type DraggingEndedImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);

    type DragUpdateStateMap = Mutex<HashMap<usize, (bool, Option<TerminalDropTarget>)>>;

    static VIEW_DROP_BRIDGES: OnceLock<Mutex<HashMap<usize, Arc<TerminalDropBridge>>>> =
        OnceLock::new();
    static INSTALLED_VIEW_DRAG_CLASSES: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    static LAST_DRAG_UPDATE_STATE: OnceLock<DragUpdateStateMap> = OnceLock::new();

    fn view_drop_bridges() -> &'static Mutex<HashMap<usize, Arc<TerminalDropBridge>>> {
        VIEW_DROP_BRIDGES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn installed_view_drag_classes() -> &'static Mutex<HashSet<usize>> {
        INSTALLED_VIEW_DRAG_CLASSES.get_or_init(|| Mutex::new(HashSet::new()))
    }

    fn last_drag_update_state() -> &'static DragUpdateStateMap {
        LAST_DRAG_UPDATE_STATE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn lookup_bridge(view_obj: *mut AnyObject) -> Option<Arc<TerminalDropBridge>> {
        view_drop_bridges()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(view_obj as usize))
            .cloned()
    }

    fn clear_drag_update_state(view_obj: *mut AnyObject) {
        last_drag_update_state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(view_obj as usize));
    }

    fn record_drag_update_transition(
        view_obj: *mut AnyObject,
        accepted: bool,
        target: Option<TerminalDropTarget>,
    ) -> bool {
        let mut guard = last_drag_update_state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next = (accepted, target);
        if guard.get(&(view_obj as usize)).copied() == Some(next) {
            return false;
        }
        guard.insert(view_obj as usize, next);
        true
    }

    /// Adds `sel` onto `cls` using `class_addMethod` only (zero swizzling / zero method overwrites).
    unsafe fn add_view_drag_method(
        cls: *const AnyClass,
        sel: Sel,
        replacement: Imp,
        type_encoding: &CStr,
    ) {
        let added = unsafe {
            objc2::ffi::class_addMethod(
                cls.cast_mut().cast(),
                sel,
                replacement,
                type_encoding.as_ptr(),
            )
        };
        if added.as_bool() {
            return;
        }
        let existing = unsafe { objc2::ffi::class_getInstanceMethod(cls.cast(), sel) };
        let already_ours = !existing.is_null()
            && unsafe { objc2::ffi::method_getImplementation(existing) }
                .is_some_and(|imp| std::ptr::fn_addr_eq(imp, replacement));
        if !already_ours {
            let msg = format!(
                "zero-swizzle attach skipped {}: class already defines selector",
                sel.name().to_string_lossy()
            );
            owo_mux_core::log_event(owo_mux_core::LogLevel::Debug, "dnd.hook", None, None, &msg);
        }
    }

    /// Installs all 7 `NSDraggingDestination` selectors once per `NSView` class (`GPUIView`)
    /// via `class_addMethod` without overwriting any upstream GPUI method.
    fn install_view_drag_hooks(ns_view: &NSView) {
        let view_obj: *const AnyObject = (ns_view as *const NSView).cast();
        // Use Objective-C `-class` rather than `object_getClass` so KVO dynamic subclasses
        // resolve to the true underlying `NSView` subclass.
        let cls: *const AnyClass = unsafe { msg_send![view_obj, class] };
        if cls.is_null() {
            let msg = "NSView returned null class while installing zero-swizzle drag hooks";
            owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "dnd.hook", None, None, msg);
            return;
        }
        let cls_key = cls as usize;
        let mut installed = installed_view_drag_classes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if installed.contains(&cls_key) {
            return;
        }

        unsafe {
            let entered_imp: Imp =
                std::mem::transmute::<DraggingEnteredImp, Imp>(bridge_dragging_entered);
            let updated_imp: Imp =
                std::mem::transmute::<DraggingUpdatedImp, Imp>(bridge_dragging_updated);
            let exited_imp: Imp =
                std::mem::transmute::<DraggingExitedImp, Imp>(bridge_dragging_exited);
            let prepare_imp: Imp =
                std::mem::transmute::<PrepareDragImp, Imp>(bridge_prepare_for_drag_operation);
            let perform_imp: Imp =
                std::mem::transmute::<PerformDragImp, Imp>(bridge_perform_drag_operation);
            let conclude_imp: Imp =
                std::mem::transmute::<ConcludeDragImp, Imp>(bridge_conclude_drag_operation);
            let ended_imp: Imp =
                std::mem::transmute::<DraggingEndedImp, Imp>(bridge_dragging_ended);

            add_view_drag_method(cls, sel!(draggingEntered:), entered_imp, c"Q@:@");
            add_view_drag_method(cls, sel!(draggingUpdated:), updated_imp, c"Q@:@");
            add_view_drag_method(cls, sel!(draggingExited:), exited_imp, c"v@:@");
            add_view_drag_method(cls, sel!(prepareForDragOperation:), prepare_imp, c"B@:@");
            add_view_drag_method(cls, sel!(performDragOperation:), perform_imp, c"B@:@");
            add_view_drag_method(cls, sel!(concludeDragOperation:), conclude_imp, c"v@:@");
            add_view_drag_method(cls, sel!(draggingEnded:), ended_imp, c"v@:@");
        }
        installed.insert(cls_key);
    }

    /// Converts AppKit `draggingLocation` (window bottom-left) directly on `ns_view` into
    /// GPUI top-left local coordinates.
    unsafe fn drag_location_in_view_top_left(
        view_obj: *mut AnyObject,
        dragging_info: *mut AnyObject,
    ) -> Option<(f32, f32)> {
        let ns_view = unsafe { view_obj.cast::<NSView>().as_ref()? };
        let drag_loc: NSPoint = unsafe { msg_send![dragging_info, draggingLocation] };
        let local_pt: NSPoint = unsafe {
            msg_send![
                ns_view,
                convertPoint: drag_loc,
                fromView: ptr::null::<AnyObject>()
            ]
        };
        let y = if ns_view.isFlipped() {
            local_pt.y
        } else {
            ns_view.bounds().size.height - local_pt.y
        };
        Some((local_pt.x as f32, y as f32))
    }

    /// Returns the `NSPasteboard` attached to an `id<NSDraggingInfo>`.
    unsafe fn dragging_pasteboard(dragging_info: *mut AnyObject) -> Option<Retained<NSPasteboard>> {
        if dragging_info.is_null() {
            return None;
        }
        unsafe { msg_send![dragging_info, draggingPasteboard] }
    }

    /// Builds the list of pasteboard types accepted by the unified terminal drop bridge.
    pub(super) fn supported_drag_types() -> Retained<NSArray<NSString>> {
        let mut types: Vec<Retained<NSString>> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push_unique = |ty: Retained<NSString>| {
            if seen.insert(ty.to_string()) {
                types.push(ty);
            }
        };

        push_unique(NSString::from_str("NSFilenamesPboardType"));
        unsafe {
            push_unique(Retained::from(NSPasteboardTypeFileURL));
            push_unique(Retained::from(NSPasteboardTypePNG));
            push_unique(Retained::from(NSPasteboardTypeTIFF));
        }
        for uti in [
            "public.jpeg",
            "public.heic",
            "public.webp",
            "com.compuserve.gif",
            "public.image",
        ] {
            push_unique(NSString::from_str(uti));
        }
        let image_types = NSImage::imageTypes();
        for ty in image_types.iter() {
            push_unique(Retained::from(&*ty));
        }
        let promise_types = NSFilePromiseReceiver::readableDraggedTypes();
        for ty in promise_types.iter() {
            push_unique(Retained::from(&*ty));
        }
        NSArray::from_retained_slice(&types)
    }

    /// Returns `true` when the pasteboard advertises at least one supported file/promise/image type.
    pub(super) fn pasteboard_has_supported_payload(pasteboard: &NSPasteboard) -> bool {
        let types = supported_drag_types();
        pasteboard.availableTypeFromArray(&types).is_some()
    }

    /// Returns `true` when the pasteboard advertises at least one `NSFilePromiseReceiver` type.
    pub(super) fn pasteboard_has_file_promises(pasteboard: &NSPasteboard) -> bool {
        let promise_types = NSFilePromiseReceiver::readableDraggedTypes();
        pasteboard.availableTypeFromArray(&promise_types).is_some()
    }

    /// Formats the pasteboard's advertised UTI/type list for concise diagnostic logging.
    fn describe_pasteboard_types(pasteboard: &NSPasteboard) -> String {
        let Some(types) = pasteboard.types() else {
            return "<none>".to_string();
        };
        let names: Vec<String> = types.iter().map(|ty| ty.to_string()).collect();
        if names.is_empty() {
            "<none>".to_string()
        } else {
            names.join(", ")
        }
    }

    /// Logs a `draggingEntered:` rejection while deduplicating identical messages within 2s.
    fn log_drag_hover_entry_rejection(reason: &str) {
        static LAST_LOGGED: OnceLock<Mutex<Option<(String, std::time::Instant)>>> = OnceLock::new();
        let now = std::time::Instant::now();
        let mut guard = LAST_LOGGED
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((prev_msg, prev_time)) = guard.as_ref()
            && prev_msg == reason
            && now.saturating_duration_since(*prev_time) < std::time::Duration::from_secs(2)
        {
            return;
        }
        *guard = Some((reason.to_string(), now));
        drop(guard);
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Debug,
            "dnd.drag_hover",
            None,
            None,
            reason,
        );
    }

    /// Resolves a local `file://` `NSURL` (including macOS `file:///.file/id=...` file reference URLs)
    /// to a real POSIX `PathBuf`, logging and returning `None` for non-file or unresolvable reference URLs.
    fn resolve_local_file_url_path(url: &NSURL) -> Option<PathBuf> {
        if !url.isFileURL() {
            let scheme = url
                .scheme()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "none".to_string());
            let mut fields = serde_json::Map::new();
            fields.insert("scheme".into(), serde_json::Value::String(scheme));
            fields.insert(
                "reason".into(),
                serde_json::Value::String("non_file_url".into()),
            );
            owo_mux_core::log_structured(
                owo_mux_core::LogLevel::Debug,
                "mux::dnd",
                "dnd.file_url",
                None,
                fields,
            );
            return None;
        }
        let resolved = if url.isFileReferenceURL() {
            match url.filePathURL() {
                Some(path_url) => path_url,
                None => {
                    let desc = url
                        .absoluteString()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "<unknown>".to_string());
                    owo_mux_core::log_session_error(
                        "dnd.file_url",
                        None,
                        None,
                        &format!("unresolvable fileReferenceURL on pasteboard: {desc}"),
                    );
                    return None;
                }
            }
        } else {
            url.filePathURL().unwrap_or_else(|| Retained::from(url))
        };
        let Some(path_ns) = resolved.path() else {
            let desc = resolved
                .absoluteString()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "<unknown>".to_string());
            owo_mux_core::log_session_error(
                "dnd.file_url",
                None,
                None,
                &format!("file URL yielded no POSIX path: {desc}"),
            );
            return None;
        };
        let path_str = path_ns.to_string();
        if path_str.is_empty() {
            owo_mux_core::log_session_error(
                "dnd.file_url",
                None,
                None,
                "file URL yielded empty POSIX path",
            );
            return None;
        }
        Some(PathBuf::from(path_str))
    }

    /// Priority 1: extracts local filesystem paths via AppKit's canonical `NSURL` reading
    /// (`NSPasteboardURLReadingFileURLsOnlyKey: YES`), falling back to `pasteboardItems`
    /// `NSPasteboardTypeFileURL` strings and the legacy `NSFilenamesPboardType` string array.
    pub(super) fn extract_file_url_paths(pasteboard: &NSPasteboard) -> Vec<PathBuf> {
        let classes: Retained<NSArray<AnyClass>> = unsafe {
            let cls_obj: *const AnyClass = NSURL::class();
            msg_send![NSArray::<AnyClass>::class(), arrayWithObject: cls_obj]
        };
        let file_urls_only_key = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
        let yes = NSNumber::new_bool(true);
        let options: Retained<NSDictionary<NSString, AnyObject>> = unsafe {
            msg_send![
                NSDictionary::<NSString, AnyObject>::class(),
                dictionaryWithObject: &*yes,
                forKey: file_urls_only_key
            ]
        };
        let urls: Option<Retained<NSArray<NSURL>>> = unsafe {
            msg_send![
                pasteboard,
                readObjectsForClasses: &*classes,
                options: &*options
            ]
        };
        if let Some(urls) = urls {
            let paths: Vec<PathBuf> = urls
                .iter()
                .filter_map(|url| resolve_local_file_url_path(&url))
                .collect();
            if !paths.is_empty() {
                return paths;
            }
        }

        if let Some(items) = pasteboard.pasteboardItems() {
            let file_url_type = unsafe { NSPasteboardTypeFileURL };
            let mut paths = Vec::new();
            for item in items.iter() {
                let Some(url_str) = item.stringForType(file_url_type) else {
                    continue;
                };
                let Some(url) = NSURL::URLWithString(&url_str) else {
                    owo_mux_core::log_session_error(
                        "dnd.file_url",
                        None,
                        None,
                        &format!("malformed file URL string on pasteboard: {url_str}"),
                    );
                    continue;
                };
                if let Some(path) = resolve_local_file_url_path(&url) {
                    paths.push(path);
                }
            }
            if !paths.is_empty() {
                return paths;
            }
        }

        let legacy_type = NSString::from_str("NSFilenamesPboardType");
        if let Some(plist) = pasteboard.propertyListForType(&legacy_type) {
            let is_array: Bool =
                unsafe { msg_send![&*plist, isKindOfClass: NSArray::<AnyObject>::class()] };
            if is_array.as_bool() {
                let count: usize = unsafe { msg_send![&*plist, count] };
                let mut legacy_paths = Vec::with_capacity(count);
                for index in 0..count {
                    let item: *mut AnyObject = unsafe { msg_send![&*plist, objectAtIndex: index] };
                    if item.is_null() {
                        continue;
                    }
                    let is_string: Bool =
                        unsafe { msg_send![item, isKindOfClass: NSString::class()] };
                    if !is_string.as_bool() {
                        continue;
                    }
                    let path_str = unsafe { &*item.cast::<NSString>() }.to_string();
                    if !path_str.is_empty() {
                        legacy_paths.push(PathBuf::from(path_str));
                    }
                }
                if !legacy_paths.is_empty() {
                    return legacy_paths;
                }
            }
        }

        Vec::new()
    }

    struct RetainedFilePromises {
        op_queue: Retained<NSOperationQueue>,
        _receivers: Retained<NSArray<NSFilePromiseReceiver>>,
    }

    // Objective-C reference release (`objc_release`) is thread-safe, and we explicitly
    // release `RetainedFilePromises` on the main queue via `release_on_main_queue`.
    unsafe impl Send for RetainedFilePromises {}

    impl RetainedFilePromises {
        fn cancel_operations(&self) {
            self.op_queue.cancelAllOperations();
        }

        fn release_on_main_queue(self) {
            if MainThreadMarker::new().is_some() {
                drop(self);
            } else {
                dispatch_main_async(move || drop(self));
            }
        }
    }

    #[cfg(feature = "sim-harness")]
    struct SimPendingReceivers(Retained<NSArray<NSFilePromiseReceiver>>);

    #[cfg(feature = "sim-harness")]
    unsafe impl Send for SimPendingReceivers {}

    #[cfg(feature = "sim-harness")]
    fn sim_pending_receivers_slot() -> &'static Mutex<Vec<SimPendingReceivers>> {
        static SLOT: OnceLock<Mutex<Vec<SimPendingReceivers>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(Vec::new()))
    }

    #[cfg(feature = "sim-harness")]
    pub(super) fn sim_notify_pending_file_promises_dragging_ended() {
        let batches = {
            let mut guard = sim_pending_receivers_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for batch in batches {
            for receiver in batch.0.iter() {
                let _: () =
                    unsafe { msg_send![&*receiver, draggingEnded: ptr::null::<AnyObject>()] };
            }
        }
    }

    /// Priority 2: starts asynchronous `NSFilePromiseReceiver` materialization into a unique per-drop
    /// `0700` subdirectory, seeding `initial_paths` for mixed file-URL + promise drags and avoiding
    /// any main-thread `dataForType:` IPC calls before promises run.
    fn start_file_promise_materialization(
        pasteboard: &NSPasteboard,
        bridge: &Arc<TerminalDropBridge>,
        target: TerminalDropTarget,
        initial_paths: Vec<PathBuf>,
    ) -> Result<bool, String> {
        let classes: Retained<NSArray<AnyClass>> = unsafe {
            let cls_obj: *const AnyClass = NSFilePromiseReceiver::class();
            msg_send![NSArray::<AnyClass>::class(), arrayWithObject: cls_obj]
        };
        let receivers: Option<Retained<NSArray<NSFilePromiseReceiver>>> = unsafe {
            msg_send![
                pasteboard,
                readObjectsForClasses: &*classes,
                options: ptr::null::<AnyObject>()
            ]
        };
        let Some(receivers) = receivers else {
            return Ok(false);
        };
        if receivers.is_empty() {
            return Ok(false);
        }

        let expected_callbacks: usize = receivers
            .iter()
            .map(|receiver| {
                // AppKit may return `nil` from `-[NSFilePromiseReceiver fileNames]` before
                // `receivePromisedFilesAtDestination:` runs; read as `Option` to avoid aborting.
                let names: Option<Retained<NSArray<NSString>>> =
                    unsafe { msg_send![&*receiver, fileNames] };
                expected_promise_callbacks_for_file_names(names.map_or(0, |arr| arr.len()))
            })
            .sum();

        let cache_dir = default_drop_cache_dir().map_err(|err| err.to_string())?;
        let drop_id = next_drop_id(bridge.next_image_sequence());
        let drop_dir =
            create_per_drop_cache_subdir(&cache_dir, &drop_id).map_err(|err| err.to_string())?;
        let dest_str = NSString::from_str(&drop_dir.to_string_lossy());
        let dest_url = NSURL::fileURLWithPath_isDirectory(&dest_str, true);
        let options = NSDictionary::<AnyObject, AnyObject>::new();

        let op_queue = NSOperationQueue::new();
        let coordinator = Arc::new(PromiseBatchCoordinator::new(
            expected_callbacks,
            initial_paths,
            RetainedFilePromises {
                op_queue: Retained::clone(&op_queue),
                _receivers: Retained::clone(&receivers),
            },
        ));

        {
            let bridge = Arc::clone(bridge);
            coordinator.spawn_watchdog(
                FILE_PROMISE_TIMEOUT,
                move |expired: ExpiredPromiseBatch<RetainedFilePromises>| {
                    if let Some(retained) = expired.retained {
                        retained.cancel_operations();
                        retained.release_on_main_queue();
                    }
                    let timeout_secs = FILE_PROMISE_TIMEOUT.as_secs();
                    owo_mux_core::log_session_error(
                        "dnd.file_promise",
                        None,
                        None,
                        &format!(
                            "file promise batch timed out after {timeout_secs}s (materialized {} path(s))",
                            expired.paths.len()
                        ),
                    );
                    if !expired.paths.is_empty() {
                        bridge.push_resolved_drop(target, expired.paths);
                        bridge.push_drop_error(expired.first_error.unwrap_or_else(|| {
                            format!(
                                "some promised files timed out after {timeout_secs}s; delivered partial drop"
                            )
                        }));
                    } else {
                        bridge.push_drop_error(expired.first_error.unwrap_or_else(|| {
                            format!("promised file drag timed out after {timeout_secs}s")
                        }));
                    }
                },
            );
        }

        for receiver in receivers.iter() {
            let coordinator = Arc::clone(&coordinator);
            let bridge = Arc::clone(bridge);

            // Use raw `*mut NSURL` because AppKit may pass `nil` for `fileURL` when `err != nil`.
            let reader = RcBlock::new(move |file_url: *mut NSURL, err: *mut NSError| {
                let mut resolved_path = None;
                let mut err_message = None;
                if !err.is_null() {
                    let err_ref = unsafe { &*err };
                    err_message = Some(format!(
                        "failed to materialize promised file: {}",
                        err_ref.localizedDescription()
                    ));
                } else if !file_url.is_null() {
                    let url = unsafe { &*file_url };
                    resolved_path = resolve_local_file_url_path(url);
                }

                match coordinator.record_callback(resolved_path, err_message) {
                    PromiseBatchOutcome::Pending => {}
                    PromiseBatchOutcome::Completed {
                        paths,
                        first_error,
                        retained,
                    } => {
                        if let Some(retained) = retained {
                            retained.release_on_main_queue();
                        }
                        if !paths.is_empty() {
                            bridge.push_resolved_drop(target, paths);
                            if let Some(message) = first_error {
                                bridge.push_drop_error(message);
                            }
                        } else if let Some(message) = first_error {
                            bridge.push_drop_error(message);
                        } else {
                            bridge.push_drop_error(
                                "promised file drag produced no readable local files".to_string(),
                            );
                        }
                    }
                    PromiseBatchOutcome::Overflow(Some(path)) => {
                        bridge.push_resolved_drop(target, vec![path]);
                    }
                    PromiseBatchOutcome::Overflow(None) => {}
                    PromiseBatchOutcome::ExpiredIgnored => {
                        owo_mux_core::log_session_error(
                            "dnd.file_promise",
                            None,
                            None,
                            "ignoring late file promise callback after watchdog timeout",
                        );
                    }
                }
            });

            let _: () = unsafe {
                msg_send![
                    &*receiver,
                    receivePromisedFilesAtDestination: &*dest_url,
                    options: &*options,
                    operationQueue: &*op_queue,
                    reader: &*reader
                ]
            };
        }

        #[cfg(feature = "sim-harness")]
        {
            let mut guard = sim_pending_receivers_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.push(SimPendingReceivers(Retained::clone(&receivers)));
        }

        Ok(true)
    }

    /// Lists non-PNG image UTIs convertible via `NSBitmapImageRep` or `NSImage::initWithData`.
    fn convertible_image_pasteboard_types() -> Vec<Retained<NSString>> {
        let mut convertible_types: Vec<Retained<NSString>> = vec![
            unsafe { Retained::from(NSPasteboardTypeTIFF) },
            NSString::from_str("public.jpeg"),
            NSString::from_str("public.heic"),
            NSString::from_str("public.webp"),
            NSString::from_str("com.compuserve.gif"),
            NSString::from_str("com.adobe.pdf"),
            NSString::from_str("public.image"),
        ];
        let mut seen: HashSet<String> = convertible_types.iter().map(|s| s.to_string()).collect();
        for ty in NSImage::imageTypes().iter() {
            if seen.insert(ty.to_string()) {
                convertible_types.push(Retained::from(&*ty));
            }
        }
        convertible_types
    }

    /// Converts raw bitmap or vector/container image bytes (TIFF, JPEG, PDF, HEIC, WebP, etc.)
    /// into PNG `NSData`, falling back to `NSImage::initWithData` -> `TIFFRepresentation`.
    pub(super) fn image_data_to_png(raw: &NSData) -> Option<Retained<NSData>> {
        if raw.is_empty() {
            return None;
        }
        let props = NSDictionary::new();
        if let Some(rep) = NSBitmapImageRep::imageRepWithData(raw)
            && let Some(png) = unsafe {
                rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
            }
            .filter(|data| !data.is_empty())
        {
            return Some(png);
        }
        let image = NSImage::initWithData(NSImage::alloc(), raw)?;
        let tiff = image.TIFFRepresentation().filter(|d| !d.is_empty())?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
            .filter(|data| !data.is_empty())
    }

    /// Extracts PNG byte buffers for every image item on `pasteboard` (supporting multi-image drops),
    /// checking advertised types before calling `dataForType:` and falling back to
    /// `NSImage::initWithPasteboard` -> `TIFFRepresentation` -> PNG.
    pub(super) fn extract_pasteboard_images_png_bytes(pasteboard: &NSPasteboard) -> Vec<Vec<u8>> {
        let png_type = unsafe { NSPasteboardTypePNG };
        let png_only = NSArray::from_retained_slice(&[Retained::from(png_type)]);
        let convertible_types = convertible_image_pasteboard_types();
        let convertible_array = NSArray::from_retained_slice(&convertible_types);

        if let Some(items) = pasteboard.pasteboardItems() {
            let mut images = Vec::new();
            for item in items.iter() {
                if item.availableTypeFromArray(&png_only).is_some()
                    && let Some(direct) = item.dataForType(png_type).filter(|d| !d.is_empty())
                {
                    images.push(unsafe { direct.as_bytes_unchecked() }.to_vec());
                    continue;
                }
                if let Some(matched_ty) = item.availableTypeFromArray(&convertible_array) {
                    if let Some(raw) = item.dataForType(&matched_ty).filter(|d| !d.is_empty())
                        && let Some(png) = image_data_to_png(&raw)
                    {
                        images.push(unsafe { png.as_bytes_unchecked() }.to_vec());
                        continue;
                    }
                    // If the first matched convertible UTI failed to decode, try any other advertised
                    // convertible UTI on this item without calling `dataForType:` on unadvertised types.
                    let matched_name = matched_ty.to_string();
                    let advertised: HashSet<String> =
                        item.types().iter().map(|ty| ty.to_string()).collect();
                    for ty in &convertible_types {
                        let ty_name = ty.to_string();
                        if ty_name == matched_name || !advertised.contains(&ty_name) {
                            continue;
                        }
                        if let Some(raw) = item.dataForType(ty).filter(|d| !d.is_empty())
                            && let Some(png) = image_data_to_png(&raw)
                        {
                            images.push(unsafe { png.as_bytes_unchecked() }.to_vec());
                            break;
                        }
                    }
                }
            }
            if !images.is_empty() {
                return images;
            }
        }

        if pasteboard.availableTypeFromArray(&png_only).is_some()
            && let Some(direct) = pasteboard.dataForType(png_type).filter(|d| !d.is_empty())
        {
            return vec![unsafe { direct.as_bytes_unchecked() }.to_vec()];
        }

        if let Some(matched_ty) = pasteboard.availableTypeFromArray(&convertible_array)
            && let Some(raw) = pasteboard
                .dataForType(&matched_ty)
                .filter(|d| !d.is_empty())
            && let Some(png) = image_data_to_png(&raw)
        {
            return vec![unsafe { png.as_bytes_unchecked() }.to_vec()];
        }

        if let Some(image) = NSImage::initWithPasteboard(NSImage::alloc(), pasteboard)
            && let Some(tiff) = image.TIFFRepresentation().filter(|d| !d.is_empty())
            && let Some(png) = image_data_to_png(&tiff)
        {
            return vec![unsafe { png.as_bytes_unchecked() }.to_vec()];
        }

        Vec::new()
    }

    /// Priority 3: extracts all raw or convertible images from `pasteboard` and writes timestamped
    /// `0600` `.png` files in the `0700` drop cache.
    fn materialize_pasteboard_images(
        pasteboard: &NSPasteboard,
        bridge: &TerminalDropBridge,
    ) -> Result<Vec<PathBuf>, String> {
        let png_list = extract_pasteboard_images_png_bytes(pasteboard);
        if png_list.is_empty() {
            return Ok(Vec::new());
        }
        let cache_dir = default_drop_cache_dir().map_err(|err| err.to_string())?;
        let mut paths = Vec::with_capacity(png_list.len());
        for bytes in png_list {
            if bytes.is_empty() {
                continue;
            }
            let path =
                materialize_dropped_image_png(&cache_dir, &bytes, bridge.next_image_sequence())
                    .map_err(|err| err.to_string())?;
            paths.push(path);
        }
        Ok(paths)
    }

    /// Reads ready local file URLs from `NSPasteboard::generalPasteboard()` for `Cmd+V`.
    pub(super) fn extract_general_pasteboard_file_url_paths() -> Vec<PathBuf> {
        let pasteboard = NSPasteboard::generalPasteboard();
        let has_promises = pasteboard_has_file_promises(&pasteboard);
        filter_ready_file_url_paths(extract_file_url_paths(&pasteboard), has_promises)
    }

    /// Materializes clipboard images (e.g. `Cmd+Ctrl+Shift+4` screenshots) from
    /// `NSPasteboard::generalPasteboard()` when file URLs and plain text are absent during `Cmd+V`.
    pub(super) fn extract_general_pasteboard_image_drop_paths(
        bridge: &TerminalDropBridge,
    ) -> Result<Vec<PathBuf>, String> {
        let pasteboard = NSPasteboard::generalPasteboard();
        materialize_pasteboard_images(&pasteboard, bridge)
    }

    /// Handles `draggingEntered:` (`is_entry == true`) / `draggingUpdated:` (`is_entry == false`)
    /// directly on `GPUIView` through `TerminalDropBridge` with structured `dnd.*` diagnostics.
    unsafe fn handle_modern_drag_hover(
        this: *mut AnyObject,
        dragging_info: *mut AnyObject,
        is_entry: bool,
    ) -> NSDragOperation {
        let source = if is_entry {
            "dnd.drag_entered"
        } else {
            "dnd.drag_updated"
        };
        let Some(bridge) = lookup_bridge(this) else {
            owo_mux_core::log_session_error(
                source,
                None,
                None,
                "rejected: no TerminalDropBridge registered for NSView",
            );
            return NSDragOperation::None;
        };
        let Some(pasteboard) = (unsafe { dragging_pasteboard(dragging_info) }) else {
            owo_mux_core::log_session_error(
                source,
                None,
                None,
                "rejected: NSDraggingInfo returned nil draggingPasteboard",
            );
            return NSDragOperation::None;
        };
        let has_payload = pasteboard_has_supported_payload(&pasteboard);
        let location = unsafe { drag_location_in_view_top_left(this, dragging_info) };
        let hit_target = if has_payload {
            location.and_then(|(x, y)| bridge.hit_test_target(x, y))
        } else {
            None
        };
        let accepted = bridge.evaluate_modern_drag(is_entry, has_payload, location);
        let op = if accepted {
            let source_mask: NSDragOperation =
                unsafe { msg_send![dragging_info, draggingSourceOperationMask] };
            NSDragOperation(negotiate_drag_operation_bits(source_mask.0))
        } else {
            NSDragOperation::None
        };

        if is_entry {
            let _ = record_drag_update_transition(this, accepted, hit_target);
            if accepted {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Debug,
                    source,
                    None,
                    None,
                    &format!(
                        "accepted=true target={hit_target:?} op={} loc={location:?} types=({})",
                        op.0,
                        describe_pasteboard_types(&pasteboard)
                    ),
                );
            } else {
                let reason = if !has_payload {
                    format!(
                        "accepted=false reason=unsupported_pasteboard_types types=({})",
                        describe_pasteboard_types(&pasteboard)
                    )
                } else {
                    "accepted=false reason=no_eligible_terminal_target".to_string()
                };
                log_drag_hover_entry_rejection(&reason);
            }
        } else if record_drag_update_transition(this, accepted, hit_target) {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Debug,
                source,
                None,
                None,
                &format!(
                    "transition accepted={accepted} target={hit_target:?} op={} loc={location:?}",
                    op.0
                ),
            );
        }

        op
    }

    unsafe extern "C" fn bridge_dragging_entered(
        this: *mut AnyObject,
        _sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> NSDragOperation {
        unsafe { handle_modern_drag_hover(this, dragging_info, true) }
    }

    unsafe extern "C" fn bridge_dragging_updated(
        this: *mut AnyObject,
        _sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> NSDragOperation {
        unsafe { handle_modern_drag_hover(this, dragging_info, false) }
    }

    unsafe extern "C" fn bridge_dragging_exited(
        this: *mut AnyObject,
        _sel: Sel,
        _dragging_info: *mut AnyObject,
    ) {
        clear_drag_update_state(this);
        if let Some(bridge) = lookup_bridge(this) {
            bridge.set_drag_hover_target(None);
        }
    }

    unsafe extern "C" fn bridge_prepare_for_drag_operation(
        this: *mut AnyObject,
        _sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> Bool {
        let Some(bridge) = lookup_bridge(this) else {
            owo_mux_core::log_session_error(
                "dnd.prepare_drop",
                None,
                None,
                "prepareForDragOperation rejected: no TerminalDropBridge registered for NSView",
            );
            return Bool::NO;
        };
        let Some(pasteboard) = (unsafe { dragging_pasteboard(dragging_info) }) else {
            owo_mux_core::log_session_error(
                "dnd.prepare_drop",
                None,
                None,
                "prepareForDragOperation rejected: nil draggingPasteboard",
            );
            return Bool::NO;
        };
        if !pasteboard_has_supported_payload(&pasteboard) {
            owo_mux_core::log_session_error(
                "dnd.prepare_drop",
                None,
                None,
                &format!(
                    "prepareForDragOperation rejected: unsupported pasteboard types ({})",
                    describe_pasteboard_types(&pasteboard)
                ),
            );
            return Bool::NO;
        }
        let location = unsafe { drag_location_in_view_top_left(this, dragging_info) };
        if location
            .and_then(|(x, y)| bridge.hit_test_target(x, y))
            .is_none()
        {
            let diag = bridge.diagnostic_snapshot();
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "dnd.prepare_drop",
                None,
                None,
                &diag.format_rejection("prepareForDragOperation", location),
            );
            return Bool::NO;
        }
        Bool::YES
    }

    unsafe extern "C" fn bridge_perform_drag_operation(
        this: *mut AnyObject,
        _sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> Bool {
        clear_drag_update_state(this);
        let Some(bridge) = lookup_bridge(this) else {
            owo_mux_core::log_session_error(
                "dnd.perform_drop",
                None,
                None,
                "performDragOperation rejected: no TerminalDropBridge registered for NSView",
            );
            return Bool::NO;
        };
        let Some(pasteboard) = (unsafe { dragging_pasteboard(dragging_info) }) else {
            owo_mux_core::log_session_error(
                "dnd.perform_drop",
                None,
                None,
                "performDragOperation rejected: nil draggingPasteboard",
            );
            return Bool::NO;
        };

        bridge.set_drag_hover_target(None);
        let location = unsafe { drag_location_in_view_top_left(this, dragging_info) };
        let Some(target) = location.and_then(|(x, y)| bridge.hit_test_target(x, y)) else {
            let diag = bridge.diagnostic_snapshot();
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "dnd.perform_drop",
                None,
                None,
                &diag.format_rejection("performDragOperation", location),
            );
            return Bool::NO;
        };

        let has_file_promises = pasteboard_has_file_promises(&pasteboard);
        let file_url_paths =
            filter_ready_file_url_paths(extract_file_url_paths(&pasteboard), has_file_promises);
        let ready_url_count = file_url_paths.len();

        // When file promises are advertised, always start them even if ready file URLs also exist
        // so mixed file-URL + promise drags collect both in one batch.
        if has_file_promises {
            match start_file_promise_materialization(
                &pasteboard,
                &bridge,
                target,
                file_url_paths.clone(),
            ) {
                Ok(true) => {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Info,
                        "dnd.perform_drop",
                        None,
                        None,
                        &format!(
                            "accepted=true target={target:?} mode=promises ready_urls={ready_url_count}"
                        ),
                    );
                    return Bool::YES;
                }
                Ok(false) => {}
                Err(err) => {
                    owo_mux_core::log_session_error(
                        "dnd.perform_drop",
                        None,
                        None,
                        &format!(
                            "promise start failed target={target:?} ready_urls={ready_url_count} err={err}"
                        ),
                    );
                    if !file_url_paths.is_empty() {
                        bridge.push_resolved_drop(target, file_url_paths);
                        bridge.push_drop_error(err);
                        return Bool::YES;
                    }
                    bridge.push_drop_error(err);
                    return Bool::NO;
                }
            }
        }

        if !file_url_paths.is_empty() {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Info,
                "dnd.perform_drop",
                None,
                None,
                &format!("accepted=true target={target:?} mode=file_urls count={ready_url_count}"),
            );
            bridge.push_resolved_drop(target, file_url_paths);
            return Bool::YES;
        }

        match materialize_pasteboard_images(&pasteboard, &bridge) {
            Ok(image_paths) if !image_paths.is_empty() => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Info,
                    "dnd.perform_drop",
                    None,
                    None,
                    &format!(
                        "accepted=true target={target:?} mode=raw_images count={}",
                        image_paths.len()
                    ),
                );
                bridge.push_resolved_drop(target, image_paths);
                Bool::YES
            }
            Ok(_) => {
                let types = describe_pasteboard_types(&pasteboard);
                owo_mux_core::log_session_error(
                    "dnd.perform_drop",
                    None,
                    None,
                    &format!(
                        "performDragOperation yielded no file URLs, file promises, or image bytes (pasteboard types: {types})"
                    ),
                );
                Bool::NO
            }
            Err(err) => {
                owo_mux_core::log_session_error(
                    "dnd.perform_drop",
                    None,
                    None,
                    &format!("raw image materialization failed target={target:?} err={err}"),
                );
                bridge.push_drop_error(err);
                Bool::NO
            }
        }
    }

    unsafe extern "C" fn bridge_conclude_drag_operation(
        this: *mut AnyObject,
        _sel: Sel,
        _dragging_info: *mut AnyObject,
    ) {
        clear_drag_update_state(this);
        if let Some(bridge) = lookup_bridge(this) {
            bridge.set_drag_hover_target(None);
        }
    }

    unsafe extern "C" fn bridge_dragging_ended(
        this: *mut AnyObject,
        _sel: Sel,
        _dragging_info: *mut AnyObject,
    ) {
        clear_drag_update_state(this);
        if let Some(bridge) = lookup_bridge(this) {
            bridge.set_drag_hover_target(None);
        }
    }

    /// Live macOS `NSView` (`GPUIView`) zero-swizzle drag-and-drop bridge registration removed cleanly on `Drop`.
    pub(super) struct MacosTerminalDropObserver {
        view_key: usize,
        ns_view: Option<Retained<NSView>>,
        bridge: Arc<TerminalDropBridge>,
    }

    impl MacosTerminalDropObserver {
        pub(super) fn attach(
            ns_view_ptr: *mut c_void,
            bridge: Arc<TerminalDropBridge>,
        ) -> Option<Self> {
            let Some(_mtm) = MainThreadMarker::new() else {
                owo_mux_core::log_session_error(
                    "dnd.attach",
                    None,
                    None,
                    "MacosTerminalDropObserver::attach called off the AppKit main thread",
                );
                return None;
            };
            let Some(view_ptr) = NonNull::new(ns_view_ptr.cast::<NSView>()) else {
                owo_mux_core::log_session_error(
                    "dnd.attach",
                    None,
                    None,
                    "MacosTerminalDropObserver::attach received null NSView pointer",
                );
                return None;
            };
            let ns_view: &NSView = unsafe { view_ptr.as_ref() };
            let Some(ns_window) = ns_view.window() else {
                owo_mux_core::log_session_error(
                    "dnd.attach",
                    None,
                    None,
                    "MacosTerminalDropObserver::attach failed to resolve NSWindow from NSView pointer",
                );
                return None;
            };

            // Release GPUI's per-instance NSWindow dragged-types registration so AppKit routes
            // drags directly to GPUIView without swizzling any NSWindow method.
            ns_window.unregisterDraggedTypes();
            install_view_drag_hooks(ns_view);

            let view_key = (ns_view as *const NSView) as usize;
            view_drop_bridges()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(view_key, Arc::clone(&bridge));

            let registered = supported_drag_types();
            ns_view.registerForDraggedTypes(&registered);

            Some(Self {
                view_key,
                ns_view: Some(Retained::from(ns_view)),
                bridge,
            })
        }
    }

    impl Drop for MacosTerminalDropObserver {
        fn drop(&mut self) {
            self.bridge.set_drag_hover_target(None);
            view_drop_bridges()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.view_key);
            last_drag_update_state()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.view_key);
            if let Some(ns_view) = self.ns_view.take() {
                if MainThreadMarker::new().is_some() {
                    ns_view.unregisterDraggedTypes();
                    drop(ns_view);
                } else {
                    let raw_view = Retained::into_raw(ns_view) as usize;
                    dispatch_main_async(move || {
                        if let Some(view) = unsafe { Retained::from_raw(raw_view as *mut NSView) } {
                            view.unregisterDraggedTypes();
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use owo_mux_core::{CoreError, ExternalAppTarget, SessionId};

    use super::{
        CocoaRect, FrontmostAppInfo, PromiseBatchCoordinator, PromiseBatchOutcome,
        StageLocalBounds, StageRectHub, TerminalDropBridge, TerminalDropTarget, TopLeftScreenRect,
        WindowStageMetrics, cocoa_window_and_stage_to_top_left_screen_rect, compute_mux_frontmost,
        expected_promise_callbacks_for_file_names, filter_ready_file_url_paths,
        is_transient_promise_path, negotiate_drag_operation_bits, validate_cg_window_id,
    };

    #[test]
    fn validate_cg_window_id_accepts_positive_u32_and_rejects_non_positive_or_overflow() {
        assert_eq!(validate_cg_window_id(-1), None);
        assert_eq!(validate_cg_window_id(0), None);
        assert_eq!(validate_cg_window_id(1), Some(1));
        assert_eq!(validate_cg_window_id(4242), Some(4242));
        assert_eq!(validate_cg_window_id(u32::MAX as isize), Some(u32::MAX));
        #[cfg(target_pointer_width = "64")]
        assert_eq!(validate_cg_window_id((u32::MAX as isize) + 1), None);
    }

    #[test]
    fn cocoa_window_and_stage_to_top_left_screen_rect_handles_primary_menubar_and_secondary_displays()
     {
        let primary_borderless = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 900.0,
            },
            900.0,
            StageLocalBounds {
                x: 220.0,
                y: 0.0,
                width: 1220.0,
                height: 876.0,
            },
        );
        assert_eq!(
            primary_borderless,
            TopLeftScreenRect {
                x: 220,
                y: 0,
                width: 1220,
                height: 876,
            }
        );

        let primary_with_menubar_and_titlebar = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 847.0,
            },
            900.0,
            StageLocalBounds {
                x: 220.0,
                y: 0.0,
                width: 1220.0,
                height: 823.0,
            },
        );
        assert_eq!(
            primary_with_menubar_and_titlebar,
            TopLeftScreenRect {
                x: 220,
                y: 53,
                width: 1220,
                height: 823,
            }
        );

        let secondary_right_taller = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: 1440.0,
                y: -540.0,
                width: 2560.0,
                height: 1440.0,
            },
            900.0,
            StageLocalBounds {
                x: 240.0,
                y: 28.0,
                width: 2000.0,
                height: 1388.0,
            },
        );
        assert_eq!(
            secondary_right_taller,
            TopLeftScreenRect {
                x: 1680,
                y: 28,
                width: 2000,
                height: 1388,
            }
        );

        let secondary_left_negative_coords = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: -1920.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
            },
            900.0,
            StageLocalBounds {
                x: 200.0,
                y: 30.0,
                width: 1500.0,
                height: 1000.0,
            },
        );
        assert_eq!(
            secondary_left_negative_coords,
            TopLeftScreenRect {
                x: -1720,
                y: -150,
                width: 1500,
                height: 1000,
            }
        );

        let secondary_above_primary = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: 0.0,
                y: 900.0,
                width: 1920.0,
                height: 1080.0,
            },
            900.0,
            StageLocalBounds {
                x: 100.0,
                y: 0.0,
                width: 1720.0,
                height: 1056.0,
            },
        );
        assert_eq!(
            secondary_above_primary,
            TopLeftScreenRect {
                x: 100,
                y: -1080,
                width: 1720,
                height: 1056,
            }
        );

        let non_finite = cocoa_window_and_stage_to_top_left_screen_rect(
            CocoaRect {
                x: f64::NAN,
                y: f64::INFINITY,
                width: 100.0,
                height: 100.0,
            },
            900.0,
            StageLocalBounds {
                x: 0.0,
                y: 0.0,
                width: -5.0,
                height: f32::NAN,
            },
        );
        assert_eq!(non_finite, TopLeftScreenRect::default());
    }

    #[test]
    fn compute_mux_frontmost_matches_mux_or_registered_external_app_and_rejects_other_apps()
    -> Result<(), CoreError> {
        let target = ExternalAppTarget::new(
            Some("com.example.monitor".into()),
            Some("Render Monitor".into()),
            Some(5000),
            None,
        )?;
        let mux_pid = 1000;

        assert!(compute_mux_frontmost(
            &FrontmostAppInfo {
                pid: Some(mux_pid),
                bundle_id: Some("com.owo.mux".into()),
            },
            mux_pid,
            false,
            Some(&target),
        ));
        assert!(compute_mux_frontmost(
            &FrontmostAppInfo {
                pid: Some(5000),
                bundle_id: Some("com.other.proc".into()),
            },
            mux_pid,
            false,
            Some(&target),
        ));
        assert!(compute_mux_frontmost(
            &FrontmostAppInfo {
                pid: Some(5999),
                bundle_id: Some("COM.EXAMPLE.MONITOR".into()),
            },
            mux_pid,
            false,
            Some(&target),
        ));
        assert!(!compute_mux_frontmost(
            &FrontmostAppInfo {
                pid: Some(8888),
                bundle_id: Some("com.example.unrelated".into()),
            },
            mux_pid,
            true,
            Some(&target),
        ));
        assert!(!compute_mux_frontmost(
            &FrontmostAppInfo {
                pid: Some(5000),
                bundle_id: Some("com.example.monitor".into()),
            },
            mux_pid,
            false,
            None,
        ));
        assert!(compute_mux_frontmost(
            &FrontmostAppInfo::default(),
            mux_pid,
            true,
            Some(&target),
        ));
        assert!(!compute_mux_frontmost(
            &FrontmostAppInfo::default(),
            mux_pid,
            false,
            Some(&target),
        ));
        Ok(())
    }

    #[test]
    fn stage_rect_hub_pushes_only_on_changes_and_cleans_up_subscribers_on_drop_or_close()
    -> Result<(), CoreError> {
        let hub = Arc::new(StageRectHub::new(1000));
        let s1 = SessionId::new(1);
        let s2 = SessionId::new(2);
        let ext = ExternalAppTarget::new(Some("com.example.tool".into()), None, Some(4242), None)?;

        hub.update_window_metrics(WindowStageMetrics {
            content_cocoa_frame: CocoaRect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 872.0,
            },
            primary_screen_height: 900.0,
            mux_visible: true,
            native_fullscreen: false,
        });
        hub.update_stage_local_bounds(StageLocalBounds {
            x: 240.0,
            y: 0.0,
            width: 1200.0,
            height: 848.0,
        });
        hub.update_frontmost(FrontmostAppInfo {
            pid: Some(1000),
            bundle_id: Some("com.owo.mux".into()),
        });
        hub.update_sessions(Some(s1), [(s1, None), (s2, Some(ext.clone()))]);

        let (sub, initial) = hub
            .subscribe(s2, None)
            .ok_or(CoreError::UnknownSession(s2))?;
        assert_eq!(hub.subscriber_count(), 1);
        assert_eq!(initial.session_id, s2);
        assert!(!initial.selected);
        assert!(initial.mux_visible);
        assert!(initial.mux_frontmost);
        assert!(!initial.native_fullscreen);
        assert_eq!(
            (initial.x, initial.y, initial.width, initial.height),
            (240, 28, 1200, 848)
        );

        hub.update_frontmost(FrontmostAppInfo {
            pid: Some(4242),
            bundle_id: Some("com.example.tool".into()),
        });
        assert!(sub.try_recv().is_err());

        hub.update_frontmost(FrontmostAppInfo {
            pid: Some(9999),
            bundle_id: Some("com.example.other".into()),
        });
        let other_front = sub
            .recv()
            .ok_or_else(|| CoreError::backend("test", "expected frontmost false update"))?;
        assert!(!other_front.mux_frontmost);

        hub.update_sessions(Some(s2), [(s1, None), (s2, Some(ext.clone()))]);
        let selected_update = sub
            .recv()
            .ok_or_else(|| CoreError::backend("test", "expected selected true update"))?;
        assert!(selected_update.selected);

        hub.update_sessions(Some(s1), [(s1, None)]);
        assert_eq!(sub.recv(), None);
        assert_eq!(hub.subscriber_count(), 0);

        let (sub_s1, _) = hub
            .subscribe(s1, None)
            .ok_or(CoreError::UnknownSession(s1))?;
        assert_eq!(hub.subscriber_count(), 1);
        drop(sub_s1);
        assert_eq!(hub.subscriber_count(), 0);
        Ok(())
    }

    #[test]
    fn stage_rect_hub_emits_selected_false_and_closes_watcher_when_adopted_session_releases()
    -> Result<(), CoreError> {
        let (wakeup_signal, _wakeup_rx) = crate::wakeup::wakeup_channel();
        let hub = Arc::new(StageRectHub::new_with_wakeup(
            1000,
            Some(wakeup_signal.clone()),
        ));
        let s1 = SessionId::new(1);
        let ext = ExternalAppTarget::new(
            Some("com.example.docked".into()),
            Some("Docked".into()),
            Some(6100),
            None,
        )?;

        hub.update_sessions(Some(s1), [(s1, Some(ext.clone()))]);
        let (sub, initial) = hub
            .subscribe(s1, None)
            .ok_or(CoreError::UnknownSession(s1))?;
        assert!(initial.selected);
        assert_eq!(hub.subscriber_count(), 1);

        hub.update_sessions(Some(s1), [(s1, None)]);
        let release_frame = sub.recv().ok_or_else(|| {
            CoreError::backend("test", "expected selected=false snapshot on release")
        })?;
        assert!(!release_frame.selected);
        assert_eq!(sub.recv(), None);
        assert_eq!(hub.subscriber_count(), 0);

        hub.update_sessions(Some(s1), [(s1, Some(ext))]);
        let (sub_drop, _) = hub
            .subscribe(s1, None)
            .ok_or(CoreError::UnknownSession(s1))?;
        assert!(!wakeup_signal.is_pending());
        drop(sub_drop);
        assert!(wakeup_signal.is_pending());
        Ok(())
    }

    #[test]
    fn terminal_drop_bridge_hit_tests_bounds_gates_overlays_and_drains_events() {
        let (wakeup_signal, _wakeup_rx) = crate::wakeup::wakeup_channel();
        let bridge = TerminalDropBridge::new(wakeup_signal.clone());

        bridge.set_terminal_bounds(StageLocalBounds {
            x: 220.0,
            y: 32.0,
            width: 800.0,
            height: 600.0,
        });
        bridge.set_helper_bounds(StageLocalBounds {
            x: 1040.0,
            y: 64.0,
            width: 340.0,
            height: 568.0,
        });
        assert!(!bridge.point_hits_terminal(400.0, 200.0));
        assert_eq!(bridge.hit_test_target(1100.0, 200.0), None);

        bridge.set_can_accept_terminal_drop(true);
        assert!(bridge.point_hits_terminal(220.0, 32.0));
        assert_eq!(
            bridge.hit_test_target(500.0, 300.0),
            Some(TerminalDropTarget::CenterTerminal)
        );
        assert!(!bridge.point_hits_terminal(219.9, 300.0));
        assert!(!bridge.point_hits_terminal(1020.0, 300.0));
        assert!(!bridge.point_hits_terminal(500.0, 632.0));
        assert!(!bridge.point_hits_terminal(f32::NAN, 100.0));

        // Enabling Helper target routes right-panel coordinates to HelperTerminal.
        bridge.set_can_accept_helper_drop(true);
        assert_eq!(
            bridge.hit_test_target(1100.0, 200.0),
            Some(TerminalDropTarget::HelperTerminal)
        );

        bridge.set_drag_hover_target(Some(TerminalDropTarget::CenterTerminal));
        assert_eq!(
            bridge.drain_events().0,
            Some(TerminalDropTarget::CenterTerminal)
        );
        assert!(wakeup_signal.is_pending());

        // Opening an overlay/WebView on center clears center hover immediately.
        bridge.set_can_accept_terminal_drop(false);
        assert_eq!(bridge.drain_events().0, None);
        assert!(!bridge.point_hits_terminal(500.0, 300.0));
        // Helper remains eligible when only center is occluded (e.g. center WebView).
        assert_eq!(
            bridge.hit_test_target(1100.0, 200.0),
            Some(TerminalDropTarget::HelperTerminal)
        );

        bridge.set_can_accept_terminal_drop(true);
        bridge.set_drag_hover_target(Some(TerminalDropTarget::HelperTerminal));
        bridge.push_resolved_drop(
            TerminalDropTarget::HelperTerminal,
            vec![PathBuf::from("/tmp/shot.png")],
        );
        bridge.push_drop_error("promise failed".to_string());

        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert_eq!(
            drops,
            vec![(
                TerminalDropTarget::HelperTerminal,
                vec![PathBuf::from("/tmp/shot.png")]
            )]
        );
        assert_eq!(errors, vec!["promise failed".to_string()]);

        let (hover_after, drops_after, errors_after) = bridge.drain_events();
        assert_eq!(hover_after, None);
        assert!(drops_after.is_empty());
        assert!(errors_after.is_empty());

        assert_eq!(bridge.next_image_sequence(), 1);
        assert_eq!(bridge.next_image_sequence(), 2);
    }

    #[test]
    fn terminal_drop_bridge_accepts_window_entry_outside_terminal_then_tracks_hover_and_drop() {
        let (wakeup_signal, _wakeup_rx) = crate::wakeup::wakeup_channel();
        let bridge = TerminalDropBridge::new(wakeup_signal);

        bridge.set_terminal_bounds(StageLocalBounds {
            x: 220.0,
            y: 32.0,
            width: 800.0,
            height: 600.0,
        });
        bridge.set_can_accept_terminal_drop(true);

        // Entering NSWindow over the left sidebar (outside terminal_bounds) must return true
        // so AppKit keeps sending draggingUpdated:, without highlighting.
        assert!(bridge.evaluate_modern_drag(true, true, Some((40.0, 200.0))));
        assert_eq!(bridge.drain_events().0, None);
        assert!(!bridge.point_hits_terminal(40.0, 200.0));

        // Moving across the sidebar still keeps hover off and rejects drop over chrome.
        assert!(!bridge.evaluate_modern_drag(false, true, Some((100.0, 200.0))));
        assert_eq!(bridge.drain_events().0, None);

        // Moving into terminal_bounds turns hover highlight on and accepts the drag.
        assert!(bridge.evaluate_modern_drag(false, true, Some((400.0, 200.0))));
        assert_eq!(
            bridge.drain_events().0,
            Some(TerminalDropTarget::CenterTerminal)
        );
        assert!(bridge.point_hits_terminal(400.0, 200.0));

        // Delivering the drop clears hover and queues the dropped path.
        bridge.push_resolved_drop(
            TerminalDropTarget::CenterTerminal,
            vec![PathBuf::from("/tmp/screenshot.png")],
        );
        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert_eq!(
            drops,
            vec![(
                TerminalDropTarget::CenterTerminal,
                vec![PathBuf::from("/tmp/screenshot.png")]
            )]
        );
        assert!(errors.is_empty());

        // Unsupported pasteboard or occluded terminal rejects entry.
        assert!(!bridge.evaluate_modern_drag(true, false, Some((400.0, 200.0))));
        bridge.set_can_accept_terminal_drop(false);
        assert!(!bridge.evaluate_modern_drag(true, true, Some((400.0, 200.0))));
        assert_eq!(bridge.drain_events().0, None);
    }

    #[test]
    fn terminal_drop_bridge_diagnostic_state_and_center_sub_bar_bounds() {
        let (wakeup_signal, _wakeup_rx) = crate::wakeup::wakeup_channel();
        let bridge = TerminalDropBridge::new(wakeup_signal);

        // Enclosing center-terminal-panel bounds covering the 40px sub-bar (y=73..113)
        // plus the terminal canvas below it (y=113..757).
        let center_panel = StageLocalBounds {
            x: 285.0,
            y: 73.0,
            width: 906.0,
            height: 684.0,
        };
        let helper_panel = StageLocalBounds {
            x: 1191.0,
            y: 73.0,
            width: 360.0,
            height: 684.0,
        };
        bridge.set_terminal_bounds(center_panel);
        bridge.set_helper_bounds(helper_panel);
        bridge.set_can_accept_terminal_drop(true);
        bridge.set_can_accept_helper_drop(false);

        assert_eq!(
            bridge.diagnostic_state(),
            (center_panel, helper_panel, (true, false))
        );
        // Point inside the 40px center-session-sub-bar hits CenterTerminal.
        assert_eq!(
            bridge.hit_test_target(600.0, 90.0),
            Some(TerminalDropTarget::CenterTerminal)
        );
        // Point above center-terminal-panel (in ambient sliver) misses.
        assert_eq!(bridge.hit_test_target(600.0, 40.0), None);
        // Switching to a webview clears center acceptance immediately.
        bridge.set_can_accept_terminal_drop(false);
        assert_eq!(
            bridge.diagnostic_state(),
            (center_panel, helper_panel, (false, false))
        );
        assert_eq!(bridge.hit_test_target(600.0, 90.0), None);
    }

    #[test]
    fn drag_operation_mask_negotiates_copy_generic_link_move_with_copy_fallback() {
        const COPY: usize = 1;
        const LINK: usize = 2;
        const GENERIC: usize = 4;
        const MOVE: usize = 16;

        assert_eq!(
            negotiate_drag_operation_bits(COPY | GENERIC | LINK | MOVE),
            COPY
        );
        assert_eq!(
            negotiate_drag_operation_bits(GENERIC | LINK | MOVE),
            GENERIC
        );
        assert_eq!(negotiate_drag_operation_bits(LINK | MOVE), LINK);
        assert_eq!(negotiate_drag_operation_bits(MOVE), MOVE);
        assert_eq!(negotiate_drag_operation_bits(0), COPY);
    }

    #[test]
    fn transient_promise_url_filter_broadens_nsird_container_tmp_and_preserves_broken_symlinks()
    -> Result<(), std::io::Error> {
        assert!(is_transient_promise_path(std::path::Path::new(
            "/var/folders/xx/T/TemporaryItems/NSIRD_screencaptureui_abc/Screenshot.png"
        )));
        assert!(is_transient_promise_path(std::path::Path::new(
            "/var/folders/xx/T/screencaptureui/Screenshot.png"
        )));
        assert!(is_transient_promise_path(std::path::Path::new(
            "/var/folders/xx/T/NSIRD_Mail_xyz/Attachment.pdf"
        )));
        assert!(is_transient_promise_path(std::path::Path::new(
            "/Users/me/Library/Containers/com.apple.mail/Data/tmp/Attachment.pdf"
        )));
        assert!(is_transient_promise_path(std::path::Path::new(
            "/Users/me/Library/Group Containers/group.com.apple.notes/tmp/Note.png"
        )));
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/Users/me/Desktop/Screenshot.png"
        )));
        // Plain /tmp or project tmp (outside macOS Containers) must not be treated as container tmp.
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/tmp/Screenshot.png"
        )));
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/Users/me/projects/app/tmp/Screenshot.png"
        )));
        // Sibling directory names and filenames containing substrings must not falsely match.
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/Users/me/projects/temporaryitems-docs/readme.md"
        )));
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/Users/me/Desktop/screencaptureui_notes.txt"
        )));

        let existing = std::env::current_exe()?;
        let filtered_with_promises = filter_ready_file_url_paths(
            vec![
                PathBuf::from("/var/folders/xx/T/TemporaryItems/screencaptureui/shot.png"),
                PathBuf::from("/nonexistent/path/that/does/not/exist.png"),
                existing.clone(),
            ],
            true,
        );
        assert_eq!(filtered_with_promises, vec![existing.clone()]);

        // An existing file under a TemporaryItems directory is kept when no file promise is present,
        // and deferred only when the pasteboard advertises a file promise.
        let test_root = std::env::temp_dir().join(format!("owo-dnd-test-{}", std::process::id()));
        let temp_dir = test_root.join("TemporaryItems");
        std::fs::create_dir_all(&temp_dir)?;
        let temp_file = temp_dir.join("real-file.txt");
        std::fs::write(&temp_file, b"ok")?;

        assert_eq!(
            filter_ready_file_url_paths(vec![temp_file.clone()], false),
            vec![temp_file.clone()]
        );
        assert!(filter_ready_file_url_paths(vec![temp_file.clone()], true).is_empty());

        // Broken symlinks exist via symlink_metadata and must not be silently dropped.
        #[cfg(unix)]
        {
            let broken_link = test_root.join("broken-symlink.txt");
            let _ = std::fs::remove_file(&broken_link);
            std::os::unix::fs::symlink("/nonexistent/target/for/broken/link", &broken_link)?;
            assert!(!broken_link.exists());
            assert_eq!(
                filter_ready_file_url_paths(vec![broken_link.clone()], false),
                vec![broken_link]
            );
        }

        let _ = std::fs::remove_dir_all(&test_root);
        Ok(())
    }

    #[test]
    fn promise_batch_coordinator_watchdog_flushes_and_ignores_late_callbacks_after_expiry()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::mpsc;
        use std::time::Duration;

        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let coordinator = Arc::new(PromiseBatchCoordinator::new(
            2,
            vec![PathBuf::from("/tmp/initial-ready.txt")],
            DropCounter(Arc::clone(&dropped)),
        ));
        let (tx, rx) = mpsc::channel();
        coordinator.spawn_watchdog(Duration::from_millis(30), move |expired| {
            drop(expired.retained);
            let _ = tx.send(expired.paths);
        });

        // Deliver only 1 of 2 expected callbacks, then let the watchdog expire.
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/promise-1.png")), None),
            PromiseBatchOutcome::Pending
        ));
        assert!(coordinator.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        let flushed = rx.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(
            flushed,
            vec![
                PathBuf::from("/tmp/initial-ready.txt"),
                PathBuf::from("/tmp/promise-1.png"),
            ]
        );
        assert!(!coordinator.is_retained());
        assert!(coordinator.is_completed());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        // Late callbacks after watchdog expiry must return ExpiredIgnored (never double-drop).
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/late-promise-2.png")), None),
            PromiseBatchOutcome::ExpiredIgnored
        ));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn promise_batch_coordinator_watchdog_does_not_fire_after_normal_completion() {
        use std::sync::mpsc;
        use std::time::Duration;

        let coordinator = Arc::new(PromiseBatchCoordinator::new(1, Vec::new(), ()));
        let (tx, rx) = mpsc::channel();
        coordinator.spawn_watchdog(Duration::from_millis(40), move |_| {
            let _ = tx.send(());
        });

        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/ok.png")), None),
            PromiseBatchOutcome::Completed { .. }
        ));
        assert!(coordinator.is_completed());
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());
    }

    #[test]
    fn promise_batch_coordinator_collects_mixed_and_concurrent_callbacks_atomically()
    -> Result<(), Box<dyn std::error::Error>> {
        #[derive(Debug)]
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let coordinator = PromiseBatchCoordinator::new(
            3,
            vec![PathBuf::from("/tmp/ready-0.txt")],
            DropCounter(Arc::clone(&dropped)),
        );
        assert!(coordinator.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/p1.png")), None),
            PromiseBatchOutcome::Pending
        ));
        assert!(coordinator.is_retained());

        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/p2.png")), None),
            PromiseBatchOutcome::Pending
        ));
        assert!(coordinator.is_retained());

        let outcome = coordinator.record_callback(Some(PathBuf::from("/tmp/p3.png")), None);
        let PromiseBatchOutcome::Completed {
            paths,
            first_error,
            retained,
        } = outcome
        else {
            return Err(format!("expected Completed, got {outcome:?}").into());
        };
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/tmp/ready-0.txt"),
                PathBuf::from("/tmp/p1.png"),
                PathBuf::from("/tmp/p2.png"),
                PathBuf::from("/tmp/p3.png"),
            ]
        );
        assert_eq!(first_error, None);
        assert!(retained.is_some());
        drop(retained);
        assert!(!coordinator.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        // Extra callback after normal (non-expired) completion yields Overflow.
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/extra.png")), None),
            PromiseBatchOutcome::Overflow(Some(ref p)) if p == &PathBuf::from("/tmp/extra.png")
        ));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn promise_expected_callbacks_ignores_multiple_file_types_and_completes_on_first_callback() {
        for file_names_len in [0usize, 1usize] {
            let expected = expected_promise_callbacks_for_file_names(file_names_len);
            assert_eq!(expected, 1);
            let coordinator = PromiseBatchCoordinator::new(expected, Vec::new(), ());
            assert!(matches!(
                coordinator.record_callback(Some(PathBuf::from("/tmp/a.png")), None),
                PromiseBatchOutcome::Completed { .. }
            ));
            assert!(!coordinator.is_retained());
        }

        let expected_multi = expected_promise_callbacks_for_file_names(3);
        assert_eq!(expected_multi, 3);
        let coordinator = PromiseBatchCoordinator::new(expected_multi, Vec::new(), ());
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/1.png")), None),
            PromiseBatchOutcome::Pending
        ));
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/2.png")), None),
            PromiseBatchOutcome::Pending
        ));
        assert!(matches!(
            coordinator.record_callback(Some(PathBuf::from("/tmp/3.png")), None),
            PromiseBatchOutcome::Completed { .. }
        ));
        assert!(!coordinator.is_retained());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn supported_drag_types_includes_legacy_filenames_and_image_utis() {
        let types: Vec<String> = super::macos_ffi::supported_drag_types()
            .iter()
            .map(|ty| ty.to_string())
            .collect();
        for expected in [
            "NSFilenamesPboardType",
            "public.file-url",
            "public.png",
            "public.tiff",
            "public.jpeg",
            "public.heic",
            "public.webp",
            "com.compuserve.gif",
            "public.image",
        ] {
            assert!(
                types.iter().any(|ty| ty == expected),
                "supported_drag_types missing {expected}; got {types:?}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pasteboard_accepts_legacy_filenames_and_extracts_file_paths() {
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
        use objc2_foundation::{NSArray, NSString};

        let pb = NSPasteboard::pasteboardWithUniqueName();
        let legacy_type = NSString::from_str("NSFilenamesPboardType");
        let declared = NSArray::from_retained_slice(&[Retained::clone(&legacy_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        let filename_list = NSArray::from_retained_slice(&[
            NSString::from_str("/tmp/finder-one.txt"),
            NSString::from_str("/tmp/finder two.png"),
        ]);
        let plist_obj: &AnyObject = filename_list.as_ref();
        assert!(unsafe { pb.setPropertyList_forType(plist_obj, &legacy_type) });

        assert!(super::macos_ffi::pasteboard_has_supported_payload(&pb));
        assert_eq!(
            super::macos_ffi::extract_file_url_paths(&pb),
            vec![
                PathBuf::from("/tmp/finder-one.txt"),
                PathBuf::from("/tmp/finder two.png"),
            ]
        );
        let _: () = unsafe { objc2::msg_send![&*pb, releaseGlobally] };

        let pb_url = NSPasteboard::pasteboardWithUniqueName();
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let declared_url = NSArray::from_retained_slice(&[Retained::from(file_url_type)]);
        let _ = unsafe { pb_url.declareTypes_owner(&declared_url, None) };
        let url_str = NSString::from_str("file:///tmp/screenshot%201.png");
        assert!(pb_url.setString_forType(&url_str, file_url_type));

        assert!(super::macos_ffi::pasteboard_has_supported_payload(&pb_url));
        assert_eq!(
            super::macos_ffi::extract_file_url_paths(&pb_url),
            vec![PathBuf::from("/tmp/screenshot 1.png")]
        );
        let _: () = unsafe { objc2::msg_send![&*pb_url, releaseGlobally] };
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pasteboard_extracts_multiple_raw_images_and_decodes_pdf_via_nsimage_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        use objc2::rc::Retained;
        use objc2::runtime::ProtocolObject;
        use objc2_app_kit::{
            NSPasteboard, NSPasteboardItem, NSPasteboardTypePNG, NSPasteboardWriting,
        };
        use objc2_foundation::{NSArray, NSData};

        fn make_1x1_png(rgba: [u8; 4]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
            let mut out = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut out, 1, 1);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header()?;
                writer.write_image_data(&rgba)?;
            }
            Ok(out)
        }

        let png_a = make_1x1_png([255, 0, 0, 255])?;
        let png_b = make_1x1_png([0, 255, 0, 255])?;
        let png_type = unsafe { NSPasteboardTypePNG };

        let item_a = NSPasteboardItem::new();
        assert!(item_a.setData_forType(&NSData::with_bytes(&png_a), png_type));
        let item_b = NSPasteboardItem::new();
        assert!(item_b.setData_forType(&NSData::with_bytes(&png_b), png_type));

        let pb = NSPasteboard::pasteboardWithUniqueName();
        let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = vec![
            ProtocolObject::from_retained(item_a),
            ProtocolObject::from_retained(item_b),
        ];
        let items_array = NSArray::from_retained_slice(&writers);
        assert!(pb.writeObjects(&items_array));

        let extracted = super::macos_ffi::extract_pasteboard_images_png_bytes(&pb);
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0], png_a);
        assert_eq!(extracted[1], png_b);
        let _: () = unsafe { objc2::msg_send![&*pb, releaseGlobally] };

        // Minimal valid 1-page PDF (not directly decodable by NSBitmapImageRep::imageRepWithData)
        // must decode to PNG via the NSImage::initWithData -> TIFFRepresentation fallback.
        let minimal_pdf = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >> endobj\n\
xref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n\
trailer << /Size 4 /Root 1 0 R >>\nstartxref\n183\n%%EOF\n";
        let pdf_data = NSData::with_bytes(minimal_pdf);
        let decoded_png = super::macos_ffi::image_data_to_png(&pdf_data)
            .ok_or("PDF must decode to PNG via NSImage::initWithData fallback")?;
        let decoded_bytes = unsafe { decoded_png.as_bytes_unchecked() };
        assert!(decoded_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cg_window_id_from_ns_view_returns_none_for_null_ptr() {
        assert_eq!(
            super::macos_ffi::cg_window_id_from_ns_view(std::ptr::null_mut()),
            None
        );
    }

    #[test]
    fn ensure_window_first_responder_from_ns_view_returns_false_for_null_ptr() {
        assert!(!super::ensure_window_first_responder_from_ns_view(
            std::ptr::null_mut()
        ));
    }

    #[test]
    fn drop_bridge_diagnostic_snapshot_formats_acceptance_and_bounds() {
        let (wakeup_signal, _wakeup_rx) = crate::wakeup::wakeup_channel();
        let bridge = TerminalDropBridge::new(wakeup_signal);
        let center_bounds = StageLocalBounds {
            x: 240.0,
            y: 88.0,
            width: 800.0,
            height: 600.0,
        };
        let helper_bounds = StageLocalBounds {
            x: 1052.0,
            y: 88.0,
            width: 360.0,
            height: 600.0,
        };
        bridge.set_can_accept_terminal_drop(true);
        bridge.set_terminal_bounds(center_bounds);
        bridge.set_can_accept_helper_drop(false);
        bridge.set_helper_bounds(helper_bounds);

        let diag = bridge.diagnostic_snapshot();
        assert!(diag.can_accept_center);
        assert_eq!(diag.center_bounds, center_bounds);
        assert!(!diag.can_accept_helper);
        assert_eq!(diag.helper_bounds, helper_bounds);

        let msg = diag.format_rejection("performDragOperation", Some((12.5, 44.0)));
        assert!(msg.contains("performDragOperation rejected:"));
        assert!(msg.contains("loc=Some((12.5, 44.0))"));
        assert!(msg.contains("can_accept_center=true"));
        assert!(msg.contains("center_bounds="));
        assert!(msg.contains("can_accept_helper=false"));
        assert!(msg.contains("helper_bounds="));
    }
}
