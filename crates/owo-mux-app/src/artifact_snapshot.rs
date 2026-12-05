//! Offscreen full-desktop (`1440×900`) macOS `WKWebView` snapshotter and bounded GPUI `RenderImage` thumbnail cache.
//!
//! Renders hovered Artifacts inside a lazily created, reusable offscreen `1440×900` `WKWebView`
//! (zero `NSWindow`, zero Dock icon, zero focus stealing, zero Screen Recording TCC) and converts
//! the resulting desktop screenshot into a BGRA8 `gpui::RenderImage` for native Metal painting.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use owo_mux_core::{CoreError, ResolvedArtifact, is_allowed_navigation_url};

/// Virtual desktop viewport width in logical points rendered by the offscreen `WKWebView` (`1440×900` 16:10 desktop).
pub const SNAPSHOT_VIEWPORT_WIDTH_PX: f64 = 1_440.0;
/// Virtual desktop viewport height in logical points rendered by the offscreen `WKWebView` (`1440×900` 16:10 desktop).
pub const SNAPSHOT_VIEWPORT_HEIGHT_PX: f64 = 900.0;
/// Requested `WKSnapshotConfiguration.snapshotWidth` in points (`720` produces crisp `720×450` or Retina `1440×900` 16:10 bitmaps).
pub const SNAPSHOT_TARGET_WIDTH_PX: f64 = 720.0;
/// Paint settle delay in milliseconds after `webView:didFinishNavigation:` so CSS grids, web fonts, SVG, and Canvas finish painting.
pub const SNAPSHOT_PAINT_SETTLE_MS: u64 = 120;
/// Safety timeout in milliseconds before a hanging navigation or snapshot fails cleanly with a typed error.
pub const SNAPSHOT_TIMEOUT_MS: u64 = 5_000;
/// Maximum number of desktop thumbnail `RenderImage`s retained in the bounded LRU memory cache.
pub const SNAPSHOT_CACHE_MAX_ENTRIES: usize = 24;
/// Bytes per 8-bit BGRA/RGBA pixel (`PROG-051`).
const BYTES_PER_PIXEL: usize = 4;

/// Decoded desktop screenshot texture and physical pixel dimensions produced by the offscreen `WKWebView` snapshotter.
#[derive(Clone)]
pub struct CapturedArtifactSnapshot {
    /// Single-frame BGRA8 `gpui::RenderImage` ready for synchronous `gpui::img(ImageSource::Render(...))` painting.
    pub image: Arc<RenderImage>,
    /// Physical captured image width in pixels.
    pub width: u32,
    /// Physical captured image height in pixels.
    pub height: u32,
}

impl std::fmt::Debug for CapturedArtifactSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturedArtifactSnapshot")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// Content freshness discriminator embedded inside `ArtifactSnapshotCacheKey` so edited local files invalidate cached thumbnails automatically.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArtifactSnapshotRevision {
    /// Local filesystem entry modification timestamp (nanoseconds since Unix epoch) and byte length.
    FileStamp {
        /// Modification timestamp in nanoseconds since Unix epoch (saturating to `0` for pre-epoch timestamps).
        modified_nanos: u128,
        /// Exact file size in bytes.
        len: u64,
    },
    /// Monotonic `ArtifactServer` hot-reload revision used when filesystem metadata is unavailable.
    ServerRevision(u64),
    /// Remote `http(s)://` live URL revision tag.
    LiveUrl,
}

/// Cache key uniquely identifying an Artifact's desktop thumbnail across hovers and edits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactSnapshotCacheKey {
    /// Canonical filesystem path or normalized URL identifying the Artifact source.
    pub target: String,
    /// Freshness stamp invalidating the entry whenever the source file changes.
    pub revision: ArtifactSnapshotRevision,
}

impl ArtifactSnapshotCacheKey {
    /// Constructs a cache key from an explicit target identifier and revision stamp.
    pub fn new(target: impl Into<String>, revision: ArtifactSnapshotRevision) -> Self {
        Self {
            target: target.into(),
            revision,
        }
    }

    /// Derives a cache key for a `ResolvedArtifact`, reading filesystem `mtime` and byte length for local targets.
    pub fn from_resolved(artifact: &ResolvedArtifact, server_revision: Option<u64>) -> Self {
        match artifact {
            ResolvedArtifact::Url { url } => {
                Self::new(url.clone(), ArtifactSnapshotRevision::LiveUrl)
            }
            ResolvedArtifact::LocalFile {
                root_dir,
                entry_relative_path,
            }
            | ResolvedArtifact::LocalDirectory {
                root_dir,
                entry_relative_path,
            }
            | ResolvedArtifact::WasmModule {
                root_dir,
                entry_relative_path,
            } => {
                let entry_path = root_dir.join(entry_relative_path);
                let revision = file_stamp_for_path(&entry_path).unwrap_or_else(|| {
                    ArtifactSnapshotRevision::ServerRevision(server_revision.unwrap_or(0))
                });
                Self::new(entry_path.to_string_lossy().into_owned(), revision)
            }
        }
    }
}

/// Reads `(mtime_nanos, byte_len)` for `path` without panicking on missing files or pre-epoch clocks (`RULE-025`).
fn file_stamp_for_path(path: &Path) -> Option<ArtifactSnapshotRevision> {
    let metadata = fs::metadata(path).ok()?;
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |dur| dur.as_nanos());
    Some(ArtifactSnapshotRevision::FileStamp {
        modified_nanos,
        len: metadata.len(),
    })
}

/// Bounded in-memory LRU thumbnail cache with safe GPUI Metal texture atlas retirement.
///
/// Evicted or overwritten `RenderImage`s are retained in `retired` until `drain_droppable_images`
/// observes `Arc::strong_count == 1`, guaranteeing `cx.drop_image` never races an in-flight frame.
pub struct ArtifactSnapshotCache {
    /// Maximum cached thumbnails before evicting the least-recently-used entry.
    max_entries: usize,
    /// Ordered LRU queue (front = least recently used, back = most recently used).
    entries: VecDeque<(ArtifactSnapshotCacheKey, Arc<RenderImage>)>,
    /// Evicted or replaced images awaiting safe `cx.drop_image` once GPUI drops its scene clone.
    retired: Vec<Arc<RenderImage>>,
}

