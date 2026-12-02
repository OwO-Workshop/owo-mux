use std::collections::HashSet;

use code_buddy_core::{CoreError, PowerAssertion, PowerAssertionHandle, PowerEnvironment};

/// Maximum UTF-8 byte length for the IOKit `IOPMAssertionCreateWithDescription` `Name` parameter
/// (leaves room for a NUL terminator inside `pmset`'s 128-byte display buffer without splitting UTF-8).
#[cfg(target_os = "macos")]
const MAX_IOPM_ASSERTION_NAME_BYTES: usize = 127;

/// `kIOPMAssertPreventUserIdleSystemSleep` constant value from `IOKit/pwr_mgt/IOPMLib.h`.
#[cfg(target_os = "macos")]
const IOPM_ASSERT_PREVENT_USER_IDLE_SYSTEM_SLEEP: &str = "PreventUserIdleSystemSleep";

/// `kIOPMACPowerKey` constant value from `IOKit/ps/IOPowerSources.h`.
#[cfg(target_os = "macos")]
const IOPS_AC_POWER_KEY: &str = "AC Power";

/// `kIOPMBatteryPowerKey` constant value from `IOKit/ps/IOPowerSources.h`.
#[cfg(target_os = "macos")]
const IOPS_BATTERY_POWER_KEY: &str = "Battery Power";

/// `kIOPMUPSPowerKey` constant value from `IOKit/ps/IOPowerSources.h`.
#[cfg(target_os = "macos")]
const IOPS_UPS_POWER_KEY: &str = "UPS Power";

/// `kIOReturnSuccess` / `kCGErrorSuccess` status code for macOS system frameworks.
#[cfg(target_os = "macos")]
const MACOS_SUCCESS: i32 = 0;

/// `kIOReturnNotFound` (`0xe00002f0`) returned by `IOPMAssertionRelease` if `powerd` already cleared the assertion.
#[cfg(target_os = "macos")]
const IO_RETURN_NOT_FOUND: i32 = 0xe000_02f0_u32 as i32;

/// `kCFStringEncodingUTF8` from `CoreFoundation/CFString.h`.
#[cfg(target_os = "macos")]
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

/// CoreFoundation `Boolean` false value (`0`).
#[cfg(target_os = "macos")]
const CF_BOOLEAN_FALSE: u8 = 0;

/// Zero timeout instructing `IOPMAssertionCreateWithDescription` to hold the assertion until released or process exit.
#[cfg(target_os = "macos")]
const IOPM_NO_TIMEOUT_SECONDS: f64 = 0.0;

/// `maxDisplays = 0` queries the count of online displays without populating a buffer per `CGDirectDisplay.h`.
#[cfg(target_os = "macos")]
const CG_QUERY_DISPLAY_COUNT_MAX: u32 = 0;

/// Extra display slots reserved during `CGGetOnlineDisplayList` fetch to absorb concurrent display hot-plugs.
#[cfg(target_os = "macos")]
const DISPLAY_HOTPLUG_HEADROOM: u32 = 4;

/// `CGDisplayIsBuiltin` returns `0` (`false`) for external displays.
#[cfg(target_os = "macos")]
const CG_DISPLAY_IS_EXTERNAL: std::ffi::c_int = 0;

/// Stack buffer capacity in bytes for copying short IOPS power-source strings (`"AC Power"`, `"Battery Power"`, `"UPS Power"`).
#[cfg(target_os = "macos")]
const POWER_SOURCE_CSTRING_BUF_LEN: usize = 64;

/// Unprivileged macOS `PowerAssertion` adapter backed by IOKit and CoreGraphics frameworks.
///
/// Acquires `kIOPMAssertPreventUserIdleSystemSleep` via `IOPMAssertionCreateWithDescription`,
/// releases handles cleanly via `IOPMAssertionRelease` (including on `Drop`), and probes live
/// AC/battery power and external display status without spawning subprocesses or requesting root.
#[derive(Debug, Default)]
pub struct MacOsPowerAssertion {
    active_handles: HashSet<PowerAssertionHandle>,
}

impl MacOsPowerAssertion {
    /// Creates a new macOS IOKit power assertion adapter with no active assertions.
    pub fn new() -> Self {
        Self {
            active_handles: HashSet::new(),
        }
    }

    /// Returns the number of live OS power assertions currently owned by this adapter.
    pub fn active_handle_count(&self) -> usize {
        self.active_handles.len()
    }
}

