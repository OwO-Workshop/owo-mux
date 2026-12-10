//! Apple Silicon thread and `libdispatch` Quality-of-Service (QoS) helpers.
//!
//! Routes active interactive PTY/tmux workers to Performance cores (`QOS_CLASS_USER_INTERACTIVE`),
//! background I/O, subprocesses, persistence, and telemetry probes to Efficiency cores
//! (`QOS_CLASS_UTILITY`), and lowest-priority stderr drains and teardown to `QOS_CLASS_BACKGROUND`.

use std::any::Any;
use std::future::Future;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use owo_mux_core::CoreError;

/// OS thread name assigned to fallback threads when `libdispatch` is unavailable (`PROG-051`).
const QOS_FALLBACK_THREAD_NAME: &str = "owo-mux-qos-fallback";

/// Apple Silicon thread and queue Quality-of-Service tier for OwO Mux workers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadQosClass {
    /// Latency-critical active PTY/tmux I/O prioritized onto Performance cores (`QOS_CLASS_USER_INTERACTIVE`).
    UserInteractive,
    /// Interactive user-initiated work prioritized onto Performance cores (`QOS_CLASS_USER_INITIATED`).
    UserInitiated,
    /// Energy-efficient background I/O and subprocesses scheduled onto Efficiency cores (`QOS_CLASS_UTILITY`).
    Utility,
    /// Lowest-priority maintenance, stderr drains, and teardown pinned to Efficiency cores (`QOS_CLASS_BACKGROUND`).
    Background,
}

impl ThreadQosClass {
    /// Returns `UserInteractive` (P-core) when `is_active` is `true`, otherwise `Utility` (E-core).
    pub const fn for_active(is_active: bool) -> Self {
        if is_active {
            Self::UserInteractive
        } else {
            Self::Utility
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::{c_int, c_uint, c_void};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};

    use owo_mux_core::CoreError;

    use super::{QosTaskState, ThreadQosClass, complete_qos_work, spawn_fallback_thread};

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
    /// Reserved flags argument required to be zero for `dispatch_get_global_queue` (`<dispatch/queue.h>`).
    const DISPATCH_GLOBAL_QUEUE_FLAGS_ZERO: usize = 0;

    /// C callback signature expected by `dispatch_async_f`.
    type DispatchFunction = extern "C" fn(*mut c_void);

    // SAFETY: Signatures match Apple's macOS SDK headers `<pthread/qos.h>`, `<sys/qos.h>`, and `<dispatch/queue.h>`.
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: c_uint, relative_priority: c_int) -> c_int;
        fn qos_class_self() -> c_uint;
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: DispatchFunction);
    }

    /// Converts a typed `ThreadQosClass` into its raw macOS `qos_class_t` integer constant.
    pub(super) const fn to_raw_qos(qos: ThreadQosClass) -> c_uint {
        match qos {
            ThreadQosClass::UserInteractive => QOS_CLASS_USER_INTERACTIVE,
            ThreadQosClass::UserInitiated => QOS_CLASS_USER_INITIATED,
            ThreadQosClass::Utility => QOS_CLASS_UTILITY,
            ThreadQosClass::Background => QOS_CLASS_BACKGROUND,
        }
    }

    /// Maps a raw macOS `qos_class_t` back into a `ThreadQosClass` when it matches a managed tier.
    pub(super) const fn from_raw_qos(raw: c_uint) -> Option<ThreadQosClass> {
        match raw {
            QOS_CLASS_USER_INTERACTIVE => Some(ThreadQosClass::UserInteractive),
            QOS_CLASS_USER_INITIATED => Some(ThreadQosClass::UserInitiated),
            QOS_CLASS_UTILITY => Some(ThreadQosClass::Utility),
            QOS_CLASS_BACKGROUND => Some(ThreadQosClass::Background),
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

    /// Heap payload transferred to `dispatch_async_f` and reclaimed exactly once inside `run_dispatch_work`.
    struct DispatchWork<F, T> {
        work: F,
        state: Arc<Mutex<QosTaskState<T>>>,
    }

    /// Monomorphized `dispatch_function_t` trampoline containing every panic (including waker and drop paths) before returning across the C ABI boundary.
    extern "C" fn run_dispatch_work<F, T>(context: *mut c_void)
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let _ = catch_unwind(AssertUnwindSafe(move || {
            // SAFETY: `context` was created with `Box::into_raw` for `DispatchWork<F, T>` in `dispatch_on_global_queue` and `dispatch_async_f` invokes this callback exactly once.
            let boxed = unsafe { Box::from_raw(context.cast::<DispatchWork<F, T>>()) };
            complete_qos_work(boxed.work, &boxed.state);
            drop(boxed.state);
        }));
    }

    /// Submits `work` onto macOS's global `libdispatch` concurrent queue for `qos`, falling back to a QoS-tagged thread if the queue handle is unexpectedly null.
    pub(super) fn dispatch_on_global_queue<F, T>(
        qos: ThreadQosClass,
        work: F,
        state: Arc<Mutex<QosTaskState<T>>>,
    ) where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let identifier = to_raw_qos(qos) as isize;
        // SAFETY: `dispatch_get_global_queue` accepts any valid `QOS_CLASS_*` identifier with flags `0`; we verify non-null before passing the `Box::into_raw` context to `dispatch_async_f`.
        unsafe {
            let queue = dispatch_get_global_queue(identifier, DISPATCH_GLOBAL_QUEUE_FLAGS_ZERO);
            if queue.is_null() {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "macos_qos", None, None, &format!("owo-mux dispatch_get_global_queue returned null for {qos:?}; falling back to thread"));
                spawn_fallback_thread(qos, work, state);
                return;
            }
            let context = Box::into_raw(Box::new(DispatchWork { work, state })).cast::<c_void>();
            dispatch_async_f(queue, context, run_dispatch_work::<F, T>);
        }
    }
}

