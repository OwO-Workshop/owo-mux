//! Apple Silicon thread Quality-of-Service (QoS) helpers backed by macOS `pthread_set_qos_class_self_np`.
//!
//! Routes active interactive PTY/VT workers to Performance cores (`QOS_CLASS_USER_INITIATED`)
//! and background readers, socket listeners, stderr drains, and telemetry/power/ticket probes
//! to Efficiency cores (`QOS_CLASS_UTILITY`).

use std::marker::PhantomData;

use code_buddy_core::CoreError;

/// Apple Silicon thread Quality-of-Service tier for Code Buddy worker threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadQosClass {
    /// Interactive user-initiated work prioritized onto Apple Silicon Performance cores (`QOS_CLASS_USER_INITIATED`).
    UserInitiated,
    /// Energy-efficient background work scheduled onto Apple Silicon Efficiency cores (`QOS_CLASS_UTILITY`).
    Utility,
}

impl ThreadQosClass {
    /// Returns `UserInitiated` (P-core) when `is_active` is `true`, otherwise `Utility` (E-core).
    pub const fn for_active(is_active: bool) -> Self {
        if is_active {
            Self::UserInitiated
        } else {
            Self::Utility
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::{c_int, c_uint};

    use code_buddy_core::CoreError;

    use super::ThreadQosClass;

    /// `QOS_CLASS_USER_INTERACTIVE` from macOS `<sys/qos.h>`.
    pub(super) const QOS_CLASS_USER_INTERACTIVE: c_uint = 0x21;
    /// `QOS_CLASS_USER_INITIATED` from macOS `<sys/qos.h>`.
    pub(super) const QOS_CLASS_USER_INITIATED: c_uint = 0x19;
    /// `QOS_CLASS_DEFAULT` from macOS `<sys/qos.h>`.
    pub(super) const QOS_CLASS_DEFAULT: c_uint = 0x15;
    /// `QOS_CLASS_UTILITY` from macOS `<sys/qos.h>`.
    pub(super) const QOS_CLASS_UTILITY: c_uint = 0x11;
    /// `QOS_CLASS_BACKGROUND` from macOS `<sys/qos.h>`.
    pub(super) const QOS_CLASS_BACKGROUND: c_uint = 0x09;
    /// Default zero relative priority offset within a QoS band (`<pthread/qos.h>`).
    const QOS_RELATIVE_PRIORITY_ZERO: c_int = 0;
    /// POSIX `pthread_*` return code indicating success (`0`).
    const POSIX_SUCCESS: c_int = 0;

    // SAFETY: Signatures match Apple's macOS SDK headers `<pthread/qos.h>` and `<sys/qos.h>`.
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: c_uint, relative_priority: c_int) -> c_int;
        fn qos_class_self() -> c_uint;
    }

    /// Converts a typed `ThreadQosClass` into its raw macOS `qos_class_t` integer constant.
    pub(super) const fn to_raw_qos(qos: ThreadQosClass) -> c_uint {
        match qos {
            ThreadQosClass::UserInitiated => QOS_CLASS_USER_INITIATED,
            ThreadQosClass::Utility => QOS_CLASS_UTILITY,
        }
    }

    /// Maps a raw macOS `qos_class_t` back into a `ThreadQosClass` when it matches a managed tier.
    pub(super) const fn from_raw_qos(raw: c_uint) -> Option<ThreadQosClass> {
        match raw {
            QOS_CLASS_USER_INITIATED => Some(ThreadQosClass::UserInitiated),
            QOS_CLASS_UTILITY => Some(ThreadQosClass::Utility),
            _ => None,
        }
    }

    /// Returns `true` when `raw` is a valid macOS QoS class that can be restored via `pthread_set_qos_class_self_np`.
    pub(super) const fn is_restorable_qos(raw: c_uint) -> bool {
        matches!(
            raw,
            QOS_CLASS_USER_INTERACTIVE
                | QOS_CLASS_USER_INITIATED
                | QOS_CLASS_DEFAULT
                | QOS_CLASS_UTILITY
                | QOS_CLASS_BACKGROUND
        )
    }

    /// Applies `raw` QoS class to the calling thread via `pthread_set_qos_class_self_np`.
    pub(super) fn set_raw_qos(raw: c_uint) -> Result<(), CoreError> {
        // SAFETY: `pthread_set_qos_class_self_np` operates only on the calling thread and validates arguments, returning an errno code on failure.
        let status = unsafe { pthread_set_qos_class_self_np(raw, QOS_RELATIVE_PRIORITY_ZERO) };
        if status == POSIX_SUCCESS {
            Ok(())
        } else {
            Err(CoreError::backend(
                "pthread_set_qos_class_self_np",
                format!("failed to set thread QoS class 0x{raw:02x} (errno {status})"),
            ))
        }
    }