impl PowerAssertion for MacOsPowerAssertion {
    fn acquire_idle_sleep_assertion(
        &mut self,
        reason: &str,
    ) -> Result<PowerAssertionHandle, CoreError> {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return Err(CoreError::backend(
                "acquire_idle_sleep_assertion",
                "assertion reason cannot be empty",
            ));
        }

        #[cfg(target_os = "macos")]
        {
            let raw_id = macos_ffi::create_idle_sleep_assertion(trimmed)?;
            let handle = PowerAssertionHandle::new(raw_id);
            self.active_handles.insert(handle);
            Ok(handle)
        }

        #[cfg(not(target_os = "macos"))]
        {
            Err(CoreError::backend(
                "acquire_idle_sleep_assertion",
                "MacOsPowerAssertion is only supported on macOS",
            ))
        }
    }

    fn release_assertion(&mut self, handle: PowerAssertionHandle) -> Result<(), CoreError> {
        if !self.active_handles.contains(&handle) {
            return Err(CoreError::backend(
                "release_assertion",
                format!("unknown power assertion handle {}", handle.raw()),
            ));
        }

        #[cfg(target_os = "macos")]
        {
            macos_ffi::release_assertion(handle.raw())?;
            self.active_handles.remove(&handle);
            Ok(())
        }

        #[cfg(not(target_os = "macos"))]
        {
            Err(CoreError::backend(
                "release_assertion",
                "MacOsPowerAssertion is only supported on macOS",
            ))
        }
    }

    fn probe_environment(&self) -> Result<PowerEnvironment, CoreError> {
        probe_macos_power_environment()
    }
}

/// Probes live macOS AC/battery power source and external display status via IOKit and CoreGraphics.
///
/// Safe to invoke from a background `QOS_CLASS_UTILITY` worker thread so Mach IPC never blocks GPUI frames.
pub fn probe_macos_power_environment() -> Result<PowerEnvironment, CoreError> {
    #[cfg(target_os = "macos")]
    {
        let source = macos_ffi::probe_power_source()?;
        let external_display_connected = macos_ffi::probe_external_display_connected()?;
        Ok(PowerEnvironment {
            source,
            external_display_connected,
        })
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(CoreError::backend(
            "probe_environment",
            "MacOsPowerAssertion is only supported on macOS",
        ))
    }
}

impl Drop for MacOsPowerAssertion {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            for handle in self.active_handles.drain() {
                if let Err(err) = macos_ffi::release_assertion(handle.raw()) {
                    eprintln!(
                        "code-buddy failed to release macOS IOPMAssertion {} on drop: {err}",
                        handle.raw()
                    );
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr;

    use code_buddy_core::{CoreError, PowerSource};

    use super::{
        CF_BOOLEAN_FALSE, CF_STRING_ENCODING_UTF8, CG_DISPLAY_IS_EXTERNAL,
        CG_QUERY_DISPLAY_COUNT_MAX, DISPLAY_HOTPLUG_HEADROOM, IO_RETURN_NOT_FOUND,
        IOPM_ASSERT_PREVENT_USER_IDLE_SYSTEM_SLEEP, IOPM_NO_TIMEOUT_SECONDS, IOPS_AC_POWER_KEY,
        IOPS_BATTERY_POWER_KEY, IOPS_UPS_POWER_KEY, MACOS_SUCCESS, MAX_IOPM_ASSERTION_NAME_BYTES,
        POWER_SOURCE_CSTRING_BUF_LEN,
    };

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;

    // SAFETY: Signatures match Apple's macOS SDK headers (`IOKit/pwr_mgt/IOPMLib.h` and `IOKit/ps/IOPowerSources.h`).
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithDescription(
            assertion_type: CFStringRef,
            name: CFStringRef,
            details: CFStringRef,
            human_readable_reason: CFStringRef,
            localization_bundle_path: CFStringRef,
            timeout: f64,
            timeout_action: CFStringRef,
            assertion_id: *mut u32,
        ) -> i32;

        fn IOPMAssertionRelease(assertion_id: u32) -> i32;

        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;

        fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
    }

    // SAFETY: Signatures match Apple's macOS SDK headers (`CoreFoundation/CFString.h` and `CoreFoundation/CFBase.h`).
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;

        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;

        fn CFRelease(cf: CFTypeRef);
    }

    // SAFETY: Signatures match Apple's macOS SDK headers (`CoreGraphics/CGDirectDisplay.h` and `CGDisplayConfiguration.h`).
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetOnlineDisplayList(
            max_displays: u32,
            online_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;

        fn CGDisplayIsBuiltin(display: u32) -> c_int;
    }

    /// RAII wrapper around an owned `CFTypeRef` ensuring `CFRelease` always runs on scope exit.
    struct OwnedCfRef(CFTypeRef);