/// Acquires `mutex`, recovering cleanly if a prior holder panicked (`RULE-025`, `RULE-027`).
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Completion state shared between a QoS-queued task closure and its awaiting `QosQueueTask<T>`.
enum QosTaskOutcome<T> {
    /// Closure has not finished yet.
    Pending,
    /// Closure completed and produced `T`.
    Ready(T),
    /// Closure panicked and its payload was captured across the worker/FFI boundary.
    Panicked(Box<dyn Any + Send>),
    /// Outcome was already consumed by `Future::poll`.
    Consumed,
}

/// Synchronized outcome and awaiting `Waker` backing `QosQueueTask<T>`.
struct QosTaskState<T> {
    outcome: QosTaskOutcome<T>,
    waker: Option<Waker>,
}

impl<T> QosTaskState<T> {
    fn new() -> Self {
        Self {
            outcome: QosTaskOutcome::Pending,
            waker: None,
        }
    }
}

/// Runs `work` inside `catch_unwind`, records its outcome in `state`, and wakes any awaiting task outside the lock.
fn complete_qos_work<F, T>(work: F, state: &Arc<Mutex<QosTaskState<T>>>)
where
    F: FnOnce() -> T,
{
    let outcome = match catch_unwind(AssertUnwindSafe(work)) {
        Ok(value) => QosTaskOutcome::Ready(value),
        Err(payload) => {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, "owo-mux QoS queue task panicked");
            QosTaskOutcome::Panicked(payload)
        }
    };
    let waker = {
        let mut guard = lock_unpoisoned(state);
        guard.outcome = outcome;
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Portable thread fallback executing `work` with `qos` applied, running inline if OS thread creation fails (`RULE-025`).
fn spawn_fallback_thread<F, T>(qos: ThreadQosClass, work: F, state: Arc<Mutex<QosTaskState<T>>>)
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let work_slot = Arc::new(Mutex::new(Some(work)));
    let thread_work = Arc::clone(&work_slot);
    let thread_state = Arc::clone(&state);
    if let Err(err) = thread::Builder::new()
        .name(QOS_FALLBACK_THREAD_NAME.into())
        .spawn(move || {
            apply_thread_qos(qos);
            if let Some(work_fn) = lock_unpoisoned(&thread_work).take() {
                complete_qos_work(work_fn, &thread_state);
            }
        })
    {
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, &format!("owo-mux failed to spawn QoS fallback thread ({qos:?}): {err}; running inline"));
        if let Some(work_fn) = lock_unpoisoned(&work_slot).take() {
            complete_qos_work(work_fn, &state);
        }
    }
}

/// Async completion handle returned by `spawn_on_qos_queue` and `spawn_future_on_qos_queue`.
///
/// Dropping a `QosQueueTask` detaches the queued work without cancelling it; call `.detach()`
/// explicitly for fire-and-forget background operations.
#[must_use = "await or call .detach() on QosQueueTask"]
pub struct QosQueueTask<T> {
    state: Arc<Mutex<QosTaskState<T>>>,
}

impl<T> QosQueueTask<T> {
    /// Explicitly detaches this task so it finishes in the background without awaiting its result.
    pub fn detach(self) {}
}

