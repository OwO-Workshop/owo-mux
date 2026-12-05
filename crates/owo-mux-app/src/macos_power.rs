use std::collections::HashMap;

use owo_mux_core::{CoreError, PowerAssertion, PowerAssertionHandle, PowerEnvironment};

use crate::wakeup::WakeupSignal;

/// Darwin notification name posted by macOS `powerd` whenever AC/battery power source state changes (`PROG-051`).
#[cfg(target_os = "macos")]
const POWER_SOURCES_DARWIN_NOTIFICATION: &str = "com.apple.system.powersources.source";

/// `NOTIFY_STATUS_OK` (`0`) returned by macOS `<notify.h>` registration and cancellation calls (`PROG-051`).
#[cfg(target_os = "macos")]
const NOTIFY_STATUS_OK: u32 = 0;

/// `kCGDisplayBeginConfigurationFlag` (`1 << 0`) from `CoreGraphics/CGDisplayConfiguration.h`, skipped so probes run after reconfiguration completes (`PROG-051`).
#[cfg(target_os = "macos")]
const CG_DISPLAY_BEGIN_CONFIGURATION_FLAG: u32 = 1 << 0;

/// `QOS_CLASS_UTILITY` identifier (`0x11`) passed to `dispatch_get_global_queue` so power notifications run on Efficiency cores (`PROG-051`).
#[cfg(target_os = "macos")]
const DISPATCH_QOS_CLASS_UTILITY: isize = 0x11;

/// Reserved flags value (`0`) required by `dispatch_get_global_queue` (`PROG-051`).
#[cfg(target_os = "macos")]
const DISPATCH_GLOBAL_QUEUE_FLAGS_ZERO: usize = 0;

/// Apple Block ABI `BLOCK_IS_GLOBAL` flag (`1 << 28`) marking an immutable static global block with no captures (`PROG-051`).
#[cfg(target_os = "macos")]
const BLOCK_IS_GLOBAL: std::ffi::c_int = 1 << 28;

/// Maximum UTF-8 byte length for the IOKit `IOPMAssertionCreateWithDescription` `Name` parameter
/// (leaves room for a NUL terminator inside `pmset`'s 128-byte display buffer without splitting UTF-8).
#[cfg(target_os = "macos")]
const MAX_IOPM_ASSERTION_NAME_BYTES: usize = 127;

/// `kIOPMAssertPreventUserIdleSystemSleep` constant value from `IOKit/pwr_mgt/IOPMLib.h`.
#[cfg(target_os = "macos")]
const IOPM_ASSERT_PREVENT_USER_IDLE_SYSTEM_SLEEP: &str = "PreventUserIdleSystemSleep";

/// `kIOPMAssertionTypePreventSystemSleep` (what `caffeinate -s` takes): macOS honors it on AC only,
/// where it also holds a closed lid; battery lid-close is handled by `lid_sleep` (`#351`).
#[cfg(target_os = "macos")]
const IOPM_ASSERT_PREVENT_SYSTEM_SLEEP: &str = "PreventSystemSleep";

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
/// Acquires `kIOPMAssertPreventUserIdleSystemSleep` plus a paired `PreventSystemSleep` (AC lid-close)
/// via `IOPMAssertionCreateWithDescription`, releases both cleanly via `IOPMAssertionRelease`
/// (including on `Drop`), and probes live
/// AC/battery power and external display status without spawning subprocesses or requesting root.
#[derive(Debug, Default)]
pub struct MacOsPowerAssertion {
    /// Idle-sleep handle → paired `PreventSystemSleep` id (`None` if that one failed to create).
    active_handles: HashMap<PowerAssertionHandle, Option<u32>>,
}