    impl OwnedCfRef {
        /// Wraps a newly created CoreFoundation object pointer, failing if `ptr` is null.
        fn from_raw(ptr: CFTypeRef, context: &str) -> Result<Self, CoreError> {
            if ptr.is_null() {
                return Err(CoreError::backend(
                    context,
                    "CoreFoundation returned null object reference",
                ));
            }
            Ok(Self(ptr))
        }

        /// Returns the borrowed raw `CFTypeRef` for FFI calls without transferring ownership.
        fn as_raw(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for OwnedCfRef {
        fn drop(&mut self) {
            // SAFETY: `self.0` was verified non-null on construction and is owned exclusively by this wrapper.
            unsafe {
                CFRelease(self.0);
            }
        }
    }

    /// Allocates an owned UTF-8 `CFStringRef` copy of `text`, failing if length overflows `CFIndex` or allocation returns null.
    fn create_cf_string(text: &str, context: &str) -> Result<OwnedCfRef, CoreError> {
        let len = isize::try_from(text.len())
            .map_err(|_| CoreError::backend(context, "string length exceeds CFIndex range"))?;
        // SAFETY: `text.as_ptr()` is valid for `len` UTF-8 bytes; passing null allocator selects `kCFAllocatorDefault`.
        let raw = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                text.as_ptr(),
                len,
                CF_STRING_ENCODING_UTF8,
                CF_BOOLEAN_FALSE,
            )
        };
        OwnedCfRef::from_raw(raw, context)
    }

    /// Truncates `input` on a valid UTF-8 character boundary so its byte length never exceeds `max_bytes`.
    fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> &str {
        if input.len() <= max_bytes {
            return input;
        }
        let mut cutoff = max_bytes;
        while cutoff > 0 && !input.is_char_boundary(cutoff) {
            cutoff -= 1;
        }
        &input[..cutoff]
    }

    /// Acquires an unprivileged IOKit `PreventUserIdleSystemSleep` assertion and returns its numeric handle.
    pub(super) fn create_idle_sleep_assertion(reason: &str) -> Result<u32, CoreError> {
        let assertion_type = create_cf_string(
            IOPM_ASSERT_PREVENT_USER_IDLE_SYSTEM_SLEEP,
            "IOPMAssertionCreateWithDescription",
        )?;
        let short_name = truncate_utf8_bytes(reason, MAX_IOPM_ASSERTION_NAME_BYTES);
        let cf_name = create_cf_string(short_name, "IOPMAssertionCreateWithDescription")?;
        let cf_details = create_cf_string(reason, "IOPMAssertionCreateWithDescription")?;
        let mut assertion_id: u32 = 0;

        // SAFETY: All non-null CFStringRef arguments are owned by `OwnedCfRef` for the duration of the call.
        // Both `human_readable_reason` and `localization_bundle_path` are passed as NULL together per `IOPMLib.h`
        // (which requires a bundle path whenever a localized human-readable reason is supplied), `timeout_action`
        // is nullable when `timeout == 0.0`, and `assertion_id` points to valid initialized stack storage.
        let status = unsafe {
            IOPMAssertionCreateWithDescription(
                assertion_type.as_raw(),
                cf_name.as_raw(),
                cf_details.as_raw(),
                ptr::null(),
                ptr::null(),
                IOPM_NO_TIMEOUT_SECONDS,
                ptr::null(),
                &mut assertion_id,
            )
        };

        if status != MACOS_SUCCESS {
            return Err(CoreError::backend(
                "IOPMAssertionCreateWithDescription",
                format!("IOKit returned error code 0x{status:08x}"),
            ));
        }

        Ok(assertion_id)
    }

    /// Releases a previously acquired IOKit power assertion, treating `kIOReturnNotFound` as already released.
    pub(super) fn release_assertion(assertion_id: u32) -> Result<(), CoreError> {
        // SAFETY: `assertion_id` was returned by `IOPMAssertionCreateWithDescription` and tracked as active.
        let status = unsafe { IOPMAssertionRelease(assertion_id) };
        // If `powerd` already cleared or invalidated the tracked handle (e.g. after daemon restart),
        // treat `kIOReturnNotFound` as released so Keep Alive cannot wedge permanently enabled.
        if status == MACOS_SUCCESS || status == IO_RETURN_NOT_FOUND {
            return Ok(());
        }
        Err(CoreError::backend(
            "IOPMAssertionRelease",
            format!("IOKit returned error code 0x{status:08x} for handle {assertion_id}"),
        ))
    }