impl ArtifactSnapshotCache {
    /// Creates an empty bounded LRU thumbnail cache with capacity `max_entries` (clamped to at least `1`).
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: VecDeque::new(),
            retired: Vec::new(),
        }
    }

    /// Returns the number of cached thumbnails currently stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when zero thumbnails are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up `key`, promoting hits to most-recently-used and returning a shared `Arc<RenderImage>`.
    pub fn get(&mut self, key: &ArtifactSnapshotCacheKey) -> Option<Arc<RenderImage>> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(index)?;
        let image = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(image)
    }

    /// Inserts or replaces `key` as most-recently-used, evicting the oldest entry if over capacity.
    pub fn insert(&mut self, key: ArtifactSnapshotCacheKey, image: Arc<RenderImage>) {
        if let Some(existing_idx) = self.entries.iter().position(|(k, _)| k == &key)
            && let Some((_, previous)) = self.entries.remove(existing_idx)
            && !Arc::ptr_eq(&previous, &image)
        {
            self.retired.push(previous);
        }
        while self.entries.len() >= self.max_entries {
            if let Some((_, evicted)) = self.entries.pop_front() {
                self.retired.push(evicted);
            }
        }
        self.entries.push_back((key, image));
    }

    /// Evicts all cached thumbnails matching `target`, moving them into `retired` for safe GPU cleanup.
    pub fn evict_target(&mut self, target: &str) -> bool {
        let mut evicted_any = false;
        let mut retained = VecDeque::with_capacity(self.entries.len());
        for (key, image) in self.entries.drain(..) {
            if key.target == target {
                self.retired.push(image);
                evicted_any = true;
            } else {
                retained.push_back((key, image));
            }
        }
        self.entries = retained;
        evicted_any
    }

    /// Clears all cached thumbnails, moving every `Arc<RenderImage>` into `retired` for safe GPU cleanup.
    pub fn clear(&mut self) {
        for (_, image) in self.entries.drain(..) {
            self.retired.push(image);
        }
    }

    /// Drains retired thumbnails with no remaining external GPUI holders (`Arc::strong_count == 1`).
    pub fn drain_droppable_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut droppable = Vec::new();
        let mut still_referenced = Vec::new();
        for image in self.retired.drain(..) {
            if Arc::strong_count(&image) == 1 {
                droppable.push(image);
            } else {
                still_referenced.push(image);
            }
        }
        self.retired = still_referenced;
        droppable
    }
}

impl Default for ArtifactSnapshotCache {
    fn default() -> Self {
        Self::new(SNAPSHOT_CACHE_MAX_ENTRIES)
    }
}

/// Pure monotonic generation tracker guarding latest-wins superseding and stale callback cancellation (`RULE-027`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotGenerationTracker {
    /// Monotonic token incremented on every new request or explicit cancellation.
    current: u64,
    /// `true` while a snapshot request for `current` is actively in flight.
    in_flight: bool,
}

impl SnapshotGenerationTracker {
    /// Creates an idle generation tracker with no active request.
    pub const fn new() -> Self {
        Self {
            current: 0,
            in_flight: false,
        }
    }

    /// Starts a new snapshot request, superseding any prior in-flight generation and returning its token.
    ///
    /// Saturates on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub fn begin_request(&mut self) -> u64 {
        self.current = self.current.saturating_add(1);
        self.in_flight = true;
        self.current
    }

    /// Cancels any active request so in-flight callbacks with older tokens are ignored.
    ///
    /// Saturates on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub fn cancel(&mut self) {
        self.current = self.current.saturating_add(1);
        self.in_flight = false;
    }

    /// Returns `true` only when `generation` matches the currently active in-flight request.
    pub const fn is_current(&self, generation: u64) -> bool {
        self.in_flight && self.current == generation
    }

    /// Completes `generation` if it is still current, returning `true` when the caller should deliver the result.
    pub fn complete(&mut self, generation: u64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        self.in_flight = false;
        true
    }
}

/// Swizzles tightly packed RGBA8 bytes into GPUI Metal BGRA8 pixel order (`[R, G, B, A] -> [B, G, R, A]`) (`RULE-024`, `RULE-027`).
pub fn rgba_to_bgra_bytes(rgba: &[u8]) -> Result<Vec<u8>, CoreError> {
    if !rgba.len().is_multiple_of(BYTES_PER_PIXEL) {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!(
                "RGBA byte length ({}) must be a multiple of {BYTES_PER_PIXEL}",
                rgba.len()
            ),
        ));
    }
    let mut bgra = Vec::with_capacity(rgba.len());
    for &[r, g, b, a] in rgba.as_chunks::<BYTES_PER_PIXEL>().0 {
        bgra.extend_from_slice(&[b, g, r, a]);
    }
    Ok(bgra)
}

/// Validates and packs BGRA8 rows (with optional row padding) into a single-frame GPUI `RenderImage` (`RULE-025`, `PROG-072`).
pub fn bgra_rows_to_render_image(
    src: &[u8],
    width: u32,
    height: u32,
    bytes_per_row: usize,
) -> Result<Arc<RenderImage>, CoreError> {
    if width == 0 || height == 0 {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!("snapshot dimensions must be non-zero (got {width}x{height})"),
        ));
    }
    let width_usize = usize::try_from(width)
        .map_err(|_| CoreError::backend("artifact_snapshot", "snapshot width exceeded usize"))?;
    let height_usize = usize::try_from(height)
        .map_err(|_| CoreError::backend("artifact_snapshot", "snapshot height exceeded usize"))?;
    let row_bytes = width_usize.checked_mul(BYTES_PER_PIXEL).ok_or_else(|| {
        CoreError::backend("artifact_snapshot", "row byte width overflowed usize")
    })?;
    if bytes_per_row < row_bytes {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!("bytes_per_row ({bytes_per_row}) is smaller than row width ({row_bytes})"),
        ));
    }
    let required_src_bytes = bytes_per_row.checked_mul(height_usize).ok_or_else(|| {
        CoreError::backend("artifact_snapshot", "source buffer size overflowed usize")
    })?;
    if src.len() < required_src_bytes {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!(
                "source BGRA buffer too short ({} bytes, need at least {required_src_bytes})",
                src.len()
            ),
        ));
    }
    let tight_len = row_bytes.checked_mul(height_usize).ok_or_else(|| {
        CoreError::backend("artifact_snapshot", "output buffer size overflowed usize")
    })?;
    let bgra = if bytes_per_row == row_bytes && src.len() == tight_len {
        src.to_vec()
    } else {
        let mut packed = Vec::with_capacity(tight_len);
        for row in 0..height_usize {
            let start = row * bytes_per_row;
            packed.extend_from_slice(&src[start..start + row_bytes]);
        }
        packed
    };
    let image = RgbaImage::from_raw(width, height, bgra).ok_or_else(|| {
        CoreError::backend(
            "artifact_snapshot",
            format!("failed to construct {width}x{height} BGRA image buffer"),
        )
    })?;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