impl MacOsPowerAssertion {
    /// Creates a new macOS IOKit power assertion adapter with no active assertions.
    pub fn new() -> Self {
        Self {
            active_handles: HashMap::new(),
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
            let raw_id =
                macos_ffi::create_assertion(IOPM_ASSERT_PREVENT_USER_IDLE_SYSTEM_SLEEP, trimmed)?;
            // Idle-sleep prevention still works without the AC lid-close pair, so degrade instead of failing.
            let system_sleep_id =
                match macos_ffi::create_assertion(IOPM_ASSERT_PREVENT_SYSTEM_SLEEP, trimmed) {
                    Ok(id) => Some(id),
                    Err(err) => {
                        eprintln!("owo-mux failed to take PreventSystemSleep assertion: {err}");
                        None
                    }
                };
            let handle = PowerAssertionHandle::new(raw_id);
            self.active_handles.insert(handle, system_sleep_id);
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
        let Some(&system_sleep_id) = self.active_handles.get(&handle) else {
            return Err(CoreError::backend(
                "release_assertion",
                format!("unknown power assertion handle {}", handle.raw()),
            ));
        };

        #[cfg(target_os = "macos")]
        {
            if let Some(id) = system_sleep_id {
                macos_ffi::release_assertion(id)?;
                // Keep the idle handle tracked (pair cleared) so a failed idle release can be retried.
                self.active_handles.insert(handle, None);
            }
            macos_ffi::release_assertion(handle.raw())?;
            self.active_handles.remove(&handle);
            Ok(())
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = system_sleep_id;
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

/// RAII observer subscribing to macOS power-source Darwin notifications (`QOS_CLASS_UTILITY`)
/// and CoreGraphics display reconfiguration callbacks, coalescing events into `WakeupSignal`.
///
/// Unregisters both OS callbacks cleanly on `Drop`. Late OS callbacks look up a numeric observer ID
/// in a synchronized static registry and never dereference observer heap memory.
#[derive(Debug)]
pub struct MacOsPowerEnvironmentObserver {
    #[cfg(target_os = "macos")]
    observer_id: usize,
    #[cfg(target_os = "macos")]
    notify_token: Option<std::ffi::c_int>,
    #[cfg(target_os = "macos")]
    display_callback_registered: bool,
}

impl MacOsPowerEnvironmentObserver {
    /// Registers macOS power-source and display-reconfiguration callbacks delivering to `wakeup`.
    ///
    /// Returns `Err` (rolling back any partial registration) if either OS registration fails so
    /// callers can log and fall back to slow polling cleanly (`RULE-025`, `PROG-064`).
    pub fn register(wakeup: WakeupSignal) -> Result<Self, CoreError> {
        #[cfg(target_os = "macos")]
        {
            macos_ffi::register_power_environment_observer(
                POWER_SOURCES_DARWIN_NOTIFICATION,
                wakeup,
            )
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = wakeup;
            Err(CoreError::backend(
                "register_power_environment_observer",
                "MacOsPowerEnvironmentObserver is only supported on macOS",
            ))
        }
    }
}

impl Drop for MacOsPowerEnvironmentObserver {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            macos_ffi::unregister_power_environment_observer(
                self.observer_id,
                self.notify_token.take(),
                std::mem::replace(&mut self.display_callback_registered, false),
            );
        }
    }
}

impl Drop for MacOsPowerAssertion {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let ids = self
                .active_handles
                .drain()
                .flat_map(|(handle, system_sleep_id)| [Some(handle.raw()), system_sleep_id])
                .flatten();
            for id in ids {
                if let Err(err) = macos_ffi::release_assertion(id) {
                    eprintln!("owo-mux failed to release macOS IOPMAssertion {id} on drop: {err}");
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::collections::HashMap;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::mem::size_of;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    use owo_mux_core::{CoreError, PowerSource};

    use crate::wakeup::WakeupSignal;

    use super::{
        BLOCK_IS_GLOBAL, CF_BOOLEAN_FALSE, CF_STRING_ENCODING_UTF8,
        CG_DISPLAY_BEGIN_CONFIGURATION_FLAG, CG_DISPLAY_IS_EXTERNAL, CG_QUERY_DISPLAY_COUNT_MAX,
        DISPATCH_GLOBAL_QUEUE_FLAGS_ZERO, DISPATCH_QOS_CLASS_UTILITY, DISPLAY_HOTPLUG_HEADROOM,
        IO_RETURN_NOT_FOUND, IOPM_NO_TIMEOUT_SECONDS, IOPS_AC_POWER_KEY, IOPS_BATTERY_POWER_KEY,
        IOPS_UPS_POWER_KEY, MACOS_SUCCESS, MAX_IOPM_ASSERTION_NAME_BYTES,
        MacOsPowerEnvironmentObserver, NOTIFY_STATUS_OK, POWER_SOURCE_CSTRING_BUF_LEN,
    };

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CGDisplayReconfigurationCallBack = extern "C" fn(u32, u32, *mut c_void);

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

        fn CGDisplayRegisterReconfigurationCallback(
            callback: CGDisplayReconfigurationCallBack,
            user_info: *mut c_void,
        ) -> i32;

        fn CGDisplayRemoveReconfigurationCallback(
            callback: CGDisplayReconfigurationCallBack,
            user_info: *mut c_void,
        ) -> i32;
    }

    unsafe extern "C" {
        /// Apple runtime global-block `isa` pointer from `libSystem` (`<Block.h>`).
        static _NSConcreteGlobalBlock: c_void;

        /// Returns a global concurrent `libdispatch` queue for the requested QoS class (`<dispatch/queue.h>`).
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;

        /// Registers a Darwin notification callback block delivered on `queue` (`<notify.h>`).
        fn notify_register_dispatch(
            name: *const c_char,
            out_token: *mut c_int,
            queue: *mut c_void,
            handler: *const c_void,
        ) -> u32;

        /// Cancels a previously registered Darwin notification token (`<notify.h>`).
        fn notify_cancel(token: c_int) -> u32;

        /// Posts a Darwin notification by name for unit-testing live dispatch delivery (`<notify.h>`).
        #[cfg(test)]
        fn notify_post(name: *const c_char) -> u32;
    }

    /// Apple Block ABI descriptor for a capture-free global block (`Block_ABI.txt`).
    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
    }

    /// Apple Block ABI layout for a capture-free `_NSConcreteGlobalBlock` (`void (^)(int token)`).
    #[repr(C)]
    struct NotifyGlobalBlock {
        isa: *const c_void,
        flags: c_int,
        reserved: c_int,
        invoke: extern "C" fn(*mut c_void, c_int),
        descriptor: *const BlockDescriptor,
    }

    /// Safety: `NotifyGlobalBlock` is immutable POD referencing static symbols and function pointers only.
    unsafe impl Sync for NotifyGlobalBlock {}

    /// Safety: `NotifyGlobalBlock` contains only `'static` symbol/function pointers and can be shared across threads.
    unsafe impl Send for NotifyGlobalBlock {}

    static NOTIFY_BLOCK_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: size_of::<NotifyGlobalBlock>(),
    };

    static POWER_NOTIFY_BLOCK: OnceLock<NotifyGlobalBlock> = OnceLock::new();

    /// Synchronized registry mapping active numeric observer IDs and Darwin notify tokens to `WakeupSignal`s.
    struct PowerObserverRegistry {
        next_id: usize,
        signals_by_id: HashMap<usize, WakeupSignal>,
        id_by_notify_token: HashMap<c_int, usize>,
    }

    impl PowerObserverRegistry {
        fn new() -> Self {
            Self {
                next_id: 1,
                signals_by_id: HashMap::new(),
                id_by_notify_token: HashMap::new(),
            }
        }

        fn allocate_id(&mut self) -> usize {
            loop {
                let candidate = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                if candidate != 0 && !self.signals_by_id.contains_key(&candidate) {
                    return candidate;
                }
            }
        }
    }

    static POWER_OBSERVER_REGISTRY: OnceLock<Mutex<PowerObserverRegistry>> = OnceLock::new();

    /// Acquires the global power-observer registry lock, recovering cleanly if a prior holder panicked (`RULE-025`).
    fn lock_registry() -> MutexGuard<'static, PowerObserverRegistry> {
        let mutex =
            POWER_OBSERVER_REGISTRY.get_or_init(|| Mutex::new(PowerObserverRegistry::new()));
        match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Returns the permanent `'static` pointer to the capture-free global block passed to `notify_register_dispatch`.
    fn power_notify_block_ptr() -> *const c_void {
        let block = POWER_NOTIFY_BLOCK.get_or_init(|| NotifyGlobalBlock {
            isa: ptr::addr_of!(_NSConcreteGlobalBlock),
            flags: BLOCK_IS_GLOBAL,
            reserved: 0,
            invoke: notify_dispatch_trampoline,
            descriptor: ptr::addr_of!(NOTIFY_BLOCK_DESCRIPTOR),
        });
        ptr::from_ref(block).cast::<c_void>()
    }

    /// Darwin `notify_handler_t` block invoke trampoline running on `QOS_CLASS_UTILITY`.
    ///
    /// Contains all panics before returning across the C ABI and looks up `token` in the static
    /// registry so late callbacks after `Drop` are guaranteed safe no-ops.
    extern "C" fn notify_dispatch_trampoline(_block: *mut c_void, token: c_int) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let signal = {
                let guard = lock_registry();
                guard
                    .id_by_notify_token
                    .get(&token)
                    .and_then(|id| guard.signals_by_id.get(id))
                    .cloned()
            };
            if let Some(wakeup) = signal {
                wakeup.signal();
            }
        }));
    }

    /// CoreGraphics display reconfiguration callback signaling `WakeupSignal` once reconfiguration finishes.
    ///
    /// Ignores `kCGDisplayBeginConfigurationFlag` pre-change callbacks, contains all panics before
    /// returning across the C ABI, and maps the opaque numeric `user_info` ID through the static registry.
    extern "C" fn display_reconfiguration_callback(
        _display: u32,
        flags: u32,
        user_info: *mut c_void,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if (flags & CG_DISPLAY_BEGIN_CONFIGURATION_FLAG) != 0 {
                return;
            }
            let observer_id = user_info as usize;
            let signal = {
                let guard = lock_registry();
                guard.signals_by_id.get(&observer_id).cloned()
            };
            if let Some(wakeup) = signal {
                wakeup.signal();
            }
        }));
    }

    /// Registers Darwin `notify_register_dispatch` on `QOS_CLASS_UTILITY` and `CGDisplayRegisterReconfigurationCallback`,
    /// rolling back cleanly if either OS registration fails (`PROG-064`, `RULE-025`).
    pub(super) fn register_power_environment_observer(
        notification_name: &str,
        wakeup: WakeupSignal,
    ) -> Result<MacOsPowerEnvironmentObserver, CoreError> {
        let c_name = CString::new(notification_name).map_err(|err| {
            CoreError::backend(
                "notify_register_dispatch",
                format!("invalid notification name `{notification_name}`: {err}"),
            )
        })?;

        let queue = unsafe {
            dispatch_get_global_queue(DISPATCH_QOS_CLASS_UTILITY, DISPATCH_GLOBAL_QUEUE_FLAGS_ZERO)
        };
        if queue.is_null() {
            return Err(CoreError::backend(
                "dispatch_get_global_queue",
                "libdispatch returned null QOS_CLASS_UTILITY global queue",
            ));
        }

        let observer_id = {
            let mut guard = lock_registry();
            let id = guard.allocate_id();
            guard.signals_by_id.insert(id, wakeup);
            id
        };

        let mut token: c_int = 0;
        let notify_status = unsafe {
            notify_register_dispatch(c_name.as_ptr(), &mut token, queue, power_notify_block_ptr())
        };
        if notify_status != NOTIFY_STATUS_OK {
            let mut guard = lock_registry();
            guard.signals_by_id.remove(&observer_id);
            return Err(CoreError::backend(
                "notify_register_dispatch",
                format!("notify_register_dispatch returned status {notify_status}"),
            ));
        }

        {
            let mut guard = lock_registry();
            guard.id_by_notify_token.insert(token, observer_id);
        }

        let display_status = unsafe {
            CGDisplayRegisterReconfigurationCallback(
                display_reconfiguration_callback,
                observer_id as *mut c_void,
            )
        };
        if display_status != MACOS_SUCCESS {
            {
                let mut guard = lock_registry();
                guard.id_by_notify_token.remove(&token);
                guard.signals_by_id.remove(&observer_id);
            }
            let cancel_status = unsafe { notify_cancel(token) };
            if cancel_status != NOTIFY_STATUS_OK {
                eprintln!(
                    "owo-mux failed to cancel Darwin notify token {token} during rollback (status {cancel_status})"
                );
            }
            return Err(CoreError::backend(
                "CGDisplayRegisterReconfigurationCallback",
                format!("CoreGraphics returned error code {display_status}"),
            ));
        }

        Ok(MacOsPowerEnvironmentObserver {
            observer_id,
            notify_token: Some(token),
            display_callback_registered: true,
        })
    }

    /// Removes `observer_id` from the static registry and unregisters its Darwin notify token and CoreGraphics display callback.
    pub(super) fn unregister_power_environment_observer(
        observer_id: usize,
        notify_token: Option<c_int>,
        display_callback_registered: bool,
    ) {
        {
            let mut guard = lock_registry();
            guard.signals_by_id.remove(&observer_id);
            if let Some(token) = notify_token {
                guard.id_by_notify_token.remove(&token);
            }
        }
        if let Some(token) = notify_token {
            let status = unsafe { notify_cancel(token) };
            if status != NOTIFY_STATUS_OK {
                eprintln!(
                    "owo-mux failed to cancel macOS power notification token {token} on drop (status {status})"
                );
            }
        }
        if display_callback_registered {
            let status = unsafe {
                CGDisplayRemoveReconfigurationCallback(
                    display_reconfiguration_callback,
                    observer_id as *mut c_void,
                )
            };
            if status != MACOS_SUCCESS {
                eprintln!(
                    "owo-mux failed to remove macOS display reconfiguration callback on drop (status {status})"
                );
            }
        }
    }

    #[cfg(test)]
    pub(super) fn post_test_notification(notification_name: &str) -> Result<(), CoreError> {
        let c_name = CString::new(notification_name).map_err(|err| {
            CoreError::backend(
                "notify_post",
                format!("invalid test notification name: {err}"),
            )
        })?;
        let status = unsafe { notify_post(c_name.as_ptr()) };
        if status != NOTIFY_STATUS_OK {
            return Err(CoreError::backend(
                "notify_post",
                format!("notify_post returned status {status}"),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn simulate_display_reconfiguration(observer_id: usize, flags: u32) {
        display_reconfiguration_callback(0, flags, observer_id as *mut c_void);
    }

    #[cfg(test)]
    pub(super) fn is_observer_registered(observer_id: usize) -> bool {
        let guard = lock_registry();
        guard.signals_by_id.contains_key(&observer_id)
            || guard
                .id_by_notify_token
                .values()
                .any(|&id| id == observer_id)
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

    /// Acquires an unprivileged IOKit assertion of `assertion_type` and returns its numeric handle.
    pub(super) fn create_assertion(assertion_type: &str, reason: &str) -> Result<u32, CoreError> {
        let assertion_type =
            create_cf_string(assertion_type, "IOPMAssertionCreateWithDescription")?;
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use owo_mux_core::CoreError;

    use crate::wakeup::wakeup_channel;

    use super::{CG_DISPLAY_BEGIN_CONFIGURATION_FLAG, MacOsPowerEnvironmentObserver, macos_ffi};

    static TEST_NOTIFY_SEQ: AtomicU64 = AtomicU64::new(1);

    fn unique_test_notification_name() -> String {
        let seq = TEST_NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
        format!(
            "com.owo-mux.test.power-observer.{}.{seq}",
            std::process::id()
        )
    }

    #[test]
    fn power_environment_observer_delivers_darwin_notify_and_display_callbacks_and_cleans_up_on_drop()
    -> Result<(), CoreError> {
        let (signal, _receiver) = wakeup_channel();
        let name = unique_test_notification_name();
        let observer = macos_ffi::register_power_environment_observer(&name, signal.clone())?;
        let observer_id = observer.observer_id;
        assert!(!signal.is_pending());

        macos_ffi::post_test_notification(&name)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !signal.take_pending() {
            if Instant::now() >= deadline {
                return Err(CoreError::backend(
                    "power_observer_test",
                    "Darwin notify_post did not trigger WakeupSignal within 2s",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }

        macos_ffi::simulate_display_reconfiguration(
            observer_id,
            CG_DISPLAY_BEGIN_CONFIGURATION_FLAG,
        );
        assert!(
            !signal.is_pending(),
            "BeginConfiguration pre-change callback must not trigger premature probe"
        );

        macos_ffi::simulate_display_reconfiguration(observer_id, 1 << 4);
        assert!(
            signal.take_pending(),
            "post-change display reconfiguration callback must trigger WakeupSignal"
        );

        drop(observer);

        macos_ffi::post_test_notification(&name)?;
        macos_ffi::simulate_display_reconfiguration(observer_id, 1 << 4);
        thread::sleep(Duration::from_millis(30));
        assert!(
            !signal.is_pending(),
            "dropped observer must ignore late Darwin and display callbacks safely"
        );
        Ok(())
    }

    #[test]
    fn power_environment_observer_supports_repeated_register_and_drop_without_leaks()
    -> Result<(), CoreError> {
        let mut seen_ids = Vec::with_capacity(25);
        for _ in 0..25 {
            let (signal, _receiver) = wakeup_channel();
            let observer = MacOsPowerEnvironmentObserver::register(signal)?;
            let id = observer.observer_id;
            assert!(macos_ffi::is_observer_registered(id));
            drop(observer);
            assert!(!macos_ffi::is_observer_registered(id));
            seen_ids.push(id);
        }
        assert!(
            seen_ids
                .iter()
                .all(|&id| !macos_ffi::is_observer_registered(id))
        );

        let (signal, _receiver) = wakeup_channel();
        let invalid = macos_ffi::register_power_environment_observer("bad\0name", signal);
        assert!(invalid.is_err());
        Ok(())
    }
}