    /// Queries IOKit's active power source (`Ac`, `Battery`, `Ups`, or `Unknown`).
    pub(super) fn probe_power_source() -> Result<PowerSource, CoreError> {
        // SAFETY: `IOPSCopyPowerSourcesInfo` takes no arguments and returns an owned CFTypeRef or null on failure.
        let raw_snapshot = unsafe { IOPSCopyPowerSourcesInfo() };
        let snapshot = OwnedCfRef::from_raw(raw_snapshot, "IOPSCopyPowerSourcesInfo")?;

        // SAFETY: `snapshot.as_raw()` is a live non-null snapshot from `IOPSCopyPowerSourcesInfo`.
        // Per Apple's "Get" rule, the returned CFStringRef is borrowed and must not be CFReleased.
        let source_cf_str = unsafe { IOPSGetProvidingPowerSourceType(snapshot.as_raw()) };
        if source_cf_str.is_null() {
            return Ok(PowerSource::Unknown);
        }

        let mut buffer = [0 as c_char; POWER_SOURCE_CSTRING_BUF_LEN];
        let buffer_len = isize::try_from(buffer.len()).map_err(|_| {
            CoreError::backend("CFStringGetCString", "buffer length exceeds CFIndex range")
        })?;
        // SAFETY: `source_cf_str` is a valid non-null CFStringRef and `buffer` has `buffer_len` writable bytes.
        let copied = unsafe {
            CFStringGetCString(
                source_cf_str,
                buffer.as_mut_ptr(),
                buffer_len,
                CF_STRING_ENCODING_UTF8,
            )
        };
        if copied == CF_BOOLEAN_FALSE {
            return Err(CoreError::backend(
                "CFStringGetCString",
                "failed to copy IOPS power source string into UTF-8 buffer",
            ));
        }

        // SAFETY: `CFStringGetCString` guarantees a NUL-terminated C string within `buffer` when returning non-zero.
        let source_str = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_str()
            .map_err(|err| {
                CoreError::backend("IOPSGetProvidingPowerSourceType", err.to_string())
            })?;

        Ok(match source_str {
            IOPS_AC_POWER_KEY => PowerSource::Ac,
            IOPS_BATTERY_POWER_KEY => PowerSource::Battery,
            IOPS_UPS_POWER_KEY => PowerSource::Ups,
            _ => PowerSource::Unknown,
        })
    }

    /// Queries CoreGraphics online displays and returns `true` when at least one non-builtin display is active.
    pub(super) fn probe_external_display_connected() -> Result<bool, CoreError> {
        let mut display_count: u32 = 0;
        // SAFETY: Passing `max_displays = 0` and a null output pointer queries the online display count per `CGDirectDisplay.h`.
        let count_status = unsafe {
            CGGetOnlineDisplayList(
                CG_QUERY_DISPLAY_COUNT_MAX,
                ptr::null_mut(),
                &mut display_count,
            )
        };
        if count_status != MACOS_SUCCESS {
            return Err(CoreError::backend(
                "CGGetOnlineDisplayList",
                format!("CoreGraphics returned error code {count_status}"),
            ));
        }
        if display_count == 0 {
            return Ok(false);
        }

        let requested_slots = display_count.saturating_add(DISPLAY_HOTPLUG_HEADROOM);
        let capacity = usize::try_from(requested_slots).map_err(|_| {
            CoreError::backend("CGGetOnlineDisplayList", "display count exceeds usize")
        })?;
        let mut displays = vec![0u32; capacity];
        let mut fetched_count: u32 = 0;
        // SAFETY: `displays` has length `requested_slots`, matching `max_displays`, and `fetched_count` is valid stack storage.
        let list_status = unsafe {
            CGGetOnlineDisplayList(requested_slots, displays.as_mut_ptr(), &mut fetched_count)
        };
        if list_status != MACOS_SUCCESS {
            return Err(CoreError::backend(
                "CGGetOnlineDisplayList",
                format!("CoreGraphics returned error code {list_status}"),
            ));
        }

        let count_to_inspect = usize::try_from(fetched_count)
            .unwrap_or(displays.len())
            .min(displays.len());

        // Virtual/AirPlay displays also report `CGDisplayIsBuiltin == 0`; v1 treats any non-builtin online display as external.
        let has_external = displays[..count_to_inspect].iter().any(|&display_id| {
            // SAFETY: `display_id` was returned by `CGGetOnlineDisplayList`.
            unsafe { CGDisplayIsBuiltin(display_id) == CG_DISPLAY_IS_EXTERNAL }
        });

        Ok(has_external)
    }
}
