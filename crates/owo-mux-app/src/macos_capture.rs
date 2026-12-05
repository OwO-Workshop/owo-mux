//! In-process macOS Metal `CAMetalLayer` headless screenshot capture for GPUI windows.
//!
//! Renders a GPUI window synchronously into its backing `CAMetalLayer` and reads pixels directly
//! from the `MTLTexture` without showing a window, stealing focus, flashing a Dock icon, or
//! requiring macOS Screen Recording TCC permission.

use std::ffi::c_void;

use gpui::Window;
use owo_mux_core::CoreError;
#[cfg(target_os = "macos")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Number of bytes per 8-bit BGRA/RGBA pixel (`PROG-051`).
const BYTES_PER_PIXEL_RGBA: usize = 4;

/// Decoded dimensions and encoded RGBA PNG payload returned by in-process Metal capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPng {
    /// Physical texture width in pixels.
    pub width: u32,
    /// Physical texture height in pixels.
    pub height: u32,
    /// Valid RGBA8 PNG file bytes.
    pub png_bytes: Vec<u8>,
}

/// Converts BGRA8 pixel rows with arbitrary row stride into tightly packed RGBA8 bytes (`RULE-024`, `PROG-072`).
pub fn bgra_rows_to_rgba(
    src: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
) -> Result<Vec<u8>, CoreError> {
    if width == 0 || height == 0 {
        return Err(CoreError::backend(
            "macos_capture",
            format!("capture dimensions must be non-zero (got {width}x{height})"),
        ));
    }
    let row_bytes = width.checked_mul(BYTES_PER_PIXEL_RGBA).ok_or_else(|| {
        CoreError::backend("macos_capture", "capture row byte width overflowed usize")
    })?;
    if bytes_per_row < row_bytes {
        return Err(CoreError::backend(
            "macos_capture",
            format!("bytes_per_row ({bytes_per_row}) is smaller than row width ({row_bytes})"),
        ));
    }
    let required_src_bytes = bytes_per_row.checked_mul(height).ok_or_else(|| {
        CoreError::backend(
            "macos_capture",
            "capture source buffer size overflowed usize",
        )
    })?;
    if src.len() < required_src_bytes {
        return Err(CoreError::backend(
            "macos_capture",
            format!(
                "source buffer too short ({} bytes, need at least {required_src_bytes})",
                src.len()
            ),
        ));
    }
    let total_rgba_bytes = row_bytes.checked_mul(height).ok_or_else(|| {
        CoreError::backend("macos_capture", "capture RGBA output size overflowed usize")
    })?;
    let mut rgba = Vec::with_capacity(total_rgba_bytes);
    for row in 0..height {
        let row_start = row * bytes_per_row;
        let row_slice = &src[row_start..row_start + row_bytes];
        for &[b, g, r, a] in row_slice.as_chunks::<BYTES_PER_PIXEL_RGBA>().0 {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    Ok(rgba)
}

/// Encodes tightly packed RGBA8 pixel bytes into a valid PNG image (`RULE-025`, `PROG-072`).
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CoreError> {
    if width == 0 || height == 0 {
        return Err(CoreError::backend(
            "macos_capture",
            format!("PNG dimensions must be non-zero (got {width}x{height})"),
        ));
    }
    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(BYTES_PER_PIXEL_RGBA))
        .ok_or_else(|| {
            CoreError::backend("macos_capture", "PNG pixel buffer size overflowed usize")
        })?;
    if rgba.len() != expected_len {
        return Err(CoreError::backend(
            "macos_capture",
            format!(
                "RGBA buffer length ({}) does not match {width}x{height}x4 ({expected_len})",
                rgba.len()
            ),
        ));
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| {
            CoreError::backend("macos_capture", format!("PNG header encode failed: {err}"))
        })?;
        writer.write_image_data(rgba).map_err(|err| {
            CoreError::backend(
                "macos_capture",
                format!("PNG image data encode failed: {err}"),
            )
        })?;
    }
    Ok(png_bytes)
}

/// Configures macOS `NSApplication` with `NSApplicationActivationPolicyProhibited` so headless runners never show a Dock icon or steal focus.
pub fn set_headless_activation_policy() -> Result<(), CoreError> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::set_headless_activation_policy()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(CoreError::backend(
            "macos_capture",
            "headless Metal capture is only supported on macOS",
        ))
    }
}