impl<T> Future for QosQueueTask<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = lock_unpoisoned(&self.state);
        match std::mem::replace(&mut guard.outcome, QosTaskOutcome::Consumed) {
            QosTaskOutcome::Pending => {
                guard.outcome = QosTaskOutcome::Pending;
                guard.waker = Some(cx.waker().clone());
                Poll::Pending
            }
            QosTaskOutcome::Ready(value) => Poll::Ready(value),
            QosTaskOutcome::Panicked(payload) => {
                drop(guard);
                resume_unwind(payload)
            }
            QosTaskOutcome::Consumed => {
                drop(guard);
                debug_assert!(false, "QosQueueTask polled after completion");
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, "owo-mux QosQueueTask polled after completion");
                Poll::Pending
            }
        }
    }
}

/// Minimal thread-parking `Wake` adapter backing `block_on_qos_future`.
struct ThreadParkWaker {
    thread: Thread,
}

impl Wake for ThreadParkWaker {
    fn wake(self: Arc<Self>) {
        self.thread.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.thread.unpark();
    }
}

/// Drives `future` to completion on the calling worker thread using `std::thread::park`.
fn block_on_qos_future<Fut: Future>(future: Fut) -> Fut::Output {
    let waker = Waker::from(Arc::new(ThreadParkWaker {
        thread: thread::current(),
    }));
    let mut context = Context::from_waker(&waker);
    let mut pinned = pin!(future);
    loop {
        match pinned.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

/// Dispatches `work` onto macOS's native global `libdispatch` concurrent queue for `qos`
/// (`QOS_CLASS_UTILITY`, `QOS_CLASS_BACKGROUND`, etc.) and returns an async completion handle.
///
/// Uses a portable QoS-tagged background thread on non-macOS platforms.
pub fn spawn_on_qos_queue<F, T>(qos: ThreadQosClass, work: F) -> QosQueueTask<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let state = Arc::new(Mutex::new(QosTaskState::new()));
    #[cfg(target_os = "macos")]
    {
        macos_ffi::dispatch_on_global_queue(qos, work, Arc::clone(&state));
    }
    #[cfg(not(target_os = "macos"))]
    {
        spawn_fallback_thread(qos, work, Arc::clone(&state));
    }
    QosQueueTask { state }
}

/// Runs `future` to completion on macOS's native global `libdispatch` concurrent queue for `qos`.
///
/// Parks a finite GCD worker thread for the lifetime of `future`; use only for short or blocking
/// trait futures (such as `TicketSource` CLI calls), never long-lived timers or nested GCD waits.
pub(crate) fn spawn_future_on_qos_queue<Fut, T>(qos: ThreadQosClass, future: Fut) -> QosQueueTask<T>
where
    Fut: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    spawn_on_qos_queue(qos, move || block_on_qos_future(future))
}

