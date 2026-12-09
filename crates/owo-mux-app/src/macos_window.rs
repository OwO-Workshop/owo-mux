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

/// Returns `true` for transient macOS screenshot/promise staging paths (e.g. a `TemporaryItems`,
/// `screencaptureui`, or `NSIRD_screencaptureui*` parent directory component) that must not
/// short-circuit `NSFilePromiseReceiver` materialization when a file promise is present.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_transient_promise_path(path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    parent.components().any(|component| {
        let std::path::Component::Normal(os_str) = component else {
            return false;
        };
        let lower = os_str.to_string_lossy().to_ascii_lowercase();
        lower == "temporaryitems"
            || lower == "screencaptureui"
            || lower.starts_with("nsird_screencaptureui")
    })
}

/// Filters pasteboard file URLs to existing local paths, deferring transient macOS staging paths
/// only when the pasteboard also advertises a file promise (`NSFilePromiseReceiver`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn filter_ready_file_url_paths(
    paths: Vec<PathBuf>,
    has_file_promises: bool,
) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| path.exists() && (!has_file_promises || !is_transient_promise_path(path)))
        .collect()
}

/// Shared state bridging AppKit `NSDraggingDestination` events for terminal drops
/// (`NSFilenamesPboardType`, `public.file-url`, `NSFilePromiseReceiver`, `NSImage::imageTypes()`,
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

    /// Returns `(can_accept_center_drop, can_accept_helper_drop)` for regression tests.
    #[cfg(test)]
    pub fn acceptance_flags(&self) -> (bool, bool) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (guard.can_accept_center_drop, guard.can_accept_helper_drop)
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

/// Completion step returned by `InFlightPromiseRetainer::finish_one`.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromiseBatchStep {
    /// More promise callbacks are still pending; retained resources remain alive.
    Pending,
    /// The final expected callback completed and released retained resources.
    Completed,
    /// An extra callback arrived after the batch had already completed.
    Overflow,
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

/// Maximum time to wait for a multi-file `NSFilePromiseReceiver` batch before flushing partial
/// paths or reporting a timeout error and releasing retained AppKit objects.
#[cfg(any(target_os = "macos", test))]
const FILE_PROMISE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Retains async file-promise resources (`NSOperationQueue` and `NSFilePromiseReceiver`s)
/// until every expected promise callback has finished or the timeout watchdog expires, then drops
/// them exactly once.
#[cfg(any(target_os = "macos", test))]
struct InFlightPromiseRetainer<T> {
    remaining: std::sync::atomic::AtomicUsize,
    retained: Mutex<Option<T>>,
    done_cv: std::sync::Condvar,
}

#[cfg(any(target_os = "macos", test))]
impl<T> InFlightPromiseRetainer<T> {
    /// Creates a retainer keeping `payload` alive until `expected_callbacks` completions arrive.
    fn new(expected_callbacks: usize, payload: T) -> Self {
        Self {
            remaining: std::sync::atomic::AtomicUsize::new(expected_callbacks),
            retained: Mutex::new((expected_callbacks > 0).then_some(payload)),
            done_cv: std::sync::Condvar::new(),
        }
    }