/// Validates and R↔B swizzles tightly packed RGBA8 pixels into a GPUI BGRA8 `RenderImage` (`RULE-027`).
pub fn rgba_to_bgra_render_image(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<Arc<RenderImage>, CoreError> {
    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(BYTES_PER_PIXEL))
        .ok_or_else(|| {
            CoreError::backend("artifact_snapshot", "RGBA image byte size overflowed usize")
        })?;
    if width == 0 || height == 0 {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!("snapshot dimensions must be non-zero (got {width}x{height})"),
        ));
    }
    if rgba.len() != expected_len {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!(
                "RGBA buffer length ({}) does not match {width}x{height}x4 ({expected_len})",
                rgba.len()
            ),
        ));
    }
    let bgra = rgba_to_bgra_bytes(rgba)?;
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(BYTES_PER_PIXEL))
        .ok_or_else(|| {
            CoreError::backend("artifact_snapshot", "row byte width overflowed usize")
        })?;
    bgra_rows_to_render_image(&bgra, width, height, row_bytes)
}

/// Returns `true` only for `about:blank` and the `127.0.0.1:<port>` loopback artifact server, so no remote page renders in the preview webview (`#388`).
pub(crate) fn is_allowed_snapshot_navigation(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let port = rest.split(['/', '?', '#']).next().unwrap_or("");
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && is_allowed_navigation_url(trimmed)
}

/// Validates a snapshot navigation target URL before dispatching to WebKit (`PROG-064`).
pub fn validate_snapshot_url(url: &str) -> Result<&str, CoreError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || !is_allowed_snapshot_navigation(trimmed) {
        return Err(CoreError::backend(
            "artifact_snapshot",
            format!("blocked disallowed preview URL: {url}"),
        ));
    }
    Ok(trimmed)
}

/// Lazily-initialized offscreen `1440×900` desktop `WKWebView` snapshotter with generational cancellation.
pub struct OffscreenArtifactSnapshotter {
    #[cfg(target_os = "macos")]
    inner: macos_impl::MacOsOffscreenSnapshotter,
    #[cfg(not(target_os = "macos"))]
    tracker: SnapshotGenerationTracker,
}

impl OffscreenArtifactSnapshotter {
    /// Creates an idle snapshotter that allocates zero `WKWebView` instances until `capture_url` is called.
    pub fn new() -> Self {
        Self::with_timeout_ms(SNAPSHOT_TIMEOUT_MS)
    }

