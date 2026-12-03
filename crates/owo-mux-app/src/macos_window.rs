//! Lightweight macOS `CGWindowID` extraction for GPUI windows via `raw-window-handle` and AppKit FFI.

use gpui::Window;
#[cfg(target_os = "macos")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Converts an AppKit `NSWindow.windowNumber` (`NSInteger`) into a valid positive CoreGraphics `CGWindowID` (`u32`).
///
/// AppKit returns `<= 0` before a window has window-server backing; negative, zero, and values exceeding `u32::MAX`
/// return `None`.
pub fn validate_cg_window_id(window_number: isize) -> Option<u32> {
    u32::try_from(window_number).ok().filter(|&id| id > 0)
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

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::{c_char, c_void};

    use super::validate_cg_window_id;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    /// Queries `[[ns_view window] windowNumber]` on the AppKit main thread and validates it as a `CGWindowID`.
    ///
    /// Returns `None` if `ns_view` or its owning `NSWindow` is null, or if `windowNumber <= 0`.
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
}

#[cfg(test)]
mod tests {
    use super::validate_cg_window_id;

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
}