    /// Records one completed callback and drops the retained payload once the count reaches zero.
    fn finish_one(&self) -> PromiseBatchStep {
        let prev = self.remaining.try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |current| current.checked_sub(1),
        );
        match prev {
            Ok(1) => {
                let released = {
                    let mut guard = self
                        .retained
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let released = guard.take();
                    self.done_cv.notify_all();
                    released
                };
                drop(released);
                PromiseBatchStep::Completed
            }
            Ok(_) => PromiseBatchStep::Pending,
            Err(_) => PromiseBatchStep::Overflow,
        }
    }

    /// Forces completion if callbacks are still pending, releasing retained resources once.
    /// Returns `true` iff this call transitioned the batch from pending to completed.
    fn expire(&self) -> bool {
        let prev = self.remaining.swap(0, std::sync::atomic::Ordering::AcqRel);
        if prev == 0 {
            return false;
        }
        let released = {
            let mut guard = self
                .retained
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let released = guard.take();
            self.done_cv.notify_all();
            released
        };
        drop(released);
        true
    }

    /// Returns `true` once all callbacks have completed or the watchdog has expired the batch.
    fn is_completed(&self) -> bool {
        self.remaining.load(std::sync::atomic::Ordering::Acquire) == 0
    }

    /// Spawns a bounded watchdog thread that wakes immediately on normal completion or invokes
    /// `on_timeout` once after `timeout` if callbacks stall.
    fn spawn_watchdog(
        self: &Arc<Self>,
        timeout: std::time::Duration,
        on_timeout: impl FnOnce() + Send + 'static,
    ) where
        T: Send + 'static,
    {
        let retainer = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("owo-dnd-promise-watchdog".to_string())
            .spawn(move || {
                let deadline = std::time::Instant::now() + timeout;
                let mut guard = retainer
                    .retained
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                while guard.is_some() {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait_for = deadline.saturating_duration_since(now);
                    let (next_guard, wait_res) = retainer
                        .done_cv
                        .wait_timeout(guard, wait_for)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard = next_guard;
                    if wait_res.timed_out() {
                        break;
                    }
                }
                drop(guard);
                if retainer.expire() {
                    on_timeout();
                }
            });
    }

    /// Returns `true` while the retained payload is still held alive.
    #[cfg(test)]
    fn is_retained(&self) -> bool {
        self.retained
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

/// RAII handle owning the AppKit `NSWindow` terminal drag-and-drop bridge registration.
pub struct TerminalDropObserver {
    #[cfg(target_os = "macos")]
    _inner: macos_ffi::MacosTerminalDropObserver,
}

impl TerminalDropObserver {
    /// Registers dragged types (`NSFilenamesPboardType`, `public.file-url`,
    /// `NSFilePromiseReceiver`, `public.png`, `public.tiff`, `public.jpeg`, `public.heic`,
    /// `public.image`) on the GPUI `NSWindow` and bridges terminal drops into `bridge`.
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
    use std::ffi::{CStr, c_char, c_void};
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
        NSWindowButton,
        NSWindowDidChangeScreenNotification, NSWindowDidDeminiaturizeNotification,
        NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
        NSWindowDidMiniaturizeNotification, NSWindowDidMoveNotification,
        NSWindowDidResizeNotification, NSWindowStyleMask, NSWindowTitleVisibility, NSWorkspace,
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
        BorderlessFullScreenState, CocoaRect, FILE_PROMISE_TIMEOUT, FrontmostAppInfo,
        InFlightPromiseRetainer, PromiseBatchStep, StageRectHub, TerminalDropBridge,
        TerminalDropTarget,
        WindowStageMetrics, expected_promise_callbacks_for_file_names, filter_ready_file_url_paths,
        negotiate_drag_operation_bits, validate_cg_window_id,
    };

    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    /// Queries `[[ns_view window] windowNumber]` on the AppKit main thread and validates it as a `CGWindowID`.
    pub(super) fn cg_window_id_from_ns_view(ns_view: *mut c_void) -> Option<u32> {
        if ns_view.is_null() {
            return None;
        }
        unsafe {
            let window_sel = sel_registerName(c"window".as_ptr());
            if window_sel.is_null() {
                return None;
            }
            let send_window: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const c_void);
            let ns_window = send_window(ns_view, window_sel);
            if ns_window.is_null() {
                return None;
            }
            let number_sel = sel_registerName(c"windowNumber".as_ptr());
            if number_sel.is_null() {
                return None;
            }
            let send_number: unsafe extern "C" fn(*mut c_void, *const c_void) -> isize =
                std::mem::transmute(objc_msgSend as *const c_void);
            let window_number = send_number(ns_window, number_sel);
            validate_cg_window_id(window_number)
        }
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

    /// Shows or hides the 3 standard macOS window traffic-light buttons on `ns_window`.
    fn set_standard_window_buttons_hidden(ns_window: &NSWindow, hidden: bool) {
        for button_kind in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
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
        let saved = BorderlessFullScreenState {
            saved_frame: cocoa_rect_from_ns_rect(ns_window.frame()),
            saved_style_mask: current_mask.bits(),
            saved_titlebar_transparent: ns_window.titlebarAppearsTransparent(),
            saved_title_visibility: ns_window.titleVisibility().0,
        };

        let app = NSApplication::sharedApplication(mtm);
        app.setPresentationOptions(
            NSApplicationPresentationOptions::AutoHideDock
                | NSApplicationPresentationOptions::AutoHideMenuBar,
        );
        ns_window.setStyleMask(current_mask | NSWindowStyleMask::FullSizeContentView);
        ns_window.setTitlebarAppearsTransparent(true);
        ns_window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        set_standard_window_buttons_hidden(&ns_window, true);
        ns_window.setFrame_display(screen.frame(), true);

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
            set_standard_window_buttons_hidden(&ns_window, false);
            ns_window.setFrame_display(ns_rect_from_cocoa_rect(saved.saved_frame), true);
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

            let window_names: [&NSNotificationName; 7] = unsafe {
                [
                    NSWindowDidMoveNotification,
                    NSWindowDidResizeNotification,
                    NSWindowDidChangeScreenNotification,
                    NSWindowDidMiniaturizeNotification,
                    NSWindowDidDeminiaturizeNotification,
                    NSWindowDidEnterFullScreenNotification,
                    NSWindowDidExitFullScreenNotification,
                ]
            };
            let window_obj: &AnyObject = &ns_window;
            for name in window_names {
                let win_ref = Retained::clone(&ns_window);
                let hub_ref = Arc::clone(&hub);
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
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
    type PerformDragImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool;
    type ConcludeDragImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);

    #[derive(Clone, Copy)]
    struct OriginalWindowDragImps {
        dragging_entered: Option<DraggingEnteredImp>,
        dragging_updated: Option<DraggingUpdatedImp>,
        dragging_exited: Option<DraggingExitedImp>,
        perform_drag_operation: Option<PerformDragImp>,
        conclude_drag_operation: Option<ConcludeDragImp>,
    }

    static WINDOW_DROP_BRIDGES: OnceLock<Mutex<HashMap<usize, Arc<TerminalDropBridge>>>> =
        OnceLock::new();
    static ORIGINAL_DRAG_IMPS: OnceLock<Mutex<HashMap<usize, OriginalWindowDragImps>>> =
        OnceLock::new();

    fn window_drop_bridges() -> &'static Mutex<HashMap<usize, Arc<TerminalDropBridge>>> {
        WINDOW_DROP_BRIDGES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn original_drag_imps() -> &'static Mutex<HashMap<usize, OriginalWindowDragImps>> {
        ORIGINAL_DRAG_IMPS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn lookup_bridge(window_obj: *mut AnyObject) -> Option<Arc<TerminalDropBridge>> {
        window_drop_bridges()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(window_obj as usize))
            .cloned()
    }

    fn lookup_original_imps(window_obj: *mut AnyObject) -> Option<OriginalWindowDragImps> {
        // Use Objective-C `-class` rather than `object_getClass` so KVO dynamic subclasses
        // (`NSKVONotifying_GPUIWindow`) resolve to the true underlying window class.
        let mut cls: *const AnyClass = unsafe { msg_send![window_obj, class] };
        let imps_map = original_drag_imps()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !cls.is_null() {
            if let Some(imps) = imps_map.get(&(cls as usize)).copied() {
                return Some(imps);
            }
            cls = unsafe { objc2::ffi::class_getSuperclass(cls.cast()).cast() };
        }
        None
    }

    /// Replaces or adds `sel` on `cls` with `replacement`, returning the previous `Imp` if one existed
    /// and was not already pointing to `replacement`. Falls back to `class_addMethod` so subclasses
    /// inheriting or omitting `NSDraggingDestination` selectors are always hooked cleanly.
    unsafe fn replace_instance_method(
        cls: *const AnyClass,
        sel: Sel,
        replacement: Imp,
        fallback_types: &CStr,
    ) -> Option<Imp> {
        let method = unsafe { objc2::ffi::class_getInstanceMethod(cls.cast(), sel) };
        let prev_imp = if method.is_null() {
            None
        } else {
            unsafe { objc2::ffi::method_getImplementation(method) }
        };
        if prev_imp.is_some_and(|imp| std::ptr::fn_addr_eq(imp, replacement)) {
            return None;
        }
        let type_encoding = if method.is_null() {
            fallback_types.as_ptr()
        } else {
            let encoded = unsafe { objc2::ffi::method_getTypeEncoding(method) };
            if encoded.is_null() {
                fallback_types.as_ptr()
            } else {
                encoded
            }
        };
        let added = unsafe {
            objc2::ffi::class_addMethod(cls.cast_mut().cast(), sel, replacement, type_encoding)
        };
        if added.as_bool() {
            return prev_imp;
        }
        if method.is_null() {
            let msg = format!(
                "failed to install drag hook {} on window class",
                sel.name().to_string_lossy()
            );
            owo_mux_core::log_session_error("dnd.hook", None, None, &msg);
            eprintln!("owo-mux: warning: {msg}");
            return None;
        }
        unsafe { objc2::ffi::method_setImplementation(method, replacement) }
    }

    /// Installs the `NSDraggingDestination` trampolines once per runtime `NSWindow` class.
    fn install_window_drag_hooks(ns_window: &NSWindow) {
        let window_obj: *const AnyObject = (ns_window as *const NSWindow).cast();
        let cls: *const AnyClass = unsafe { msg_send![window_obj, class] };
        if cls.is_null() {
            let msg = "NSWindow returned null class while installing drag hooks";
            owo_mux_core::log_session_error("dnd.hook", None, None, msg);
            eprintln!("owo-mux: warning: {msg}");
            return;
        }
        let cls_key = cls as usize;
        let mut imps_map = original_drag_imps()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if imps_map.contains_key(&cls_key) {
            return;
        }

        let cls_ptr = cls;
        let orig = unsafe {
            let entered_imp: Imp = std::mem::transmute::<DraggingEnteredImp, Imp>(
                bridge_dragging_entered,
            );
            let updated_imp: Imp = std::mem::transmute::<DraggingUpdatedImp, Imp>(
                bridge_dragging_updated,
            );
            let exited_imp: Imp = std::mem::transmute::<DraggingExitedImp, Imp>(
                bridge_dragging_exited,
            );
            let perform_imp: Imp = std::mem::transmute::<PerformDragImp, Imp>(
                bridge_perform_drag_operation,
            );
            let conclude_imp: Imp = std::mem::transmute::<ConcludeDragImp, Imp>(
                bridge_conclude_drag_operation,
            );

            OriginalWindowDragImps {
                dragging_entered: replace_instance_method(
                    cls_ptr,
                    sel!(draggingEntered:),
                    entered_imp,
                    c"Q@:@",
                )
                .map(|imp| std::mem::transmute::<Imp, DraggingEnteredImp>(imp)),
                dragging_updated: replace_instance_method(
                    cls_ptr,
                    sel!(draggingUpdated:),
                    updated_imp,
                    c"Q@:@",
                )
                .map(|imp| std::mem::transmute::<Imp, DraggingUpdatedImp>(imp)),
                dragging_exited: replace_instance_method(
                    cls_ptr,
                    sel!(draggingExited:),
                    exited_imp,
                    c"v@:@",
                )
                .map(|imp| std::mem::transmute::<Imp, DraggingExitedImp>(imp)),
                perform_drag_operation: replace_instance_method(
                    cls_ptr,
                    sel!(performDragOperation:),
                    perform_imp,
                    c"B@:@",
                )
                .map(|imp| std::mem::transmute::<Imp, PerformDragImp>(imp)),
                conclude_drag_operation: replace_instance_method(
                    cls_ptr,
                    sel!(concludeDragOperation:),
                    conclude_imp,
                    c"v@:@",
                )
                .map(|imp| std::mem::transmute::<Imp, ConcludeDragImp>(imp)),
            }
        };
        imps_map.insert(cls_key, orig);
    }

    /// Converts AppKit `draggingLocation` (window bottom-left) to GPUI top-left local coordinates.
    unsafe fn drag_location_in_window_top_left(
        window_obj: *mut AnyObject,
        dragging_info: *mut AnyObject,
    ) -> Option<(f32, f32)> {
        let ns_window = unsafe { window_obj.cast::<NSWindow>().as_ref()? };
        let drag_loc: NSPoint = unsafe { msg_send![dragging_info, draggingLocation] };
        if let Some(content_view) = ns_window.contentView() {
            let local_pt: NSPoint = unsafe {
                msg_send![
                    &*content_view,
                    convertPoint: drag_loc,
                    fromView: ptr::null::<AnyObject>()
                ]
            };
            let y = if content_view.isFlipped() {
                local_pt.y
            } else {
                content_view.bounds().size.height - local_pt.y
            };
            return Some((local_pt.x as f32, y as f32));
        }
        let content_height = ns_window.contentRectForFrameRect(ns_window.frame()).size.height;
        Some((drag_loc.x as f32, (content_height - drag_loc.y) as f32))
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
        owo_mux_core::log_session_error("dnd.drag_hover", None, None, reason);
    }

    /// Resolves a local `file://` `NSURL` (including macOS `file:///.file/id=...` file reference URLs)
    /// to a real POSIX `PathBuf`, returning `None` for non-file or unresolvable reference URLs.
    fn resolve_local_file_url_path(url: &NSURL) -> Option<PathBuf> {
        if !url.isFileURL() {
            return None;
        }
        let resolved = if url.isFileReferenceURL() {
            url.filePathURL()?
        } else {
            url.filePathURL().unwrap_or_else(|| Retained::from(url))
        };
        let path_str = resolved.path()?.to_string();
        (!path_str.is_empty()).then(|| PathBuf::from(path_str))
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

    /// Priority 2: starts asynchronous `NSFilePromiseReceiver` materialization into a unique per-drop
    /// `0700` subdirectory, snapshotting raw pasteboard image bytes as a fallback if promise delivery fails.
    fn start_file_promise_materialization(
        pasteboard: &NSPasteboard,
        bridge: &Arc<TerminalDropBridge>,
        target: TerminalDropTarget,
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
            .map(|receiver| expected_promise_callbacks_for_file_names(receiver.fileNames().len()))
            .sum();

        let fallback_image = Arc::new(Mutex::new(snapshot_pasteboard_image_bytes(pasteboard)));

        let cache_dir = default_drop_cache_dir().map_err(|err| err.to_string())?;
        let drop_id = next_drop_id(bridge.next_image_sequence());
        let drop_dir =
            create_per_drop_cache_subdir(&cache_dir, &drop_id).map_err(|err| err.to_string())?;
        let dest_str = NSString::from_str(&drop_dir.to_string_lossy());
        let dest_url = NSURL::fileURLWithPath_isDirectory(&dest_str, true);
        let options = NSDictionary::<AnyObject, AnyObject>::new();
        struct RetainedFilePromises {
            _op_queue: Retained<NSOperationQueue>,
            _receivers: Retained<NSArray<NSFilePromiseReceiver>>,
        }
        // Objective-C reference release (`objc_release`) is thread-safe, and this wrapper
        // only keeps the queue and receivers retained until dropped once on final callback.
        unsafe impl Send for RetainedFilePromises {}

        let op_queue = NSOperationQueue::new();
        let retainer = Arc::new(InFlightPromiseRetainer::new(
            expected_callbacks,
            RetainedFilePromises {
                _op_queue: Retained::clone(&op_queue),
                _receivers: Retained::clone(&receivers),
            },
        ));
        let collected = Arc::new(Mutex::new(Vec::<PathBuf>::with_capacity(expected_callbacks)));
        let first_error = Arc::new(Mutex::new(None::<String>));

        {
            let collected = Arc::clone(&collected);
            let first_error = Arc::clone(&first_error);
            let fallback_image = Arc::clone(&fallback_image);
            let cache_dir = cache_dir.clone();
            let bridge = Arc::clone(bridge);
            retainer.spawn_watchdog(FILE_PROMISE_TIMEOUT, move || {
                let paths = std::mem::take(
                    &mut *collected
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                let error_msg = first_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let fallback_snapshot = fallback_image
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let timeout_secs = FILE_PROMISE_TIMEOUT.as_secs();
                owo_mux_core::log_session_error(
                    "dnd.file_promise",
                    None,
                    None,
                    &format!(
                        "file promise batch timed out after {timeout_secs}s (materialized {} path(s))",
                        paths.len()
                    ),
                );
                if !paths.is_empty() {
                    bridge.push_resolved_drop(target, paths);
                    bridge.push_drop_error(error_msg.unwrap_or_else(|| {
                        format!(
                            "some promised files timed out after {timeout_secs}s; delivered partial drop"
                        )
                    }));
                } else if let Some(png_bytes) =
                    fallback_snapshot.and_then(PasteboardImageSnapshot::into_png_bytes)
                {
                    match materialize_dropped_image_png(
                        &cache_dir,
                        &png_bytes,
                        bridge.next_image_sequence(),
                    ) {
                        Ok(fallback_path) => {
                            bridge.push_resolved_drop(target, vec![fallback_path]);
                        }
                        Err(fallback_err) => {
                            bridge.push_drop_error(
                                error_msg.unwrap_or_else(|| fallback_err.to_string()),
                            );
                        }
                    }
                } else {
                    bridge.push_drop_error(error_msg.unwrap_or_else(|| {
                        format!("promised file drag timed out after {timeout_secs}s")
                    }));
                }
            });
        }

        for receiver in receivers.iter() {
            let retainer = Arc::clone(&retainer);
            let collected = Arc::clone(&collected);
            let first_error = Arc::clone(&first_error);
            let fallback_image = Arc::clone(&fallback_image);
            let cache_dir = cache_dir.clone();
            let bridge = Arc::clone(bridge);

            // Use raw `*mut NSURL` because AppKit may pass `nil` for `fileURL` when `err != nil`.
            let reader = RcBlock::new(move |file_url: *mut NSURL, err: *mut NSError| {
                let mut resolved_path = None;
                if !err.is_null() {
                    let err_ref = unsafe { &*err };
                    let mut err_guard = first_error
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if err_guard.is_none() {
                        *err_guard = Some(format!(
                            "failed to materialize promised file: {}",
                            err_ref.localizedDescription()
                        ));
                    }
                } else if !file_url.is_null() {
                    let url = unsafe { &*file_url };
                    resolved_path = resolve_local_file_url_path(url);
                }

                match retainer.finish_one() {
                    PromiseBatchStep::Completed => {
                        let mut paths = std::mem::take(
                            &mut *collected
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()),
                        );
                        if let Some(path) = resolved_path {
                            paths.push(path);
                        }
                        let error_msg = first_error
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .take();
                        let fallback_snapshot = fallback_image
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .take();
                        if !paths.is_empty() {
                            bridge.push_resolved_drop(target, paths);
                            if let Some(message) = error_msg {
                                bridge.push_drop_error(message);
                            }
                        } else if let Some(png_bytes) =
                            fallback_snapshot.and_then(PasteboardImageSnapshot::into_png_bytes)
                        {
                            match materialize_dropped_image_png(
                                &cache_dir,
                                &png_bytes,
                                bridge.next_image_sequence(),
                            ) {
                                Ok(fallback_path) => {
                                    bridge.push_resolved_drop(target, vec![fallback_path]);
                                }
                                Err(fallback_err) => {
                                    bridge.push_drop_error(
                                        error_msg.unwrap_or_else(|| fallback_err.to_string()),
                                    );
                                }
                            }
                        } else if let Some(message) = error_msg {
                            bridge.push_drop_error(message);
                        } else {
                            bridge.push_drop_error(
                                "promised file drag produced no readable local files".to_string(),
                            );
                        }
                    }
                    PromiseBatchStep::Pending => {
                        if let Some(path) = resolved_path {
                            let mut guard = collected
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.push(path);
                            if retainer.is_completed() {
                                let late_paths = std::mem::take(&mut *guard);
                                drop(guard);
                                if !late_paths.is_empty() {
                                    bridge.push_resolved_drop(target, late_paths);
                                }
                            }
                        }
                    }
                    PromiseBatchStep::Overflow => {
                        if let Some(path) = resolved_path {
                            bridge.push_resolved_drop(target, vec![path]);
                        }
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

        Ok(true)
    }

    /// Raw pasteboard image bytes captured cheaply on the AppKit main thread so PNG conversion
    /// only runs off-thread if a file promise fails.
    enum PasteboardImageSnapshot {
        Png(Vec<u8>),
        RawBitmap(Vec<u8>),
    }

    impl PasteboardImageSnapshot {
        fn into_png_bytes(self) -> Option<Vec<u8>> {
            match self {
                Self::Png(bytes) => (!bytes.is_empty()).then_some(bytes),
                Self::RawBitmap(raw) => {
                    if raw.is_empty() {
                        return None;
                    }
                    let data = NSData::with_bytes(&raw);
                    let png = bitmap_data_to_png(&data)?;
                    Some(unsafe { png.as_bytes_unchecked() }.to_vec())
                }
            }
        }
    }

    /// Lists non-PNG image UTIs convertible via `NSBitmapImageRep`.
    fn convertible_image_pasteboard_types() -> Vec<Retained<NSString>> {
        let mut convertible_types: Vec<Retained<NSString>> = vec![
            unsafe { Retained::from(NSPasteboardTypeTIFF) },
            NSString::from_str("public.jpeg"),
            NSString::from_str("public.heic"),
            NSString::from_str("public.webp"),
            NSString::from_str("com.compuserve.gif"),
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

    /// Snapshots direct PNG or raw convertible image bytes from `pasteboard` without running
    /// synchronous `NSBitmapImageRep` PNG compression on the AppKit main thread.
    fn snapshot_pasteboard_image_bytes(
        pasteboard: &NSPasteboard,
    ) -> Option<PasteboardImageSnapshot> {
        let png_type = unsafe { NSPasteboardTypePNG };
        if let Some(direct) = pasteboard.dataForType(png_type).filter(|d| !d.is_empty()) {
            return Some(PasteboardImageSnapshot::Png(
                unsafe { direct.as_bytes_unchecked() }.to_vec(),
            ));
        }
        if let Some(items) = pasteboard.pasteboardItems() {
            for item in items.iter() {
                if let Some(direct) = item.dataForType(png_type).filter(|d| !d.is_empty()) {
                    return Some(PasteboardImageSnapshot::Png(
                        unsafe { direct.as_bytes_unchecked() }.to_vec(),
                    ));
                }
            }
        }

        let convertible_types = convertible_image_pasteboard_types();
        for ty in &convertible_types {
            if let Some(raw) = pasteboard.dataForType(ty).filter(|d| !d.is_empty()) {
                return Some(PasteboardImageSnapshot::RawBitmap(
                    unsafe { raw.as_bytes_unchecked() }.to_vec(),
                ));
            }
        }
        if let Some(items) = pasteboard.pasteboardItems() {
            for item in items.iter() {
                for ty in &convertible_types {
                    if let Some(raw) = item.dataForType(ty).filter(|d| !d.is_empty()) {
                        return Some(PasteboardImageSnapshot::RawBitmap(
                            unsafe { raw.as_bytes_unchecked() }.to_vec(),
                        ));
                    }
                }
            }
        }

        None
    }

    /// Converts raw image bytes via `NSBitmapImageRep` into PNG `NSData`.
    fn bitmap_data_to_png(raw: &NSData) -> Option<Retained<NSData>> {
        let rep = NSBitmapImageRep::imageRepWithData(raw)?;
        let props = NSDictionary::new();
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
            .filter(|data| !data.is_empty())
    }

    /// Extracts PNG bytes from `pasteboard` across direct PNG, convertible image UTIs (iterating all
    /// `pasteboardItems()`), and `NSImage::initWithPasteboard` -> `TIFFRepresentation` -> PNG fallback.
    pub(super) fn extract_pasteboard_image_png_bytes(pasteboard: &NSPasteboard) -> Option<Vec<u8>> {
        let png_type = unsafe { NSPasteboardTypePNG };
        if let Some(direct) = pasteboard.dataForType(png_type).filter(|d| !d.is_empty()) {
            return Some(unsafe { direct.as_bytes_unchecked() }.to_vec());
        }
        if let Some(items) = pasteboard.pasteboardItems() {
            for item in items.iter() {
                if let Some(direct) = item.dataForType(png_type).filter(|d| !d.is_empty()) {
                    return Some(unsafe { direct.as_bytes_unchecked() }.to_vec());
                }
            }
        }

        let convertible_types = convertible_image_pasteboard_types();

        for ty in &convertible_types {
            if let Some(raw) = pasteboard.dataForType(ty).filter(|d| !d.is_empty())
                && let Some(png) = bitmap_data_to_png(&raw)
            {
                return Some(unsafe { png.as_bytes_unchecked() }.to_vec());
            }
        }
        if let Some(items) = pasteboard.pasteboardItems() {
            for item in items.iter() {
                for ty in &convertible_types {
                    if let Some(raw) = item.dataForType(ty).filter(|d| !d.is_empty())
                        && let Some(png) = bitmap_data_to_png(&raw)
                    {
                        return Some(unsafe { png.as_bytes_unchecked() }.to_vec());
                    }
                }
            }
        }

        if let Some(image) = NSImage::initWithPasteboard(NSImage::alloc(), pasteboard)
            && let Some(tiff) = image.TIFFRepresentation().filter(|d| !d.is_empty())
            && let Some(png) = bitmap_data_to_png(&tiff)
        {
            return Some(unsafe { png.as_bytes_unchecked() }.to_vec());
        }

        None
    }

    /// Priority 3: extracts raw or convertible image bytes from `pasteboard` and writes a
    /// timestamped `0600` `.png` in the `0700` drop cache.
    fn materialize_pasteboard_image(
        pasteboard: &NSPasteboard,
        bridge: &TerminalDropBridge,
    ) -> Result<Option<PathBuf>, String> {
        let Some(bytes) = extract_pasteboard_image_png_bytes(pasteboard) else {
            return Ok(None);
        };
        if bytes.is_empty() {
            return Ok(None);
        }
        let cache_dir = default_drop_cache_dir().map_err(|err| err.to_string())?;
        let path = materialize_dropped_image_png(&cache_dir, &bytes, bridge.next_image_sequence())
            .map_err(|err| err.to_string())?;
        Ok(Some(path))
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
        match materialize_pasteboard_image(&pasteboard, bridge)? {
            Some(path) => Ok(vec![path]),
            None => Ok(Vec::new()),
        }
    }

    /// Handles `draggingEntered:` (`is_entry == true`) / `draggingUpdated:` (`is_entry == false`)
    /// through `TerminalDropBridge`; returns `None` only when no bridge or pasteboard is attached.
    unsafe fn handle_modern_drag_hover(
        this: *mut AnyObject,
        dragging_info: *mut AnyObject,
        is_entry: bool,
    ) -> Option<NSDragOperation> {
        let bridge = lookup_bridge(this)?;
        let pasteboard = unsafe { dragging_pasteboard(dragging_info)? };
        let has_payload = pasteboard_has_supported_payload(&pasteboard);
        let location = unsafe { drag_location_in_window_top_left(this, dragging_info) };
        let accepted = bridge.evaluate_modern_drag(is_entry, has_payload, location);
        if is_entry && !accepted {
            let reason = if !has_payload {
                format!(
                    "draggingEntered rejected: unsupported pasteboard types ({})",
                    describe_pasteboard_types(&pasteboard)
                )
            } else {
                "draggingEntered rejected: no terminal or helper target can accept drops"
                    .to_string()
            };
            log_drag_hover_entry_rejection(&reason);
        }
        Some(if accepted {
            let source_mask: NSDragOperation =
                unsafe { msg_send![dragging_info, draggingSourceOperationMask] };
            NSDragOperation(negotiate_drag_operation_bits(source_mask.0))
        } else {
            NSDragOperation::None
        })
    }

    unsafe extern "C" fn bridge_dragging_entered(
        this: *mut AnyObject,
        sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> NSDragOperation {
        if let Some(op) = unsafe { handle_modern_drag_hover(this, dragging_info, true) } {
            return op;
        }
        if let Some(orig) = lookup_original_imps(this).and_then(|imps| imps.dragging_entered) {
            unsafe { orig(this, sel, dragging_info) }
        } else {
            NSDragOperation::None
        }
    }

    unsafe extern "C" fn bridge_dragging_updated(
        this: *mut AnyObject,
        sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> NSDragOperation {
        if let Some(op) = unsafe { handle_modern_drag_hover(this, dragging_info, false) } {
            return op;
        }
        if let Some(orig) = lookup_original_imps(this).and_then(|imps| imps.dragging_updated) {
            unsafe { orig(this, sel, dragging_info) }
        } else {
            NSDragOperation::None
        }
    }

    unsafe extern "C" fn bridge_dragging_exited(
        this: *mut AnyObject,
        sel: Sel,
        dragging_info: *mut AnyObject,
    ) {
        if let Some(bridge) = lookup_bridge(this) {
            bridge.set_drag_hover_target(None);
        }
        if let Some(orig) = lookup_original_imps(this).and_then(|imps| imps.dragging_exited) {
            unsafe { orig(this, sel, dragging_info) };
        }
    }

    unsafe extern "C" fn bridge_perform_drag_operation(
        this: *mut AnyObject,
        sel: Sel,
        dragging_info: *mut AnyObject,
    ) -> Bool {
        if let Some(bridge) = lookup_bridge(this)
            && let Some(pasteboard) = unsafe { dragging_pasteboard(dragging_info) }
        {
            bridge.set_drag_hover_target(None);
            let Some(target) = unsafe { drag_location_in_window_top_left(this, dragging_info) }
                .and_then(|(x, y)| bridge.hit_test_target(x, y))
            else {
                owo_mux_core::log_session_error(
                    "dnd.perform_drop",
                    None,
                    None,
                    "performDragOperation rejected: drop location outside active terminal/helper target",
                );
                return Bool::NO;
            };

            let has_file_promises = pasteboard_has_file_promises(&pasteboard);
            let file_url_paths = filter_ready_file_url_paths(
                extract_file_url_paths(&pasteboard),
                has_file_promises,
            );
            if !file_url_paths.is_empty() {
                bridge.push_resolved_drop(target, file_url_paths);
                return Bool::YES;
            }

            match start_file_promise_materialization(&pasteboard, &bridge, target) {
                Ok(true) => return Bool::YES,
                Ok(false) => {}
                Err(err) => {
                    bridge.push_drop_error(err);
                    return Bool::NO;
                }
            }

            match materialize_pasteboard_image(&pasteboard, &bridge) {
                Ok(Some(image_path)) => {
                    bridge.push_resolved_drop(target, vec![image_path]);
                    return Bool::YES;
                }
                Ok(None) => {
                    let types = describe_pasteboard_types(&pasteboard);
                    owo_mux_core::log_session_error(
                        "dnd.perform_drop",
                        None,
                        None,
                        &format!(
                            "performDragOperation yielded no file URLs, file promises, or image bytes (pasteboard types: {types})"
                        ),
                    );
                    return Bool::NO;
                }
                Err(err) => {
                    bridge.push_drop_error(err);
                    return Bool::NO;
                }
            }
        }

        if let Some(orig) = lookup_original_imps(this).and_then(|imps| imps.perform_drag_operation) {
            unsafe { orig(this, sel, dragging_info) }
        } else {
            Bool::NO
        }
    }

    unsafe extern "C" fn bridge_conclude_drag_operation(
        this: *mut AnyObject,
        sel: Sel,
        dragging_info: *mut AnyObject,
    ) {
        if let Some(bridge) = lookup_bridge(this) {
            bridge.set_drag_hover_target(None);
        }
        if let Some(orig) = lookup_original_imps(this).and_then(|imps| imps.conclude_drag_operation)
        {
            unsafe { orig(this, sel, dragging_info) };
        }
    }

    /// Live macOS `NSWindow` drag-and-drop bridge registration removed cleanly on `Drop`.
    pub(super) struct MacosTerminalDropObserver {
        window_key: usize,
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
            let Some(ns_window) = ns_window_from_view_ptr(ns_view_ptr) else {
                owo_mux_core::log_session_error(
                    "dnd.attach",
                    None,
                    None,
                    "MacosTerminalDropObserver::attach failed to resolve NSWindow from NSView pointer",
                );
                return None;
            };
            install_window_drag_hooks(&ns_window);

            let window_key = (&*ns_window as *const NSWindow) as usize;
            window_drop_bridges()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(window_key, Arc::clone(&bridge));

            let registered = supported_drag_types();
            ns_window.registerForDraggedTypes(&registered);

            Some(Self { window_key, bridge })
        }
    }

    impl Drop for MacosTerminalDropObserver {
        fn drop(&mut self) {
            self.bridge.set_drag_hover_target(None);
            window_drop_bridges()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.window_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use owo_mux_core::{CoreError, ExternalAppTarget, SessionId};

    use super::{
        CocoaRect, FrontmostAppInfo, InFlightPromiseRetainer, PromiseBatchStep, StageLocalBounds,
        StageRectHub, TerminalDropBridge, TerminalDropTarget, TopLeftScreenRect,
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
    fn drag_operation_mask_negotiates_copy_generic_link_move_with_copy_fallback() {
        const COPY: usize = 1;
        const LINK: usize = 2;
        const GENERIC: usize = 4;
        const MOVE: usize = 16;

        assert_eq!(negotiate_drag_operation_bits(COPY | GENERIC | LINK | MOVE), COPY);
        assert_eq!(negotiate_drag_operation_bits(GENERIC | LINK | MOVE), GENERIC);
        assert_eq!(negotiate_drag_operation_bits(LINK | MOVE), LINK);
        assert_eq!(negotiate_drag_operation_bits(MOVE), MOVE);
        assert_eq!(negotiate_drag_operation_bits(0), COPY);
    }

    #[test]
    fn transient_promise_url_filter_excludes_screencapture_and_missing_paths()
    -> Result<(), std::io::Error> {
        assert!(is_transient_promise_path(std::path::Path::new(
            "/var/folders/xx/T/TemporaryItems/NSIRD_screencaptureui_abc/Screenshot.png"
        )));
        assert!(is_transient_promise_path(std::path::Path::new(
            "/var/folders/xx/T/screencaptureui/Screenshot.png"
        )));
        assert!(!is_transient_promise_path(std::path::Path::new(
            "/Users/me/Desktop/Screenshot.png"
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
        let temp_dir = std::env::temp_dir().join(format!(
            "owo-dnd-test-{}/TemporaryItems",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir)?;
        let temp_file = temp_dir.join("real-file.txt");
        std::fs::write(&temp_file, b"ok")?;

        assert_eq!(
            filter_ready_file_url_paths(vec![temp_file.clone()], false),
            vec![temp_file.clone()]
        );
        assert!(filter_ready_file_url_paths(vec![temp_file.clone()], true).is_empty());

        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("owo-dnd-test-{}", std::process::id())),
        );
        Ok(())
    }

    #[test]
    fn in_flight_promise_retainer_watchdog_flushes_and_releases_on_timeout() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let retainer = Arc::new(InFlightPromiseRetainer::new(
            2,
            DropCounter(Arc::clone(&dropped)),
        ));
        let (tx, rx) = mpsc::channel();
        retainer.spawn_watchdog(Duration::from_millis(30), move || {
            let _ = tx.send(());
        });

        // Deliver only 1 of 2 expected callbacks, then let the watchdog expire.
        assert_eq!(retainer.finish_one(), PromiseBatchStep::Pending);
        assert!(retainer.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(()));
        assert!(!retainer.is_retained());
        assert!(retainer.is_completed());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        // Any late callback after timeout must return Overflow without double-dropping.
        assert_eq!(retainer.finish_one(), PromiseBatchStep::Overflow);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn in_flight_promise_retainer_watchdog_does_not_fire_after_normal_completion() {
        use std::sync::mpsc;
        use std::time::Duration;

        let retainer = Arc::new(InFlightPromiseRetainer::new(1, ()));
        let (tx, rx) = mpsc::channel();
        retainer.spawn_watchdog(Duration::from_millis(40), move || {
            let _ = tx.send(());
        });

        assert_eq!(retainer.finish_one(), PromiseBatchStep::Completed);
        assert!(retainer.is_completed());
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());
    }

    #[test]
    fn in_flight_promise_retainer_keeps_resources_alive_until_final_callback() {
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let retainer = InFlightPromiseRetainer::new(3, DropCounter(Arc::clone(&dropped)));
        assert!(retainer.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        assert_eq!(retainer.finish_one(), PromiseBatchStep::Pending);
        assert!(retainer.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        assert_eq!(retainer.finish_one(), PromiseBatchStep::Pending);
        assert!(retainer.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        assert_eq!(retainer.finish_one(), PromiseBatchStep::Completed);
        assert!(!retainer.is_retained());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        assert_eq!(retainer.finish_one(), PromiseBatchStep::Overflow);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn promise_expected_callbacks_ignores_multiple_file_types_and_completes_on_first_callback() {
        // Multi-UTI NSFilePromiseReceiver (e.g. fileTypes = ["public.png", "public.image"])
        // with empty or single fileNames must expect exactly 1 callback and complete immediately.
        for file_names_len in [0usize, 1usize] {
            let expected = expected_promise_callbacks_for_file_names(file_names_len);
            assert_eq!(expected, 1);
            let retainer = InFlightPromiseRetainer::new(expected, ());
            assert_eq!(retainer.finish_one(), PromiseBatchStep::Completed);
            assert!(!retainer.is_retained());
        }

        // Multiple promised files expect one callback per file name.
        let expected_multi = expected_promise_callbacks_for_file_names(3);
        assert_eq!(expected_multi, 3);
        let retainer = InFlightPromiseRetainer::new(expected_multi, ());
        assert_eq!(retainer.finish_one(), PromiseBatchStep::Pending);
        assert_eq!(retainer.finish_one(), PromiseBatchStep::Pending);
        assert_eq!(retainer.finish_one(), PromiseBatchStep::Completed);
        assert!(!retainer.is_retained());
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
}