    /// Like `new`, but a capture fails with a timeout error after `timeout_ms` instead of `SNAPSHOT_TIMEOUT_MS`.
    ///
    /// Tests on a loaded machine use a long timeout so it only guards against a hang.
    pub fn with_timeout_ms(timeout_ms: u64) -> Self {
        #[cfg(target_os = "macos")]
        {
            Self {
                inner: macos_impl::MacOsOffscreenSnapshotter::new(timeout_ms),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = timeout_ms;
            Self {
                tracker: SnapshotGenerationTracker::new(),
            }
        }
    }

    /// Returns `true` when the reusable offscreen `WKWebView` has been lazily initialized.
    #[cfg(test)]
    pub fn is_initialized(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.inner.is_initialized()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Cancels any in-flight navigation, paint settle timer, or snapshot callback cleanly.
    pub fn cancel(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.inner.cancel();
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.tracker.cancel();
        }
    }

    /// Starts capturing a full-desktop `1440×900` miniature screenshot of `url`, superseding any prior capture.
    ///
    /// Invokes `on_complete` at most once on the macOS main thread unless superseded or cancelled.
    /// Returns the monotonic capture generation token.
    pub fn capture_url<F>(&mut self, url: &str, on_complete: F) -> Result<u64, CoreError>
    where
        F: FnOnce(Result<CapturedArtifactSnapshot, CoreError>) + 'static,
    {
        let validated = validate_snapshot_url(url)?;
        #[cfg(target_os = "macos")]
        {
            self.inner.capture_url(validated, Box::new(on_complete))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (validated, on_complete);
            self.tracker.cancel();
            Err(CoreError::backend(
                "artifact_snapshot",
                "offscreen WKWebView desktop snapshots are only supported on macOS",
            ))
        }
    }
}

impl Default for OffscreenArtifactSnapshotter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};
    use std::rc::Rc;

    use block2::{DynBlock, RcBlock};
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyObject, ProtocolObject};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::NSImage;
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{
        NSError, NSNumber, NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes, NSString,
        NSTimer, NSURL, NSURLRequest,
    };
    use objc2_web_kit::{
        WKAudiovisualMediaTypes, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
        WKNavigationDelegate, WKSnapshotConfiguration, WKUIDelegate, WKWebView,
        WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
    };
    use owo_mux_core::CoreError;

    use super::{
        BYTES_PER_PIXEL, CapturedArtifactSnapshot, SNAPSHOT_PAINT_SETTLE_MS,
        SNAPSHOT_TARGET_WIDTH_PX, SNAPSHOT_VIEWPORT_HEIGHT_PX, SNAPSHOT_VIEWPORT_WIDTH_PX,
        SnapshotGenerationTracker, bgra_rows_to_render_image,
    };

    /// CoreGraphics `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little` producing little-endian BGRA8 pixels (`PROG-051`).
    const K_CG_BITMAP_INFO_BGRA8_PREMULTIPLIED: u32 = 2 | (2 << 12);
    /// CoreGraphics 8 bits per color component (`PROG-051`).
    const BITS_PER_COMPONENT_8: usize = 8;
    /// Milliseconds per second for converting millisecond delays to `NSTimeInterval` seconds (`PROG-051`).
    const MS_PER_SECOND: f64 = 1_000.0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut c_void;
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, image: *const c_void);
        fn CGContextRelease(ctx: *mut c_void);
        static kCGColorSpaceSRGB: *const c_void;
    }

    /// RAII guard releasing an owned `CGColorSpaceRef` on drop.
    struct CgColorSpaceGuard(*mut c_void);

    impl Drop for CgColorSpaceGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CGColorSpaceCreate*` and is owned exclusively by this guard.
                unsafe { CGColorSpaceRelease(self.0) };
            }
        }
    }

    /// RAII guard releasing an owned `CGContextRef` on drop.
    struct CgContextGuard(*mut c_void);

    impl Drop for CgContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CGBitmapContextCreate` and is owned exclusively by this guard.
                unsafe { CGContextRelease(self.0) };
            }
        }
    }

    type SnapshotCallback = Box<dyn FnOnce(Result<CapturedArtifactSnapshot, CoreError>)>;

    /// Stage of the active offscreen `WKWebView` snapshot capture pipeline.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CaptureStage {
        Navigating,
        Settling,
        Snapshotting,
    }

    /// In-flight capture metadata owned on the macOS main thread.
    struct ActiveCapture {
        generation: u64,
        stage: CaptureStage,
        navigation: Option<Retained<WKNavigation>>,
        settle_timer: Option<Retained<NSTimer>>,
        timeout_timer: Option<Retained<NSTimer>>,
        on_complete: Option<SnapshotCallback>,
    }

    impl ActiveCapture {
        /// Invalidates any pending `NSTimer`s held by this capture so they never fire after cancellation or completion.
        fn invalidate_timers(&mut self) {
            if let Some(timer) = self.settle_timer.take() {
                timer.invalidate();
            }
            if let Some(timer) = self.timeout_timer.take() {
                timer.invalidate();
            }
        }
    }

    impl Drop for ActiveCapture {
        fn drop(&mut self) {
            self.invalidate_timers();
        }
    }

    /// Shared main-thread state coordinating `OffscreenArtifactSnapshotter`, delegates, timers, and snapshot blocks.
    struct SnapshotRuntimeState {
        tracker: SnapshotGenerationTracker,
        active: Option<ActiveCapture>,
        web_view: Option<Weak<WKWebView>>,
    }

    impl SnapshotRuntimeState {
        fn new() -> Self {
            Self {
                tracker: SnapshotGenerationTracker::new(),
                active: None,
                web_view: None,
            }
        }
    }

    /// Instance variables stored on our `WKNavigationDelegate` + `WKUIDelegate` ObjC bridge class.
    struct SnapshotDelegateIvars {
        state: Rc<RefCell<SnapshotRuntimeState>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = SnapshotDelegateIvars]
        struct SnapshotWebViewDelegate;

        unsafe impl NSObjectProtocol for SnapshotWebViewDelegate {}

        unsafe impl WKNavigationDelegate for SnapshotWebViewDelegate {
            #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
            fn decide_policy_for_navigation_action(
                &self,
                _web_view: &WKWebView,
                navigation_action: &WKNavigationAction,
                decision_handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
            ) {
                // SAFETY: Reading `request.URL.absoluteString` from a live main-thread `WKNavigationAction`.
                let allowed = unsafe {
                    navigation_action
                        .request()
                        .URL()
                        .and_then(|url| url.absoluteString())
                        .is_some_and(|raw| super::is_allowed_snapshot_navigation(&raw.to_string()))
                };
                let policy = if allowed {
                    WKNavigationActionPolicy::Allow
                } else {
                    WKNavigationActionPolicy::Cancel
                };
                decision_handler.call((policy,));
            }

            #[unsafe(method(webView:didFinishNavigation:))]
            fn did_finish_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
            ) {
                handle_did_finish_navigation(&self.ivars().state, navigation);
            }

            #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
            fn did_fail_provisional_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
                error: &NSError,
            ) {
                handle_navigation_failure(
                    &self.ivars().state,
                    navigation,
                    error,
                    "provisional navigation failed",
                );
            }

            #[unsafe(method(webView:didFailNavigation:withError:))]
            fn did_fail_navigation(
                &self,
                _web_view: &WKWebView,
                navigation: Option<&WKNavigation>,
                error: &NSError,
            ) {
                handle_navigation_failure(
                    &self.ivars().state,
                    navigation,
                    error,
                    "navigation failed",
                );
            }

            #[unsafe(method(webViewWebContentProcessDidTerminate:))]
            fn web_content_process_did_terminate(&self, _web_view: &WKWebView) {
                let active_generation = {
                    let st = self.ivars().state.borrow();
                    st.active.as_ref().map(|cap| cap.generation)
                };
                if let Some(generation) = active_generation {
                    finish_capture(
                        &self.ivars().state,
                        generation,
                        Err(CoreError::backend(
                            "artifact_snapshot",
                            "WebKit preview process terminated unexpectedly",
                        )),
                    );
                }
            }
        }

        unsafe impl WKUIDelegate for SnapshotWebViewDelegate {
            #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
            fn create_web_view(
                &self,
                _web_view: &WKWebView,
                _configuration: &WKWebViewConfiguration,
                _navigation_action: &WKNavigationAction,
                _window_features: &WKWindowFeatures,
            ) -> *mut WKWebView {
                ptr::null_mut()
            }
        }
    );

    impl SnapshotWebViewDelegate {
        fn new(mtm: MainThreadMarker, state: Rc<RefCell<SnapshotRuntimeState>>) -> Retained<Self> {
            let this = mtm
                .alloc::<Self>()
                .set_ivars(SnapshotDelegateIvars { state });
            // SAFETY: Standard `[NSObject init]` on freshly allocated subclass on the main thread.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// Returns `true` when `incoming` matches the active capture's `WKNavigation` identity.
    fn navigation_matches(active: &ActiveCapture, incoming: Option<&WKNavigation>) -> bool {
        match (active.navigation.as_deref(), incoming) {
            (Some(expected), Some(actual)) => ptr::eq(expected, actual),
            (None, _) => true,
            (Some(_), None) => false,
        }
    }

    /// Schedules a one-shot `NSTimer` on `NSRunLoopCommonModes` so timers fire reliably even during resize/scroll tracking.
    fn schedule_main_timer<F>(delay_ms: u64, on_fire: F) -> Retained<NSTimer>
    where
        F: FnOnce() + 'static,
    {
        let callback_slot = RefCell::new(Some(on_fire));
        let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
            if let Some(callback) = callback_slot.borrow_mut().take() {
                callback();
            }
        });
        let interval_secs = (delay_ms as f64) / MS_PER_SECOND;
        // SAFETY: Scheduling a one-shot `NSTimer` block on the main `NSRunLoop` in `NSRunLoopCommonModes`.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(interval_secs, false, &block);
            let run_loop = NSRunLoop::mainRunLoop();
            run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
            timer
        }
    }

    /// Completes `generation` if still current, releasing timers before invoking the caller callback outside `RefCell` borrow.
    fn finish_capture(
        state: &Rc<RefCell<SnapshotRuntimeState>>,
        generation: u64,
        result: Result<CapturedArtifactSnapshot, CoreError>,
    ) {
        let callback = {
            let mut st = state.borrow_mut();
            if !st.tracker.complete(generation) {
                return;
            }
            let Some(mut cap) = st.active.take() else {
                return;
            };
            cap.invalidate_timers();
            cap.on_complete.take()
        };
        if let Some(on_complete) = callback {
            on_complete(result);
        }
    }

    /// Transitions a finished navigation into the short `120 ms` paint-settle delay before invoking `takeSnapshotWithConfiguration:`.
    fn handle_did_finish_navigation(
        state: &Rc<RefCell<SnapshotRuntimeState>>,
        navigation: Option<&WKNavigation>,
    ) {
        let generation = {
            let mut st = state.borrow_mut();
            let Some(cap) = st.active.as_mut() else {
                return;
            };
            if cap.stage != CaptureStage::Navigating || !navigation_matches(cap, navigation) {
                return;
            }
            cap.stage = CaptureStage::Settling;
            cap.generation
        };

        let state_for_settle = Rc::clone(state);
        let settle_timer = schedule_main_timer(SNAPSHOT_PAINT_SETTLE_MS, move || {
            trigger_webkit_snapshot(&state_for_settle, generation);
        });

        let mut st = state.borrow_mut();
        if let Some(cap) = st.active.as_mut()
            && cap.generation == generation
            && cap.stage == CaptureStage::Settling
        {
            cap.settle_timer = Some(settle_timer);
        } else {
            settle_timer.invalidate();
        }
    }

    /// Handles a WebKit navigation failure for the currently active `WKNavigation`.
    fn handle_navigation_failure(
        state: &Rc<RefCell<SnapshotRuntimeState>>,
        navigation: Option<&WKNavigation>,
        error: &NSError,
        context: &str,
    ) {
        let generation = {
            let st = state.borrow();
            let Some(cap) = st.active.as_ref() else {
                return;
            };
            if !navigation_matches(cap, navigation) {
                return;
            }
            cap.generation
        };
        let description = error.localizedDescription().to_string();
        finish_capture(
            state,
            generation,
            Err(CoreError::backend(
                "artifact_snapshot",
                format!("{context}: {description}"),
            )),
        );
    }

    /// Invokes `[WKWebView takeSnapshotWithConfiguration:completionHandler:]` for `generation` after paint settle.
    fn trigger_webkit_snapshot(state: &Rc<RefCell<SnapshotRuntimeState>>, generation: u64) {
        let web_view = {
            let mut st = state.borrow_mut();
            let Some(cap) = st.active.as_mut() else {
                return;
            };
            if cap.generation != generation || cap.stage != CaptureStage::Settling {
                return;
            }
            cap.settle_timer = None;
            cap.stage = CaptureStage::Snapshotting;
            st.web_view.as_ref().and_then(Weak::load)
        };

        let Some(web_view) = web_view else {
            finish_capture(
                state,
                generation,
                Err(CoreError::backend(
                    "artifact_snapshot",
                    "offscreen WKWebView was released before snapshot completed",
                )),
            );
            return;
        };

        let Some(mtm) = MainThreadMarker::new() else {
            finish_capture(
                state,
                generation,
                Err(CoreError::backend(
                    "artifact_snapshot",
                    "artifact snapshot must run on the macOS main thread",
                )),
            );
            return;
        };

        let state_for_block = Rc::clone(state);
        let completion = RcBlock::new(move |image_ptr: *mut NSImage, error_ptr: *mut NSError| {
            let result = if !error_ptr.is_null() {
                // SAFETY: Non-null `NSError` pointer passed by WebKit to the completion handler on the main thread.
                let err = unsafe { &*error_ptr };
                Err(CoreError::backend(
                    "artifact_snapshot",
                    format!("WKWebView snapshot failed: {}", err.localizedDescription()),
                ))
            } else if image_ptr.is_null() {
                Err(CoreError::backend(
                    "artifact_snapshot",
                    "WKWebView snapshot returned a null NSImage",
                ))
            } else {
                // SAFETY: Non-null `NSImage` pointer passed by WebKit to the completion handler on the main thread.
                let ns_image = unsafe { &*image_ptr };
                ns_image_to_captured_snapshot(ns_image)
            };
            finish_capture(&state_for_block, generation, result);
        });

        // SAFETY: Configuring `WKSnapshotConfiguration` and calling `takeSnapshotWithConfiguration:completionHandler:` on the main thread.
        unsafe {
            let config = WKSnapshotConfiguration::new(mtm);
            config.setRect(CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(SNAPSHOT_VIEWPORT_WIDTH_PX, SNAPSHOT_VIEWPORT_HEIGHT_PX),
            ));
            let snapshot_width = NSNumber::new_f64(SNAPSHOT_TARGET_WIDTH_PX);
            config.setSnapshotWidth(Some(&snapshot_width));
            config.setAfterScreenUpdates(true);
            web_view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &completion);
        }
    }

    /// Converts an AppKit `NSImage` snapshot into a tightly packed sRGB BGRA8 GPUI `RenderImage` (`RULE-025`, `PROG-072`).
    fn ns_image_to_captured_snapshot(
        ns_image: &NSImage,
    ) -> Result<CapturedArtifactSnapshot, CoreError> {
        // SAFETY: `CGImageForProposedRect:context:hints:` returns a borrowed `CGImageRef` valid for this synchronous call scope.
        let cg_image: *const c_void = unsafe {
            msg_send![
                ns_image,
                CGImageForProposedRect: ptr::null_mut::<CGRect>(),
                context: ptr::null::<AnyObject>(),
                hints: ptr::null::<AnyObject>()
            ]
        };
        if cg_image.is_null() {
            return Err(CoreError::backend(
                "artifact_snapshot",
                "NSImage did not provide a backing CGImage",
            ));
        }

        // SAFETY: `cg_image` is a validated non-null `CGImageRef`.
        let width_usize = unsafe { CGImageGetWidth(cg_image) };
        // SAFETY: `cg_image` is a validated non-null `CGImageRef`.
        let height_usize = unsafe { CGImageGetHeight(cg_image) };
        let width = u32::try_from(width_usize)
            .map_err(|_| CoreError::backend("artifact_snapshot", "CGImage width exceeded u32"))?;
        let height = u32::try_from(height_usize)
            .map_err(|_| CoreError::backend("artifact_snapshot", "CGImage height exceeded u32"))?;
        if width == 0 || height == 0 {
            return Err(CoreError::backend(
                "artifact_snapshot",
                format!("CGImage had zero dimensions ({width}x{height})"),
            ));
        }
        let bytes_per_row = width_usize.checked_mul(BYTES_PER_PIXEL).ok_or_else(|| {
            CoreError::backend("artifact_snapshot", "row byte width overflowed usize")
        })?;
        let total_bytes = bytes_per_row.checked_mul(height_usize).ok_or_else(|| {
            CoreError::backend("artifact_snapshot", "bitmap buffer size overflowed usize")
        })?;

        let mut bgra = vec![0u8; total_bytes];
        // SAFETY: Creating an sRGB `CGColorSpaceRef` (falling back to device RGB) managed by `CgColorSpaceGuard`.
        let color_space = CgColorSpaceGuard(unsafe {
            let srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if srgb.is_null() {
                CGColorSpaceCreateDeviceRGB()
            } else {
                srgb
            }
        });
        if color_space.0.is_null() {
            return Err(CoreError::backend(
                "artifact_snapshot",
                "failed to create sRGB CGColorSpace",
            ));
        }

        // SAFETY: `bgra` has exact length `bytes_per_row * height_usize` and outlives `bitmap_ctx`.
        let bitmap_ctx = CgContextGuard(unsafe {
            CGBitmapContextCreate(
                bgra.as_mut_ptr().cast::<c_void>(),
                width_usize,
                height_usize,
                BITS_PER_COMPONENT_8,
                bytes_per_row,
                color_space.0,
                K_CG_BITMAP_INFO_BGRA8_PREMULTIPLIED,
            )
        });
        if bitmap_ctx.0.is_null() {
            return Err(CoreError::backend(
                "artifact_snapshot",
                "failed to create BGRA8 CGBitmapContext",
            ));
        }

        let draw_rect = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(width_usize as f64, height_usize as f64),
        );
        // SAFETY: `bitmap_ctx.0` and `cg_image` are valid non-null CoreGraphics handles.
        unsafe {
            CGContextDrawImage(bitmap_ctx.0, draw_rect, cg_image);
        }
        drop(bitmap_ctx);
        drop(color_space);

        let image = bgra_rows_to_render_image(&bgra, width, height, bytes_per_row)?;
        Ok(CapturedArtifactSnapshot {
            image,
            width,
            height,
        })
    }

    /// Reusable main-thread macOS offscreen `WKWebView` snapshotter.
    pub(super) struct MacOsOffscreenSnapshotter {
        state: Rc<RefCell<SnapshotRuntimeState>>,
        web_view: Option<Retained<WKWebView>>,
        delegate: Option<Retained<SnapshotWebViewDelegate>>,
        timeout_ms: u64,
    }

    impl MacOsOffscreenSnapshotter {
        pub(super) fn new(timeout_ms: u64) -> Self {
            Self {
                state: Rc::new(RefCell::new(SnapshotRuntimeState::new())),
                web_view: None,
                delegate: None,
                timeout_ms,
            }
        }

        #[cfg(test)]
        pub(super) fn is_initialized(&self) -> bool {
            self.web_view.is_some()
        }

        /// Lazily constructs the reusable offscreen `1440×900` `WKWebView` on first capture.
        fn ensure_web_view(
            &mut self,
            mtm: MainThreadMarker,
        ) -> Result<Retained<WKWebView>, CoreError> {
            if let Some(existing) = &self.web_view {
                return Ok(existing.clone());
            }

            let delegate = SnapshotWebViewDelegate::new(mtm, Rc::clone(&self.state));
            // SAFETY: Constructing an offscreen `WKWebView` with non-persistent storage, no autoplay, and policy delegates on the main thread.
            let web_view = unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                let non_persistent_store = WKWebsiteDataStore::nonPersistentDataStore(mtm);
                config.setWebsiteDataStore(&non_persistent_store);
                config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::All);
                let frame = CGRect::new(
                    CGPoint::new(0.0, 0.0),
                    CGSize::new(SNAPSHOT_VIEWPORT_WIDTH_PX, SNAPSHOT_VIEWPORT_HEIGHT_PX),
                );
                let view = WKWebView::initWithFrame_configuration(mtm.alloc(), frame, &config);
                let nav_delegate = ProtocolObject::from_ref(&*delegate);
                let ui_delegate = ProtocolObject::from_ref(&*delegate);
                view.setNavigationDelegate(Some(nav_delegate));
                view.setUIDelegate(Some(ui_delegate));
                view
            };

            self.state.borrow_mut().web_view = Some(Weak::from_retained(&web_view));
            self.delegate = Some(delegate);
            self.web_view = Some(web_view.clone());
            Ok(web_view)
        }

        /// Cancels any active capture and stops any in-flight WebKit load.
        pub(super) fn cancel(&mut self) {
            let web_view = {
                let mut st = self.state.borrow_mut();
                st.tracker.cancel();
                if let Some(mut prev) = st.active.take() {
                    prev.invalidate_timers();
                }
                self.web_view.clone()
            };
            if let Some(view) = web_view {
                // SAFETY: Calling `stopLoading` on our main-thread `WKWebView` outside any `RefCell` borrow.
                unsafe { view.stopLoading() };
            }
        }

        /// Starts a new offscreen `1440×900` capture for validated `url`, superseding any active request.
        pub(super) fn capture_url(
            &mut self,
            url: &str,
            on_complete: SnapshotCallback,
        ) -> Result<u64, CoreError> {
            let mtm = MainThreadMarker::new().ok_or_else(|| {
                CoreError::backend(
                    "artifact_snapshot",
                    "offscreen WKWebView snapshotter must be invoked on the macOS main thread",
                )
            })?;
            let ns_url_str = NSString::from_str(url);
            let ns_url = NSURL::URLWithString(&ns_url_str).ok_or_else(|| {
                CoreError::backend(
                    "artifact_snapshot",
                    format!("failed to parse NSURL from `{url}`"),
                )
            })?;
            let request = NSURLRequest::requestWithURL(&ns_url);

            self.cancel();
            let web_view = self.ensure_web_view(mtm)?;

            let generation = {
                let mut st = self.state.borrow_mut();
                let generation = st.tracker.begin_request();
                st.active = Some(ActiveCapture {
                    generation,
                    stage: CaptureStage::Navigating,
                    navigation: None,
                    settle_timer: None,
                    timeout_timer: None,
                    on_complete: Some(on_complete),
                });
                generation
            };

            // SAFETY: Initiating main-frame load on our offscreen `WKWebView` outside any `RefCell` borrow.
            let navigation = unsafe { web_view.loadRequest(&request) };

            let state_for_timeout = Rc::clone(&self.state);
            let timeout_ms = self.timeout_ms;
            let timeout_timer = schedule_main_timer(timeout_ms, move || {
                let web_view_to_stop = {
                    let st = state_for_timeout.borrow();
                    if st.tracker.is_current(generation) {
                        st.web_view.as_ref().and_then(Weak::load)
                    } else {
                        None
                    }
                };
                if let Some(view) = web_view_to_stop {
                    // SAFETY: Stopping timed-out load on the main thread outside any `RefCell` borrow.
                    unsafe { view.stopLoading() };
                }
                finish_capture(
                    &state_for_timeout,
                    generation,
                    Err(CoreError::backend(
                        "artifact_snapshot",
                        format!("artifact preview snapshot timed out after {timeout_ms} ms"),
                    )),
                );
            });

            let mut st = self.state.borrow_mut();
            if let Some(cap) = st.active.as_mut()
                && cap.generation == generation
            {
                cap.navigation = navigation;
                cap.timeout_timer = Some(timeout_timer);
            } else {
                timeout_timer.invalidate();
            }

            Ok(generation)
        }
    }

    impl Drop for MacOsOffscreenSnapshotter {
        fn drop(&mut self) {
            self.cancel();
            if let Some(view) = self.web_view.take() {
                // SAFETY: Detaching delegates before releasing the `WKWebView` guarantees zero callbacks during teardown.
                unsafe {
                    view.setNavigationDelegate(None);
                    view.setUIDelegate(None);
                    view.stopLoading();
                }
            }
            self.delegate = None;
            self.state.borrow_mut().web_view = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use owo_mux_core::ArtifactResolver;

    use super::*;

    static NEXT_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempSnapshotFixtureDir {
        path: PathBuf,
    }

    impl TempSnapshotFixtureDir {
        fn new(prefix: &str) -> Result<Self, std::io::Error> {
            let seq = NEXT_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "owo-mux-snapshot-test-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }
    }

    impl Drop for TempSnapshotFixtureDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn make_solid_render_image(rgba: [u8; 4]) -> Result<Arc<RenderImage>, CoreError> {
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            pixels.extend_from_slice(&rgba);
        }
        rgba_to_bgra_render_image(&pixels, 4, 4)
    }

    #[test]
    fn rgba_to_bgra_conversion_preserves_exact_red_green_blue_alpha_channels()
    -> Result<(), CoreError> {
        let crimson_rgba = [0xE1, 0x2A, 0x4C, 0xFF, 0x18, 0xA9, 0x6E, 0xCC];
        let bgra = rgba_to_bgra_bytes(&crimson_rgba)?;
        assert_eq!(bgra, vec![0x4C, 0x2A, 0xE1, 0xFF, 0x6E, 0xA9, 0x18, 0xCC]);

        let render_image = rgba_to_bgra_render_image(&crimson_rgba, 2, 1)?;
        let size = render_image.size(0);
        assert_eq!(u32::from(size.width), 2);
        assert_eq!(u32::from(size.height), 1);
        let raw_bytes = render_image
            .as_bytes(0)
            .ok_or_else(|| CoreError::backend("test", "missing frame 0 bytes"))?;
        assert_eq!(raw_bytes, &[0x4C, 0x2A, 0xE1, 0xFF, 0x6E, 0xA9, 0x18, 0xCC]);
        Ok(())
    }

    #[test]
    fn bgra_rows_to_render_image_strips_row_stride_padding_and_rejects_invalid_inputs()
    -> Result<(), CoreError> {
        let padded_src = vec![
            0x4C, 0x2A, 0xE1, 0xFF, 0x6E, 0xA9, 0x18, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF, 0xF2, 0x6E,
            0x2B, 0xFF, 0x00, 0xB7, 0xF5, 0xFF, 0xCA, 0xFE, 0xBA, 0xBE,
        ];
        let img = bgra_rows_to_render_image(&padded_src, 2, 2, 12)?;
        let raw = img
            .as_bytes(0)
            .ok_or_else(|| CoreError::backend("test", "missing frame 0 bytes"))?;
        assert_eq!(
            raw,
            &[
                0x4C, 0x2A, 0xE1, 0xFF, 0x6E, 0xA9, 0x18, 0xFF, 0xF2, 0x6E, 0x2B, 0xFF, 0x00, 0xB7,
                0xF5, 0xFF,
            ]
        );

        assert!(bgra_rows_to_render_image(&padded_src, 0, 2, 12).is_err());
        assert!(bgra_rows_to_render_image(&padded_src, 2, 0, 12).is_err());
        assert!(bgra_rows_to_render_image(&padded_src, 2, 2, 4).is_err());
        assert!(bgra_rows_to_render_image(&[0u8; 4], 2, 2, 8).is_err());
        assert!(rgba_to_bgra_bytes(&[1, 2, 3]).is_err());
        assert!(rgba_to_bgra_render_image(&[0u8; 4], 2, 2).is_err());
        Ok(())
    }

    #[test]
    fn snapshot_cache_enforces_lru_eviction_limit_and_retires_evicted_images_safely()
    -> Result<(), CoreError> {
        let mut cache = ArtifactSnapshotCache::new(3);
        assert!(cache.is_empty());

        let k1 =
            ArtifactSnapshotCacheKey::new("a.html", ArtifactSnapshotRevision::ServerRevision(1));
        let k2 =
            ArtifactSnapshotCacheKey::new("b.html", ArtifactSnapshotRevision::ServerRevision(1));
        let k3 =
            ArtifactSnapshotCacheKey::new("c.html", ArtifactSnapshotRevision::ServerRevision(1));
        let k4 =
            ArtifactSnapshotCacheKey::new("d.html", ArtifactSnapshotRevision::ServerRevision(1));

        let img1 = make_solid_render_image([0xE1, 0x2A, 0x4C, 0xFF])?;
        let img2 = make_solid_render_image([0x18, 0xA9, 0x6E, 0xFF])?;
        let img3 = make_solid_render_image([0x2B, 0x6E, 0xF2, 0xFF])?;
        let img4 = make_solid_render_image([0xF5, 0xB7, 0x00, 0xFF])?;

        cache.insert(k1.clone(), Arc::clone(&img1));
        cache.insert(k2.clone(), Arc::clone(&img2));
        cache.insert(k3.clone(), Arc::clone(&img3));
        assert_eq!(cache.len(), 3);

        let hit1 = cache
            .get(&k1)
            .ok_or_else(|| CoreError::backend("test", "expected k1 cache hit"))?;
        assert!(Arc::ptr_eq(&hit1, &img1));
        drop(hit1);

        cache.insert(k4.clone(), Arc::clone(&img4));
        assert_eq!(cache.len(), 3);
        assert!(cache.get(&k2).is_none(), "k2 should be LRU evicted");
        assert!(cache.get(&k1).is_some(), "k1 was promoted to MRU");
        assert!(cache.get(&k3).is_some());
        assert!(cache.get(&k4).is_some());

        assert!(
            cache.drain_droppable_images().is_empty(),
            "img2 still held externally must stay retired"
        );
        drop(img2);
        let droppable = cache.drain_droppable_images();
        assert_eq!(droppable.len(), 1);
        assert!(cache.drain_droppable_images().is_empty());

        drop(img1);
        drop(img3);
        drop(img4);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.drain_droppable_images().len(), 3);
        Ok(())
    }

    #[test]
    fn cache_key_changes_automatically_when_local_html_file_is_edited()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempSnapshotFixtureDir::new("mtime-invalidation")?;
        let html_path = dir.path.join("report.html");
        fs::write(&html_path, "<h1>v1</h1>")?;

        let resolved = ArtifactResolver::resolve_user_input(&html_path.to_string_lossy())?;
        let key_v1 = ArtifactSnapshotCacheKey::from_resolved(&resolved, Some(1));
        assert_eq!(
            key_v1,
            ArtifactSnapshotCacheKey::from_resolved(&resolved, Some(2)),
            "file stamp stays stable across server restarts when file is unchanged"
        );

        fs::write(&html_path, "<h1>version two with extra content</h1>")?;
        let key_v2 = ArtifactSnapshotCacheKey::from_resolved(&resolved, Some(1));
        assert_ne!(
            key_v1, key_v2,
            "editing the local HTML file must invalidate the snapshot cache key"
        );
        Ok(())
    }

    #[test]
    fn generation_tracker_supersedes_and_cancels_stale_requests() {
        let mut tracker = SnapshotGenerationTracker::new();
        assert!(!tracker.is_current(0));

        let g1 = tracker.begin_request();
        assert!(tracker.is_current(g1));

        let g2 = tracker.begin_request();
        assert_ne!(g1, g2);
        assert!(!tracker.is_current(g1));
        assert!(!tracker.complete(g1));
        assert!(tracker.is_current(g2));
        assert!(tracker.complete(g2));
        assert!(!tracker.is_current(g2));
        assert!(!tracker.complete(g2));

        let g3 = tracker.begin_request();
        tracker.cancel();
        assert!(!tracker.is_current(g3));
        assert!(!tracker.complete(g3));
    }

    #[test]
    fn validate_snapshot_url_enforces_navigation_policy_and_snapshotter_starts_lazy() {
        assert!(validate_snapshot_url("http://127.0.0.1:41234/index.html").is_ok());
        // Remote pages, including redirects out of a local artifact, never render in the preview webview (`#388`).
        assert!(validate_snapshot_url("https://example.com/report").is_err());
        assert!(validate_snapshot_url("http://127.0.0.1:80@example.com/").is_err());
        assert!(validate_snapshot_url("http://127.0.0.1/index.html").is_err());
        assert!(is_allowed_snapshot_navigation("about:blank"));
        assert!(is_allowed_snapshot_navigation(
            "http://127.0.0.1:41234/?q=1"
        ));
        assert!(validate_snapshot_url("javascript:alert(1)").is_err());
        assert!(validate_snapshot_url("file:///etc/passwd").is_err());
        assert!(validate_snapshot_url("   ").is_err());

        let snapshotter = OffscreenArtifactSnapshotter::new();
        assert!(!snapshotter.is_initialized());
    }
}