/// Sets the calling thread's macOS QoS class.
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
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, &format!("owo-mux failed to apply thread QoS ({qos:?}): {err}"));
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
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, &format!("owo-mux failed to set scoped thread QoS ({qos:?}): {err}"));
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
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "macos_qos", None, None, &format!("owo-mux failed to restore scoped thread QoS (0x{previous:02x}): {err}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::thread;
    use std::time::{Duration, Instant};

    use owo_mux_core::CoreError;

    use super::{
        ScopedThreadQos, ThreadQosClass, block_on_qos_future, current_thread_qos,
        set_current_thread_qos, spawn_future_on_qos_queue, spawn_on_qos_queue,
    };

    /// Test future that yields `Poll::Pending` once and wakes via a helper thread to exercise `ThreadParkWaker`.
    struct YieldOnceFuture {
        ready: Arc<AtomicBool>,
        waker_slot: Arc<Mutex<Option<Waker>>>,
        spawned: bool,
    }

    impl Future for YieldOnceFuture {
        type Output = Option<ThreadQosClass>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            if self.ready.load(Ordering::Acquire) {
                return Poll::Ready(current_thread_qos());
            }
            if let Ok(mut slot) = self.waker_slot.lock() {
                *slot = Some(cx.waker().clone());
            }
            if !self.spawned {
                self.spawned = true;
                let ready = Arc::clone(&self.ready);
                let waker_slot = Arc::clone(&self.waker_slot);
                let _ = thread::spawn(move || {
                    thread::sleep(Duration::from_millis(10));
                    ready.store(true, Ordering::Release);
                    if let Ok(mut slot) = waker_slot.lock()
                        && let Some(waker) = slot.take()
                    {
                        waker.wake();
                    }
                });
            }
            Poll::Pending
        }
    }

    #[test]
    fn for_active_maps_active_to_user_interactive_and_background_to_utility() {
        assert_eq!(
            ThreadQosClass::for_active(true),
            ThreadQosClass::UserInteractive
        );
        assert_eq!(ThreadQosClass::for_active(false), ThreadQosClass::Utility);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn set_current_thread_qos_and_scoped_guard_round_trip_on_macos() -> Result<(), CoreError> {
        let handle = thread::Builder::new()
            .name("owo-mux-qos-test".into())
            .spawn(|| -> Result<(), CoreError> {
                set_current_thread_qos(ThreadQosClass::Background)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::Background));

                set_current_thread_qos(ThreadQosClass::Utility)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::Utility));

                set_current_thread_qos(ThreadQosClass::UserInitiated)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInitiated));

                set_current_thread_qos(ThreadQosClass::UserInteractive)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInteractive));

                {
                    let _scoped = ScopedThreadQos::new(ThreadQosClass::Background);
                    assert_eq!(current_thread_qos(), Some(ThreadQosClass::Background));
                }
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInteractive));

                {
                    let _scoped = ScopedThreadQos::new(ThreadQosClass::Utility);
                    assert_eq!(current_thread_qos(), Some(ThreadQosClass::Utility));
                }
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInteractive));
                Ok(())
            })
            .map_err(|err| CoreError::backend("spawn qos test thread", err.to_string()))?;

        handle
            .join()
            .map_err(|_| CoreError::backend("join qos test thread", "thread panicked"))??;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn spawn_on_qos_queue_runs_with_requested_utility_and_background_qos_on_macos()
    -> Result<(), CoreError> {
        let handle = thread::Builder::new()
            .name("owo-mux-gcd-caller".into())
            .spawn(|| -> Result<(), CoreError> {
                set_current_thread_qos(ThreadQosClass::UserInteractive)?;
                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInteractive));

                let utility_qos = block_on_qos_future(spawn_on_qos_queue(
                    ThreadQosClass::Utility,
                    current_thread_qos,
                ));
                assert_eq!(utility_qos, Some(ThreadQosClass::Utility));

                let background_qos = block_on_qos_future(spawn_on_qos_queue(
                    ThreadQosClass::Background,
                    current_thread_qos,
                ));
                assert_eq!(background_qos, Some(ThreadQosClass::Background));

                let future_qos = block_on_qos_future(spawn_future_on_qos_queue(
                    ThreadQosClass::Utility,
                    YieldOnceFuture {
                        ready: Arc::new(AtomicBool::new(false)),
                        waker_slot: Arc::new(Mutex::new(None)),
                        spawned: false,
                    },
                ));
                assert_eq!(future_qos, Some(ThreadQosClass::Utility));

                assert_eq!(current_thread_qos(), Some(ThreadQosClass::UserInteractive));
                Ok(())
            })
            .map_err(|err| CoreError::backend("spawn gcd test thread", err.to_string()))?;

        handle
            .join()
            .map_err(|_| CoreError::backend("join gcd test thread", "thread panicked"))??;
        Ok(())
    }

    #[test]
    fn spawn_on_qos_queue_detached_completes_without_awaiting() -> Result<(), CoreError> {
        let completed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&completed);
        spawn_on_qos_queue(ThreadQosClass::Background, move || {
            flag.store(true, Ordering::Release);
        })
        .detach();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !completed.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return Err(CoreError::backend(
                    "detached qos task timeout",
                    "detached QoS task did not finish within 5s",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "intentionally triggers a panic to verify catch_unwind containment across FFI"
    )]
    fn spawn_on_qos_queue_contains_panics_across_ffi_for_awaited_and_detached_tasks()
    -> Result<(), CoreError> {
        let awaited = catch_unwind(AssertUnwindSafe(|| {
            block_on_qos_future(spawn_on_qos_queue(ThreadQosClass::Utility, || -> () {
                std::panic::panic_any("expected test panic on awaited task");
            }));
        }));
        assert!(awaited.is_err());

        let ran_detached = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_detached);
        spawn_on_qos_queue(ThreadQosClass::Background, move || {
            flag.store(true, Ordering::Release);
            std::panic::panic_any("expected test panic on detached task");
        })
        .detach();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !ran_detached.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return Err(CoreError::backend(
                    "detached panic qos task timeout",
                    "detached panicking QoS task did not run within 5s",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }

        let after_panic =
            block_on_qos_future(spawn_on_qos_queue(ThreadQosClass::Utility, || 42u32));
        assert_eq!(after_panic, 42);
        Ok(())
    }
}