    /// Queries the calling thread's current raw macOS `qos_class_t`.
    pub(super) fn current_raw_qos() -> c_uint {
        // SAFETY: `qos_class_self` takes no arguments and reads the calling thread's requested QoS class.
        unsafe { qos_class_self() }
    }
}

/// Sets the calling thread's macOS QoS class (`QOS_CLASS_USER_INITIATED` or `QOS_CLASS_UTILITY`).
///
/// No-op returning `Ok(())` on non-macOS platforms.
pub fn set_current_thread_qos(qos: ThreadQosClass) -> Result<(), CoreError> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::set_raw_qos(macos_ffi::to_raw_qos(qos))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = qos;
        Ok(())
    }
}

/// Applies `qos` to the calling thread, logging any unexpected OS failure to stderr (`RULE-025`).
pub fn apply_thread_qos(qos: ThreadQosClass) {
    if let Err(err) = set_current_thread_qos(qos) {
        eprintln!("code-buddy failed to apply thread QoS ({qos:?}): {err}");
    }
}

/// Re-applies the calling thread's P/E-core QoS class only when `desired_active` differs from `current_active`.
pub fn sync_thread_qos_for_active(desired_active: bool, current_active: &mut bool) {
    if desired_active != *current_active {
        *current_active = desired_active;
        apply_thread_qos(ThreadQosClass::for_active(desired_active));
    }
}

/// Returns the calling thread's mapped `ThreadQosClass` on macOS, or `None` for other QoS classes / platforms.
pub fn current_thread_qos() -> Option<ThreadQosClass> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::from_raw_qos(macos_ffi::current_raw_qos())
    }

    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// RAII guard temporarily applying a `ThreadQosClass` on the current thread and restoring its prior QoS on drop.
///
/// Intentionally `!Send + !Sync` so the drop restoration always executes on the thread that acquired the guard.
pub struct ScopedThreadQos {
    /// Raw prior macOS QoS class to restore on drop, or `None` when unchanged or non-restorable.
    #[cfg(target_os = "macos")]
    previous_raw: Option<u32>,
    /// Opts out of `Send` and `Sync` because QoS restoration is strictly thread-affine.
    _not_send_sync: PhantomData<*const ()>,
}

impl ScopedThreadQos {
    /// Applies `qos` for the lifetime of this guard, remembering the thread's prior QoS class for restoration.
    pub fn new(qos: ThreadQosClass) -> Self {
        #[cfg(target_os = "macos")]
        {
            let previous = macos_ffi::current_raw_qos();
            let target = macos_ffi::to_raw_qos(qos);
            if previous == target {
                return Self {
                    previous_raw: None,
                    _not_send_sync: PhantomData,
                };
            }
            if let Err(err) = macos_ffi::set_raw_qos(target) {
                eprintln!("code-buddy failed to set scoped thread QoS ({qos:?}): {err}");
                return Self {
                    previous_raw: None,
                    _not_send_sync: PhantomData,
                };
            }
            let previous_raw = macos_ffi::is_restorable_qos(previous).then_some(previous);
            Self {
                previous_raw,
                _not_send_sync: PhantomData,
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = qos;
            Self {
                _not_send_sync: PhantomData,
            }
        }
    }
}

impl Drop for ScopedThreadQos {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(previous) = self.previous_raw
            && let Err(err) = macos_ffi::set_raw_qos(previous)
        {
            eprintln!("code-buddy failed to restore scoped thread QoS (0x{previous:02x}): {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use code_buddy_core::CoreError;

    use super::{ScopedThreadQos, ThreadQosClass, current_thread_qos, set_current_thread_qos};

    #[cfg(target_os = "macos")]
    #[test]
    fn set_current_thread_qos_and_scoped_guard_round_trip_on_macos() -> Result<(), CoreError> {
        let handle = thread::Builder::new()
            .name("code-buddy-qos-test".into())
            .spawn(|| -> Result<(), CoreError> {
                set_current_thread_qos(ThreadQosClass::Utility)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::Utility));

                set_current_thread_qos(ThreadQosClass::UserInitiated)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInitiated));

                {
                    let _scoped = ScopedThreadQos::new(ThreadQosClass::Utility);
                    assert_eq!(current_thread_qos(), Some(ThreadQosClass::Utility));
                }
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInitiated));
                Ok(())
            })
            .map_err(|err| CoreError::backend("spawn qos test thread", err.to_string()))?;

        handle
            .join()
            .map_err(|_| CoreError::backend("join qos test thread", "thread panicked"))??;
        Ok(())
    }
}