/// Extracts the underlying AppKit `NSView` pointer from a realized GPUI `Window`.
pub fn extract_ns_view_ptr(window: &Window) -> Result<*mut c_void, CoreError> {
    #[cfg(target_os = "macos")]
    {
        let window_handle = HasWindowHandle::window_handle(window).map_err(|err| {
            CoreError::backend(
                "macos_capture",
                format!("failed to obtain raw window handle: {err}"),
            )
        })?;
        match window_handle.as_raw() {
            RawWindowHandle::AppKit(appkit_handle) => Ok(appkit_handle.ns_view.as_ptr()),
            other => Err(CoreError::backend(
                "macos_capture",
                format!("expected AppKit window handle on macOS, got {other:?}"),
            )),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Err(CoreError::backend(
            "macos_capture",
            "headless Metal capture is only supported on macOS",
        ))
    }
}

/// Synchronously renders and captures a GPUI `NSView`'s backing `CAMetalLayer` to an RGBA8 PNG.
///
/// Must be called on the macOS main thread outside any active GPUI `AppCell` borrow so
/// `[ns_view displayLayer: layer]` can re-enter GPUI's `request_frame_callback`.
pub fn capture_ns_view_png(ns_view: *mut c_void) -> Result<CapturedPng, CoreError> {
    if ns_view.is_null() {
        return Err(CoreError::backend(
            "macos_capture",
            "ns_view pointer is null",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        macos_ffi::capture_ns_view_png(ns_view)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(CoreError::backend(
            "macos_capture",
            "headless Metal capture is only supported on macOS",
        ))
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::cell::Cell;
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicPtr, Ordering};

    use owo_mux_core::CoreError;

    use super::{BYTES_PER_PIXEL_RGBA, CapturedPng, bgra_rows_to_rgba, encode_rgba_png};

    /// AppKit `NSApplicationActivationPolicyProhibited` constant suppressing Dock icon and focus stealing (`PROG-051`).
    const NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED: isize = 2;
    /// Metal `MTLStorageModeManaged` constant requiring explicit CPU blit synchronization (`PROG-051`).
    const MTL_STORAGE_MODE_MANAGED: usize = 1;
    /// Objective-C `BOOL` false (`NO`) representation across arm64 and x86_64 macOS (`PROG-051`).
    const OBJC_NO: i8 = 0;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct CgSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct MtlOrigin {
        x: usize,
        y: usize,
        z: usize,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct MtlSize {
        width: usize,
        height: usize,
        depth: usize,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct MtlRegion {
        origin: MtlOrigin,
        size: MtlSize,
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn object_getClass(obj: *mut c_void) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn class_getInstanceMethod(cls: *mut c_void, sel: *const c_void) -> *mut c_void;
        fn method_getImplementation(method: *mut c_void) -> *const c_void;
        fn method_setImplementation(method: *mut c_void, imp: *const c_void) -> *const c_void;
        fn objc_retain(obj: *mut c_void) -> *mut c_void;
        fn objc_release(obj: *mut c_void);
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
        fn objc_msgSend();
    }

    /// Original `CAMetalLayer.nextDrawable` IMP captured once before swizzling.
    static ORIG_NEXT_DRAWABLE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
    /// Original concrete `MTLCommandBuffer.waitUntilScheduled` IMP captured once before swizzling.
    static ORIG_WAIT_UNTIL_SCHEDULED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
    /// Process-wide one-time initialization guard for the Metal capture method hooks.
    static HOOKS_INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

    /// Thread-local capture slot populated exclusively during `[ns_view displayLayer: layer]` on the calling thread.
    #[derive(Clone, Copy)]
    struct ActiveCaptureState {
        target_layer: *mut c_void,
        drawable: *mut c_void,
        cmd_buf: *mut c_void,
    }

    thread_local! {
        static ACTIVE_CAPTURE: Cell<Option<ActiveCaptureState>> = const { Cell::new(None) };
    }

    /// RAII guard pushing an `NSAutoreleasePool` and popping it on drop so `CAMetalDrawable` returns to the 3-slot pool immediately.
    struct AutoreleasePoolGuard(*mut c_void);

    impl AutoreleasePoolGuard {
        fn push() -> Self {
            // SAFETY: `objc_autoreleasePoolPush` always returns a valid paired pool token for `objc_autoreleasePoolPop`.
            Self(unsafe { objc_autoreleasePoolPush() })
        }
    }

    impl Drop for AutoreleasePoolGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `objc_autoreleasePoolPush` on this thread and popped once in LIFO order.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }

    /// RAII wrapper owning a `+1` retained Objective-C object pointer and releasing it on drop.
    struct OwnedObjcObject(*mut c_void);

    impl OwnedObjcObject {
        fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for OwnedObjcObject {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `OwnedObjcObject` exclusively owns one retain count on `self.0`.
                unsafe { objc_release(self.0) };
            }
        }
    }

    /// RAII guard disabling `CAMetalLayer.framebufferOnly` for CPU readback and unconditionally restoring its prior value on drop.
    struct FramebufferOnlyGuard {
        layer: *mut c_void,
        previous: i8,
        set_sel: *const c_void,
    }

    impl FramebufferOnlyGuard {
        /// Reads `[layer framebufferOnly]`, disables it for texture readback, and returns a drop guard restoring the prior value.
        ///
        /// Safety invariants: `layer` must be a valid non-null `CAMetalLayer` pointer on the main thread.
        unsafe fn disable(layer: *mut c_void) -> Result<Self, CoreError> {
            let get_sel = register_sel(c"framebufferOnly")?;
            let set_sel = register_sel(c"setFramebufferOnly:")?;
            // SAFETY: Caller guarantees `layer` is a valid `CAMetalLayer` responding to `framebufferOnly` and `setFramebufferOnly:`.
            let previous = unsafe { msg_send_bool(layer, get_sel) };
            // SAFETY: `setFramebufferOnly:` takes a single ObjC `BOOL` (`i8`) and returns `void`.
            unsafe { msg_send_void_bool(layer, set_sel, OBJC_NO) };
            Ok(Self {
                layer,
                previous,
                set_sel,
            })
        }
    }

    impl Drop for FramebufferOnlyGuard {
        fn drop(&mut self) {
            // SAFETY: `self.layer` remains alive for the synchronous capture scope and responds to `setFramebufferOnly:`.
            unsafe { msg_send_void_bool(self.layer, self.set_sel, self.previous) };
        }
    }

    /// RAII guard arming thread-local capture state for one `displayLayer:` invocation and releasing any captured objects on early drop.
    struct CaptureSessionGuard {
        armed: bool,
    }

    impl CaptureSessionGuard {
        fn arm(target_layer: *mut c_void) -> Result<Self, CoreError> {
            let already_armed = ACTIVE_CAPTURE.with(|cell| {
                if cell.get().is_some() {
                    true
                } else {
                    cell.set(Some(ActiveCaptureState {
                        target_layer,
                        drawable: ptr::null_mut(),
                        cmd_buf: ptr::null_mut(),
                    }));
                    false
                }
            });
            if already_armed {
                return Err(CoreError::backend(
                    "macos_capture",
                    "re-entrant headless Metal capture on the same thread is not permitted",
                ));
            }
            Ok(Self { armed: true })
        }

        fn finish(mut self) -> Result<(OwnedObjcObject, OwnedObjcObject), CoreError> {
            self.armed = false;
            let state = ACTIVE_CAPTURE.with(|cell| cell.take()).ok_or_else(|| {
                CoreError::backend("macos_capture", "capture thread-local state missing")
            })?;
            let drawable = OwnedObjcObject(state.drawable);
            let cmd_buf = OwnedObjcObject(state.cmd_buf);
            if drawable.as_ptr().is_null() {
                return Err(CoreError::backend(
                    "macos_capture",
                    "displayLayer did not acquire a CAMetalDrawable (ensure window.refresh() was called)",
                ));
            }
            if cmd_buf.as_ptr().is_null() {
                return Err(CoreError::backend(
                    "macos_capture",
                    "displayLayer did not schedule an MTLCommandBuffer",
                ));
            }
            Ok((drawable, cmd_buf))
        }
    }

    impl Drop for CaptureSessionGuard {
        fn drop(&mut self) {
            if self.armed {
                self.armed = false;
                if let Some(state) = ACTIVE_CAPTURE.with(|cell| cell.take()) {
                    let _drawable = OwnedObjcObject(state.drawable);
                    let _cmd_buf = OwnedObjcObject(state.cmd_buf);
                }
            }
        }
    }

    /// Registers an Objective-C selector or returns a typed `CoreError` if null.
    fn register_sel(name: &CStr) -> Result<*const c_void, CoreError> {
        // SAFETY: `name` is a valid NUL-terminated C string literal.
        let sel = unsafe { sel_registerName(name.as_ptr()) };
        if sel.is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                format!("failed to register ObjC selector {:?}", name),
            ));
        }
        Ok(sel)
    }

    /// Looks up a named Objective-C class or returns a typed `CoreError` if unavailable.
    fn lookup_class(name: &CStr) -> Result<*mut c_void, CoreError> {
        // SAFETY: `name` is a valid NUL-terminated C string literal.
        let cls = unsafe { objc_getClass(name.as_ptr()) };
        if cls.is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                format!("ObjC class {:?} is unavailable", name),
            ));
        }
        Ok(cls)
    }

    /// Invokes a 0-argument ObjC method returning a pointer (`id`).
    unsafe fn msg_send_ptr(target: *mut c_void, sel: *const c_void) -> *mut c_void {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `() -> id`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel)
        }
    }

    /// Invokes a 0-argument ObjC method returning `void`.
    unsafe fn msg_send_void(target: *mut c_void, sel: *const c_void) {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `() -> ()`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel);
        }
    }

    /// Invokes a 1-pointer-argument ObjC method returning `void`.
    unsafe fn msg_send_void_ptr(target: *mut c_void, sel: *const c_void, arg: *mut c_void) {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `(id) -> ()`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel, arg);
        }
    }

    /// Invokes a 0-argument ObjC method returning `BOOL` (`i8`).
    unsafe fn msg_send_bool(target: *mut c_void, sel: *const c_void) -> i8 {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `() -> BOOL`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) -> i8 =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel)
        }
    }

    /// Invokes a 1-pointer-argument ObjC method returning `BOOL` (`i8`).
    unsafe fn msg_send_bool_ptr(target: *mut c_void, sel: *const c_void, arg: *mut c_void) -> i8 {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `(Class) -> BOOL`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> i8 =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel, arg)
        }
    }

    /// Invokes a 1-`isize`-argument ObjC method returning `BOOL` (`i8`).
    unsafe fn msg_send_bool_isize(target: *mut c_void, sel: *const c_void, arg: isize) -> i8 {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `(NSInteger) -> BOOL`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void, isize) -> i8 =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel, arg)
        }
    }

    /// Invokes a 1-`BOOL`-argument ObjC method returning `void`.
    unsafe fn msg_send_void_bool(target: *mut c_void, sel: *const c_void, arg: i8) {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `(BOOL) -> ()`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void, i8) =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel, arg);
        }
    }

    /// Invokes a 0-argument ObjC method returning `NSInteger` (`isize`).
    unsafe fn msg_send_isize(target: *mut c_void, sel: *const c_void) -> isize {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `() -> NSInteger`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) -> isize =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel)
        }
    }

    /// Invokes a 0-argument ObjC method returning `NSUInteger` (`usize`).
    unsafe fn msg_send_usize(target: *mut c_void, sel: *const c_void) -> usize {
        // SAFETY: Caller ensures `target` responds to `sel` with signature `() -> NSUInteger`.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) -> usize =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel)
        }
    }

    /// Invokes a 0-argument ObjC method returning `CGSize`.
    unsafe fn msg_send_cg_size(target: *mut c_void, sel: *const c_void) -> CgSize {
        // SAFETY: `CGSize` is two `f64`s (16 bytes), returned in FP registers via `objc_msgSend` on arm64 and x86_64 macOS.
        unsafe {
            let func: unsafe extern "C" fn(*mut c_void, *const c_void) -> CgSize =
                std::mem::transmute(objc_msgSend as *const c_void);
            func(target, sel)
        }
    }

    /// Invokes `[MTLTexture getBytes:bytesPerRow:fromRegion:mipmapLevel:]`.
    unsafe fn msg_send_texture_get_bytes(
        texture: *mut c_void,
        sel: *const c_void,
        pixel_bytes: *mut c_void,
        bytes_per_row: usize,
        region: MtlRegion,
        mipmap_level: usize,
    ) {
        // SAFETY: Caller guarantees `pixel_bytes` points to at least `bytes_per_row * region.size.height` writable bytes.
        unsafe {
            let func: unsafe extern "C" fn(
                *mut c_void,
                *const c_void,
                *mut c_void,
                usize,
                MtlRegion,
                usize,
            ) = std::mem::transmute(objc_msgSend as *const c_void);
            func(
                texture,
                sel,
                pixel_bytes,
                bytes_per_row,
                region,
                mipmap_level,
            );
        }
    }

    /// Swizzled `CAMetalLayer.nextDrawable` IMP retaining the drawable only for the active thread's target layer.
    unsafe extern "C" fn hooked_next_drawable(
        this: *mut c_void,
        sel: *const c_void,
    ) -> *mut c_void {
        let orig_ptr = ORIG_NEXT_DRAWABLE.load(Ordering::Acquire);
        if orig_ptr.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `ORIG_NEXT_DRAWABLE` stores the original `CAMetalLayer.nextDrawable` IMP before hook installation.
        let orig: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
            unsafe { std::mem::transmute(orig_ptr) };
        // SAFETY: Forwarding `(this, sel)` with the exact original signature.
        let drawable = unsafe { orig(this, sel) };
        if !drawable.is_null() {
            ACTIVE_CAPTURE.with(|cell| {
                if let Some(mut state) = cell.get()
                    && state.target_layer == this
                {
                    if !state.drawable.is_null() {
                        // SAFETY: Releasing a previously retained drawable before overwriting the slot prevents leaks.
                        unsafe { objc_release(state.drawable) };
                    }
                    // SAFETY: Retaining `drawable` keeps it alive past `[displayLayer:]` until `CaptureSessionGuard` finishes.
                    state.drawable = unsafe { objc_retain(drawable) };
                    cell.set(Some(state));
                }
            });
        }
        drawable
    }

    /// Swizzled `MTLCommandBuffer.waitUntilScheduled` IMP retaining the active thread's command buffer before forwarding.
    unsafe extern "C" fn hooked_wait_until_scheduled(this: *mut c_void, sel: *const c_void) {
        if !this.is_null() {
            ACTIVE_CAPTURE.with(|cell| {
                if let Some(mut state) = cell.get() {
                    if !state.cmd_buf.is_null() {
                        // SAFETY: Releasing any prior retained command buffer prevents leaks on retry.
                        unsafe { objc_release(state.cmd_buf) };
                    }
                    // SAFETY: Retaining `this` keeps the command buffer alive for `[cmd_buf waitUntilCompleted]`.
                    state.cmd_buf = unsafe { objc_retain(this) };
                    cell.set(Some(state));
                }
            });
        }
        let orig_ptr = ORIG_WAIT_UNTIL_SCHEDULED.load(Ordering::Acquire);
        if orig_ptr.is_null() {
            return;
        }
        // SAFETY: `ORIG_WAIT_UNTIL_SCHEDULED` stores the original `waitUntilScheduled` IMP before hook installation.
        let orig: unsafe extern "C" fn(*mut c_void, *const c_void) =
            unsafe { std::mem::transmute(orig_ptr) };
        // SAFETY: Forwarding `(this, sel)` with the exact original signature.
        unsafe { orig(this, sel) };
    }

    /// Installs process-wide `OnceLock`-guarded method hooks on `CAMetalLayer.nextDrawable` and the dynamically discovered `MTLCommandBuffer.waitUntilScheduled`.
    fn ensure_hooks_installed(device: *mut c_void) -> Result<(), CoreError> {
        let outcome = HOOKS_INSTALLED.get_or_init(|| install_hooks_once(device));
        match outcome {
            Ok(()) => Ok(()),
            Err(message) => Err(CoreError::backend("macos_capture", message.clone())),
        }
    }

    /// Probes the concrete `MTLCommandBuffer` class from `device` and installs both thread-local-scoped IMP hooks race-freely.
    fn install_hooks_once(device: *mut c_void) -> Result<(), String> {
        let _probe_pool = AutoreleasePoolGuard::push();
        let metal_layer_cls = lookup_class(c"CAMetalLayer").map_err(|e| e.to_string())?;
        let next_drawable_sel = register_sel(c"nextDrawable").map_err(|e| e.to_string())?;
        // SAFETY: `metal_layer_cls` and `next_drawable_sel` are validated non-null ObjC runtime handles.
        let next_drawable_method =
            unsafe { class_getInstanceMethod(metal_layer_cls, next_drawable_sel) };
        if next_drawable_method.is_null() {
            return Err("CAMetalLayer.nextDrawable method not found".into());
        }

        let new_queue_sel = register_sel(c"newCommandQueue").map_err(|e| e.to_string())?;
        let cmd_buf_sel = register_sel(c"commandBuffer").map_err(|e| e.to_string())?;
        // SAFETY: `device` is a valid non-null `MTLDevice` whose `newCommandQueue` returns a `+1` owned `MTLCommandQueue`.
        let probe_queue = OwnedObjcObject(unsafe { msg_send_ptr(device, new_queue_sel) });
        if probe_queue.as_ptr().is_null() {
            return Err("MTLDevice.newCommandQueue returned null during hook probe".into());
        }
        // SAFETY: `probe_queue` is a valid non-null `MTLCommandQueue` whose `commandBuffer` returns an autoreleased command buffer.
        let probe_cmd_buf = unsafe { msg_send_ptr(probe_queue.as_ptr(), cmd_buf_sel) };
        if probe_cmd_buf.is_null() {
            return Err("MTLCommandQueue.commandBuffer returned null during hook probe".into());
        }
        // SAFETY: `probe_cmd_buf` is a live Objective-C object returned by Metal.
        let cmd_buf_cls = unsafe { object_getClass(probe_cmd_buf) };
        if cmd_buf_cls.is_null() {
            return Err("object_getClass(probe_cmd_buf) returned null".into());
        }
        let wait_scheduled_sel = register_sel(c"waitUntilScheduled").map_err(|e| e.to_string())?;
        // SAFETY: `cmd_buf_cls` and `wait_scheduled_sel` are validated non-null ObjC runtime handles.
        let wait_scheduled_method =
            unsafe { class_getInstanceMethod(cmd_buf_cls, wait_scheduled_sel) };
        if wait_scheduled_method.is_null() {
            return Err("MTLCommandBuffer.waitUntilScheduled method not found".into());
        }

        let next_hook_fn: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
            hooked_next_drawable;
        let next_hook_imp = next_hook_fn as *const c_void;
        let wait_hook_fn: unsafe extern "C" fn(*mut c_void, *const c_void) =
            hooked_wait_until_scheduled;
        let wait_hook_imp = wait_hook_fn as *const c_void;

        // SAFETY: Reading both existing IMPs before mutating either method ensures all checks pass before any side effect (`PROG-064`) and concurrent callers always observe a valid original IMP.
        unsafe {
            let orig_next = method_getImplementation(next_drawable_method);
            if orig_next.is_null() {
                return Err("CAMetalLayer.nextDrawable IMP is null".into());
            }
            let orig_wait = method_getImplementation(wait_scheduled_method);
            if orig_wait.is_null() {
                return Err("MTLCommandBuffer.waitUntilScheduled IMP is null".into());
            }

            if orig_next != next_hook_imp {
                ORIG_NEXT_DRAWABLE.store(orig_next.cast_mut(), Ordering::Release);
                let prev = method_setImplementation(next_drawable_method, next_hook_imp);
                if !prev.is_null() && prev != next_hook_imp && prev != orig_next {
                    ORIG_NEXT_DRAWABLE.store(prev.cast_mut(), Ordering::Release);
                }
            }
            if orig_wait != wait_hook_imp {
                ORIG_WAIT_UNTIL_SCHEDULED.store(orig_wait.cast_mut(), Ordering::Release);
                let prev = method_setImplementation(wait_scheduled_method, wait_hook_imp);
                if !prev.is_null() && prev != wait_hook_imp && prev != orig_wait {
                    ORIG_WAIT_UNTIL_SCHEDULED.store(prev.cast_mut(), Ordering::Release);
                }
            }
        }
        Ok(())
    }

    /// Executes a 1-shot `MTLBlitCommandEncoder.synchronizeResource:` pass for `MTLStorageModeManaged` textures.
    unsafe fn synchronize_managed_texture(
        device: *mut c_void,
        texture: *mut c_void,
    ) -> Result<(), CoreError> {
        let new_queue_sel = register_sel(c"newCommandQueue")?;
        let cmd_buf_sel = register_sel(c"commandBuffer")?;
        let blit_sel = register_sel(c"blitCommandEncoder")?;
        let sync_sel = register_sel(c"synchronizeResource:")?;
        let end_sel = register_sel(c"endEncoding")?;
        let commit_sel = register_sel(c"commit")?;
        let wait_sel = register_sel(c"waitUntilCompleted")?;

        // SAFETY: `device` is a valid `MTLDevice`; `newCommandQueue` returns a `+1` owned `MTLCommandQueue`.
        let queue = OwnedObjcObject(unsafe { msg_send_ptr(device, new_queue_sel) });
        if queue.as_ptr().is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                "MTLDevice.newCommandQueue returned null during managed texture sync",
            ));
        }
        // SAFETY: `queue` is a valid `MTLCommandQueue` inside an active autorelease pool.
        let cmd_buf = unsafe { msg_send_ptr(queue.as_ptr(), cmd_buf_sel) };
        if cmd_buf.is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                "MTLCommandQueue.commandBuffer returned null during managed texture sync",
            ));
        }
        // SAFETY: `cmd_buf` is a valid uncommitted `MTLCommandBuffer`.
        let encoder = unsafe { msg_send_ptr(cmd_buf, blit_sel) };
        if encoder.is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                "MTLCommandBuffer.blitCommandEncoder returned null",
            ));
        }
        // SAFETY: `encoder` is an active `MTLBlitCommandEncoder` and `texture` is a valid managed `MTLTexture`.
        unsafe {
            msg_send_void_ptr(encoder, sync_sel, texture);
            msg_send_void(encoder, end_sel);
            msg_send_void(cmd_buf, commit_sel);
            msg_send_void(cmd_buf, wait_sel);
        }
        Ok(())
    }

    /// Returns `true` when both `CGSize` dimensions are finite and strictly positive.
    fn is_valid_drawable_size(size: CgSize) -> bool {
        size.width.is_finite() && size.height.is_finite() && size.width > 0.0 && size.height > 0.0
    }

    /// Sets `[NSApplication sharedApplication]` to `NSApplicationActivationPolicyProhibited`.
    pub(super) fn set_headless_activation_policy() -> Result<(), CoreError> {
        let _pool = AutoreleasePoolGuard::push();
        let app_cls = lookup_class(c"NSApplication")?;
        let shared_sel = register_sel(c"sharedApplication")?;
        let get_policy_sel = register_sel(c"activationPolicy")?;
        let set_policy_sel = register_sel(c"setActivationPolicy:")?;
        // SAFETY: `NSApplication` responds to `+sharedApplication`, `-activationPolicy`, and `-setActivationPolicy:` on the main thread.
        let app = unsafe { msg_send_ptr(app_cls, shared_sel) };
        if app.is_null() {
            return Err(CoreError::backend(
                "macos_capture",
                "[NSApplication sharedApplication] returned null",
            ));
        }
        // SAFETY: `app` is the singleton `NSApplication` instance.
        let current_policy = unsafe { msg_send_isize(app, get_policy_sel) };
        if current_policy == NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED {
            return Ok(());
        }
        // SAFETY: `app` is the singleton `NSApplication` instance.
        let accepted = unsafe {
            msg_send_bool_isize(
                app,
                set_policy_sel,
                NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED,
            )
        };
        // SAFETY: `app` is the singleton `NSApplication` instance.
        let final_policy = unsafe { msg_send_isize(app, get_policy_sel) };
        if accepted == OBJC_NO && final_policy != NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED {
            return Err(CoreError::backend(
                "macos_capture",
                format!(
                    "NSApplication rejected NSApplicationActivationPolicyProhibited (policy remained {final_policy})"
                ),
            ));
        }
        Ok(())
    }

    /// Performs the synchronous main-thread `CAMetalLayer` capture and PNG encoding sequence.
    pub(super) fn capture_ns_view_png(ns_view: *mut c_void) -> Result<CapturedPng, CoreError> {
        let layer_sel = register_sel(c"layer")?;
        let is_kind_sel = register_sel(c"isKindOfClass:")?;
        let drawable_size_sel = register_sel(c"drawableSize")?;
        let backing_changed_sel = register_sel(c"viewDidChangeBackingProperties")?;
        let device_sel = register_sel(c"device")?;
        let display_layer_sel = register_sel(c"displayLayer:")?;
        let wait_completed_sel = register_sel(c"waitUntilCompleted")?;
        let texture_sel = register_sel(c"texture")?;
        let width_sel = register_sel(c"width")?;
        let height_sel = register_sel(c"height")?;
        let storage_mode_sel = register_sel(c"storageMode")?;
        let get_bytes_sel = register_sel(c"getBytes:bytesPerRow:fromRegion:mipmapLevel:")?;
        let metal_layer_cls = lookup_class(c"CAMetalLayer")?;

        let (raw_bgra, width, height, bytes_per_row) = {
            let _pool = AutoreleasePoolGuard::push();

            // SAFETY: Caller guarantees `ns_view` is a live AppKit `NSView` on the main thread.
            let layer = unsafe { msg_send_ptr(ns_view, layer_sel) };
            if layer.is_null() {
                return Err(CoreError::backend(
                    "macos_capture",
                    "NSView has no backing CALayer",
                ));
            }
            // SAFETY: `layer` and `metal_layer_cls` are validated non-null ObjC objects.
            let is_metal_layer = unsafe { msg_send_bool_ptr(layer, is_kind_sel, metal_layer_cls) };
            if is_metal_layer == OBJC_NO {
                return Err(CoreError::backend(
                    "macos_capture",
                    "NSView backing layer is not a CAMetalLayer",
                ));
            }

            // SAFETY: `layer` is verified to be a `CAMetalLayer`.
            let mut drawable_size = unsafe { msg_send_cg_size(layer, drawable_size_sel) };
            if !is_valid_drawable_size(drawable_size) {
                // SAFETY: Calling `viewDidChangeBackingProperties` initializes GPUI's `MetalRenderer` drawable size and intermediate textures for hidden windows.
                unsafe { msg_send_void(ns_view, backing_changed_sel) };
                // SAFETY: Re-reading `drawableSize` after backing initialization.
                drawable_size = unsafe { msg_send_cg_size(layer, drawable_size_sel) };
            }
            if !is_valid_drawable_size(drawable_size) {
                return Err(CoreError::backend(
                    "macos_capture",
                    format!(
                        "CAMetalLayer drawableSize remained invalid ({}x{})",
                        drawable_size.width, drawable_size.height
                    ),
                ));
            }

            // SAFETY: `layer` is a verified `CAMetalLayer`.
            let device = unsafe { msg_send_ptr(layer, device_sel) };
            if device.is_null() {
                return Err(CoreError::backend(
                    "macos_capture",
                    "CAMetalLayer has no assigned MTLDevice",
                ));
            }
            ensure_hooks_installed(device)?;

            // SAFETY: `layer` is a verified `CAMetalLayer` alive for this scope.
            let _fb_guard = unsafe { FramebufferOnlyGuard::disable(layer)? };
            let capture_guard = CaptureSessionGuard::arm(layer)?;

            // SAFETY: Calling `[ns_view displayLayer: layer]` outside any GPUI `AppCell` borrow synchronously renders one full frame into `layer`.
            unsafe { msg_send_void_ptr(ns_view, display_layer_sel, layer) };

            let (drawable, cmd_buf) = capture_guard.finish()?;
            // SAFETY: `cmd_buf` is a retained committed `MTLCommandBuffer`.
            unsafe { msg_send_void(cmd_buf.as_ptr(), wait_completed_sel) };

            // SAFETY: `drawable` is a retained `CAMetalDrawable`.
            let texture = unsafe { msg_send_ptr(drawable.as_ptr(), texture_sel) };
            if texture.is_null() {
                return Err(CoreError::backend(
                    "macos_capture",
                    "CAMetalDrawable.texture returned null",
                ));
            }
            // SAFETY: `texture` is a live `MTLTexture` backed by `drawable`.
            let width = unsafe { msg_send_usize(texture, width_sel) };
            // SAFETY: `texture` is a live `MTLTexture` backed by `drawable`.
            let height = unsafe { msg_send_usize(texture, height_sel) };
            // SAFETY: `texture` is a live `MTLTexture` backed by `drawable`.
            let storage_mode = unsafe { msg_send_usize(texture, storage_mode_sel) };

            if width == 0 || height == 0 {
                return Err(CoreError::backend(
                    "macos_capture",
                    format!("MTLTexture dimensions must be non-zero (got {width}x{height})"),
                ));
            }
            if storage_mode == MTL_STORAGE_MODE_MANAGED {
                // SAFETY: `device` and `texture` are valid live Metal objects inside the active autorelease pool.
                unsafe { synchronize_managed_texture(device, texture)? };
            }

            let bytes_per_row = width.checked_mul(BYTES_PER_PIXEL_RGBA).ok_or_else(|| {
                CoreError::backend("macos_capture", "MTLTexture bytes_per_row overflowed usize")
            })?;
            let total_bytes = bytes_per_row.checked_mul(height).ok_or_else(|| {
                CoreError::backend("macos_capture", "MTLTexture byte size overflowed usize")
            })?;
            let mut raw_bgra = vec![0u8; total_bytes];
            let region = MtlRegion {
                origin: MtlOrigin { x: 0, y: 0, z: 0 },
                size: MtlSize {
                    width,
                    height,
                    depth: 1,
                },
            };
            // SAFETY: `raw_bgra` has exact length `bytes_per_row * height`, `framebufferOnly` is `NO`, and GPU execution has completed.
            unsafe {
                msg_send_texture_get_bytes(
                    texture,
                    get_bytes_sel,
                    raw_bgra.as_mut_ptr().cast::<c_void>(),
                    bytes_per_row,
                    region,
                    0,
                );
            }
            (raw_bgra, width, height, bytes_per_row)
        };

        let width_u32 = u32::try_from(width).map_err(|_| {
            CoreError::backend(
                "macos_capture",
                format!("texture width {width} exceeds u32::MAX"),
            )
        })?;
        let height_u32 = u32::try_from(height).map_err(|_| {
            CoreError::backend(
                "macos_capture",
                format!("texture height {height} exceeds u32::MAX"),
            )
        })?;
        let rgba = bgra_rows_to_rgba(&raw_bgra, width, height, bytes_per_row)?;
        let png_bytes = encode_rgba_png(&rgba, width_u32, height_u32)?;
        Ok(CapturedPng {
            width: width_u32,
            height: height_u32,
            png_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io::Cursor;
    use std::ptr;

    use super::{bgra_rows_to_rgba, capture_ns_view_png, encode_rgba_png};

    type TestResult = Result<(), Box<dyn Error>>;

    fn assert_err_contains<T>(
        result: Result<T, owo_mux_core::CoreError>,
        expected: &str,
    ) -> TestResult {
        match result {
            Ok(_) => Err(format!("expected error containing `{expected}`, got Ok").into()),
            Err(err) => {
                let message = err.to_string();
                assert!(
                    message.contains(expected),
                    "expected error containing `{expected}`, got `{message}`"
                );
                Ok(())
            }
        }
    }

    #[test]
    fn bgra_rows_to_rgba_swizzles_channels_and_unpads_stride() -> TestResult {
        let src = [
            0x11, 0x22, 0x33, 0xFF, 0x44, 0x55, 0x66, 0x80, 0xDE, 0xAD, 0xBE, 0xEF, 0x77, 0x88,
            0x99, 0x00, 0xAA, 0xBB, 0xCC, 0xEE, 0xCA, 0xFE, 0xBA, 0xBE,
        ];
        let rgba = bgra_rows_to_rgba(&src, 2, 2, 12)?;
        assert_eq!(
            rgba,
            vec![
                0x33, 0x22, 0x11, 0xFF, 0x66, 0x55, 0x44, 0x80, 0x99, 0x88, 0x77, 0x00, 0xCC, 0xBB,
                0xAA, 0xEE,
            ]
        );
        Ok(())
    }

    #[test]
    fn bgra_rows_to_rgba_rejects_zero_dimensions_short_stride_short_slice_and_overflow()
    -> TestResult {
        assert_err_contains(bgra_rows_to_rgba(&[0; 16], 0, 2, 8), "non-zero")?;
        assert_err_contains(bgra_rows_to_rgba(&[0; 16], 2, 0, 8), "non-zero")?;
        assert_err_contains(
            bgra_rows_to_rgba(&[0; 16], 2, 2, 4),
            "smaller than row width",
        )?;
        assert_err_contains(bgra_rows_to_rgba(&[0; 15], 2, 2, 8), "too short")?;
        assert_err_contains(bgra_rows_to_rgba(&[], usize::MAX, 1, 4), "overflowed")?;
        assert_err_contains(bgra_rows_to_rgba(&[], 1, usize::MAX, 8), "overflowed")?;
        Ok(())
    }

    #[test]
    fn encode_rgba_png_round_trips_pixels_through_png_decoder() -> TestResult {
        let rgba = vec![
            0xE1, 0x2A, 0x4C, 0xFF, 0x10, 0x90, 0xD0, 0xFF, 0x20, 0xB0, 0x30, 0xFF, 0xF0, 0xE0,
            0x05, 0xFF,
        ];
        let png_bytes = encode_rgba_png(&rgba, 2, 2)?;
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']));

        let decoder = png::Decoder::new(Cursor::new(&png_bytes));
        let mut reader = decoder.read_info()?;
        let buf_size = reader
            .output_buffer_size()
            .ok_or("expected PNG output buffer size")?;
        let mut decoded = vec![0u8; buf_size];
        let info = reader.next_frame(&mut decoded)?;
        assert_eq!(info.width, 2);
        assert_eq!(info.height, 2);
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(&decoded[..info.buffer_size()], rgba.as_slice());
        Ok(())
    }

    #[test]
    fn encode_rgba_png_rejects_zero_dimensions_and_mismatched_buffer_len() -> TestResult {
        assert_err_contains(encode_rgba_png(&[], 0, 1), "non-zero")?;
        assert_err_contains(encode_rgba_png(&[], 1, 0), "non-zero")?;
        assert_err_contains(encode_rgba_png(&[0; 12], 2, 2), "does not match")?;
        assert_err_contains(encode_rgba_png(&[0; 20], 2, 2), "does not match")?;
        Ok(())
    }

    #[test]
    fn capture_ns_view_png_rejects_null_pointer() -> TestResult {
        assert_err_contains(capture_ns_view_png(ptr::null_mut()), "null")
    }
}
