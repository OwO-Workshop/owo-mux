//! Always-on main-thread hang detector (`#400`).
//!
//! Two `CFRunLoopObserver`s stamp when the installing thread starts a stretch of work (a run-loop
//! pass, or the event dispatch AppKit does between run-loop exits) and clear the stamp only when
//! the run loop is about to sleep, after Core Animation's commit and the autorelease drain. A
//! watchdog thread parks while the thread sleeps; once one stretch runs past the threshold it
//! suspends the thread just long enough to walk its frame-pointer chain, then waits for the stretch
//! to end and reports wall time, the thread's CPU time over the observed window (on-CPU vs
//! off-CPU), and the stack. The watched thread pays one atomic store and one `unpark` per run-loop
//! activity; the watchdog wakes about every threshold while the thread is busy (a visible window
//! at 60-120 Hz) and stays parked otherwise.

use std::fmt;
use std::time::Duration;

/// Main-thread stretch length past which it counts as a hang.
pub const DEFAULT_HANG_THRESHOLD: Duration = Duration::from_millis(50);

/// One finished main-thread hang.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HangReport {
    /// Stretch length, from the run-loop activity that started it to the one that ended it.
    pub wall: Duration,
    /// Window from detection (threshold crossed) to the end of the stretch.
    pub observed: Duration,
    /// Target thread CPU time spent inside `observed`, or `None` when the kernel refused the read.
    pub cpu: Option<Duration>,
    /// Frames as `image+0xoffset` (or `symbol+0xoffset` when the image exports one), innermost first.
    pub stack: Vec<String>,
}

/// Classifies a hang window as on-CPU when `cpu` covers at least half of `observed`.
pub fn is_on_cpu(cpu: Duration, observed: Duration) -> bool {
    cpu.saturating_mul(2) >= observed && !observed.is_zero()
}

impl fmt::Display for HangReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (cpu, label) = match self.cpu {
            Some(cpu) if is_on_cpu(cpu, self.observed) => (cpu.as_millis().to_string(), "on-cpu"),
            Some(cpu) => (cpu.as_millis().to_string(), "off-cpu"),
            None => ("?".to_string(), "cpu unknown"),
        };
        write!(
            f,
            "owo-mux ui hang: wall={}ms cpu={cpu}ms of last {}ms ({label}) stack=[{}]",
            self.wall.as_millis(),
            self.observed.as_millis(),
            self.stack.join(" ")
        )
    }
}

/// Installs the detector on the calling thread's run loop and spawns its watchdog thread.
///
/// Both live for the rest of the process; call it once per thread. `on_hang` runs on the watchdog
/// thread once per hang, after the hung stretch ends.
pub fn install_on_current_thread<F>(threshold: Duration, on_hang: F) -> Result<(), String>
where
    F: Fn(HangReport) + Send + 'static,
{
    imp::install(threshold, Box::new(on_hang))
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod imp {
    use std::time::Duration;

    use super::HangReport;

    /// Stub for targets without the mach/CoreFoundation FFI below.
    pub(super) fn install(
        _threshold: Duration,
        _on_hang: Box<dyn Fn(HangReport) + Send>,
    ) -> Result<(), String> {
        Err("hang detector is only built for Apple Silicon macOS".into())
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod imp {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread::{self, Thread};
    use std::time::{Duration, Instant};

    use super::HangReport;

    /// `CFRunLoopActivity` bit set (`CFOptionFlags`).
    type CfRunLoopActivity = usize;
    /// `CFRunLoopObserverCallBack`.
    type CfRunLoopObserverCallback = extern "C" fn(*mut c_void, CfRunLoopActivity, *mut c_void);

    /// `kCFRunLoopEntry`.
    const ACTIVITY_ENTRY: CfRunLoopActivity = 1;
    /// `kCFRunLoopBeforeTimers`.
    const ACTIVITY_BEFORE_TIMERS: CfRunLoopActivity = 1 << 1;
    /// `kCFRunLoopBeforeSources`.
    const ACTIVITY_BEFORE_SOURCES: CfRunLoopActivity = 1 << 2;
    /// `kCFRunLoopBeforeWaiting`.
    const ACTIVITY_BEFORE_WAITING: CfRunLoopActivity = 1 << 5;
    /// `kCFRunLoopAfterWaiting`.
    const ACTIVITY_AFTER_WAITING: CfRunLoopActivity = 1 << 6;
    /// `kCFRunLoopExit`.
    const ACTIVITY_EXIT: CfRunLoopActivity = 1 << 7;
    /// Activities that start a stretch, observed before every other observer.
    const START_ACTIVITIES: CfRunLoopActivity =
        ACTIVITY_ENTRY | ACTIVITY_BEFORE_TIMERS | ACTIVITY_BEFORE_SOURCES | ACTIVITY_AFTER_WAITING;
    /// Activities observed after every other observer: `BeforeWaiting` ends the stretch, `Exit`
    /// starts a new one because AppKit dispatches the event it just dequeued outside the run loop.
    const END_ACTIVITIES: CfRunLoopActivity = ACTIVITY_BEFORE_WAITING | ACTIVITY_EXIT;

    /// `ARM_THREAD_STATE64` flavor (`<mach/arm/thread_status.h>`).
    const ARM_THREAD_STATE64: c_int = 6;
    /// `ARM_THREAD_STATE64_COUNT`: 33 `u64` registers plus `cpsr` and flags, in `u32` words.
    const ARM_THREAD_STATE64_COUNT: u32 = 68;
    /// Index of `__fp` (x29) in `arm_thread_state64_t` viewed as `u64`s.
    const STATE_FP: usize = 29;
    /// Index of `__lr` (x30).
    const STATE_LR: usize = 30;
    /// Index of `__pc`.
    const STATE_PC: usize = 32;
    /// `THREAD_BASIC_INFO` flavor (`<mach/thread_info.h>`).
    const THREAD_BASIC_INFO: c_int = 3;
    /// `THREAD_BASIC_INFO_COUNT` in `i32` words.
    const THREAD_BASIC_INFO_COUNT: u32 = 10;
    /// `KERN_SUCCESS`.
    const KERN_SUCCESS: c_int = 0;
    /// Keeps the 47-bit user address and drops pointer-authentication bits that arm64e system
    /// code signs into saved return addresses.
    const PAC_STRIP_MASK: u64 = 0x0000_7FFF_FFFF_FFFF;
    /// Most frames captured per hang; the walk runs while the target thread is suspended.
    const MAX_STACK_FRAMES: usize = 64;
    /// Poll interval while waiting for a detected hang to end.
    const HANG_END_POLL: Duration = Duration::from_millis(5);
    /// `OS_SIGNPOST_EVENT`.
    const SIGNPOST_EVENT: u8 = 0;

    /// `CFRunLoopObserverContext`.
    #[repr(C)]
    struct CfRunLoopObserverContext {
        /// Must be `0`.
        version: isize,
        /// Passed back to the callback.
        info: *mut c_void,
        /// Optional retain callback for `info`; null.
        retain: *const c_void,
        /// Optional release callback for `info`; null.
        release: *const c_void,
        /// Optional description callback; null.
        copy_description: *const c_void,
    }

    /// `Dl_info` (`<dlfcn.h>`).
    #[repr(C)]
    struct DlInfo {
        /// Path of the image holding the address.
        fname: *const c_char,
        /// Load address of that image.
        fbase: *mut c_void,
        /// Nearest exported symbol, or null.
        sname: *const c_char,
        /// Address of `sname`.
        saddr: *mut c_void,
    }

    // SAFETY: Signatures match `<CoreFoundation/CFRunLoop.h>`, `<mach/*.h>`, `<pthread.h>`,
    // `<dlfcn.h>`, and `<os/signpost.h>` in the macOS SDK.
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopCommonModes: *const c_void;
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopObserverCreate(
            allocator: *const c_void,
            activities: CfRunLoopActivity,
            repeats: u8,
            order: isize,
            callout: CfRunLoopObserverCallback,
            context: *mut CfRunLoopObserverContext,
        ) -> *mut c_void;
        fn CFRunLoopAddObserver(run_loop: *mut c_void, observer: *mut c_void, mode: *const c_void);
    }

    unsafe extern "C" {
        static __dso_handle: u8;
        fn mach_thread_self() -> u32;
        fn thread_suspend(thread: u32) -> c_int;
        fn thread_resume(thread: u32) -> c_int;
        fn thread_get_state(thread: u32, flavor: c_int, state: *mut u32, count: *mut u32) -> c_int;
        fn thread_info(thread: u32, flavor: c_int, info: *mut i32, count: *mut u32) -> c_int;
        fn pthread_self() -> *mut c_void;
        fn pthread_get_stackaddr_np(thread: *mut c_void) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: *mut c_void) -> usize;
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
        fn os_log_create(subsystem: *const c_char, category: *const c_char) -> *mut c_void;
        fn os_signpost_enabled(log: *mut c_void) -> bool;
        fn os_signpost_id_generate(log: *mut c_void) -> u64;
        fn _os_signpost_emit_with_name_impl(
            dso: *const c_void,
            log: *mut c_void,
            kind: u8,
            id: u64,
            name: *const c_char,
            format: *const c_char,
            buf: *mut u8,
            size: u32,
        );
    }

    /// Signpost name, placed where the `os_signpost` C macros put their string literals.
    #[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
    static SIGNPOST_NAME: [u8; 8] = *b"ui-hang\0";
    /// Empty signpost format string, in the same section.
    #[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
    static SIGNPOST_FORMAT: [u8; 1] = *b"\0";

    /// State shared by the run-loop observers and the watchdog thread.
    struct Shared {
        /// Origin of `busy_since_ns`.
        epoch: Instant,
        /// Nanoseconds since `epoch` when the current stretch began; `0` while the run loop sleeps.
        busy_since_ns: AtomicU64,
        /// Watchdog handle, unparked whenever a stretch starts.
        watchdog: Thread,
    }

    impl Shared {
        /// Nanoseconds since `epoch`, never `0` so it cannot collide with the idle marker.
        fn now_ns(&self) -> u64 {
            u64::try_from(self.epoch.elapsed().as_nanos())
                .unwrap_or(u64::MAX)
                .max(1)
        }
    }

    /// The watched thread.
    #[derive(Clone, Copy)]
    struct Target {
        /// Mach port for suspend, register and CPU-time reads.
        port: u32,
        /// Lowest address of its stack.
        stack_lo: u64,
        /// One past the highest address of its stack.
        stack_hi: u64,
    }

    /// Observer callback: `BeforeWaiting` marks the thread idle, everything else starts a stretch.
    extern "C" fn observe(_observer: *mut c_void, activity: CfRunLoopActivity, info: *mut c_void) {
        // SAFETY: `info` is the `Arc<Shared>` leaked in `install`; it is never freed.
        let shared = unsafe { &*info.cast::<Shared>() };
        if activity == ACTIVITY_BEFORE_WAITING {
            shared.busy_since_ns.store(0, Ordering::SeqCst);
            return;
        }
        shared
            .busy_since_ns
            .store(shared.now_ns(), Ordering::SeqCst);
        shared.watchdog.unpark();
    }

    /// Adds one repeating observer for `activities` at `order` to the current run loop.
    fn add_observer(
        activities: CfRunLoopActivity,
        order: isize,
        info: *mut c_void,
    ) -> Result<(), String> {
        let mut context = CfRunLoopObserverContext {
            version: 0,
            info,
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        // SAFETY: CF copies `context`; `info` outlives the observer (see `install`).
        let observer = unsafe {
            CFRunLoopObserverCreate(
                std::ptr::null(),
                activities,
                1,
                order,
                observe,
                &raw mut context,
            )
        };
        if observer.is_null() {
            return Err("CFRunLoopObserverCreate returned null".into());
        }
        // SAFETY: `observer` is live; the run loop retains it for the rest of the thread's life.
        unsafe { CFRunLoopAddObserver(CFRunLoopGetCurrent(), observer, kCFRunLoopCommonModes) };
        Ok(())
    }

    /// See [`super::install_on_current_thread`].
    pub(super) fn install(
        threshold: Duration,
        on_hang: Box<dyn Fn(HangReport) + Send>,
    ) -> Result<(), String> {
        // SAFETY: plain libSystem queries about the calling thread.
        let target = unsafe {
            let me = pthread_self();
            let hi = pthread_get_stackaddr_np(me) as u64;
            let size = pthread_get_stacksize_np(me) as u64;
            Target {
                port: mach_thread_self(),
                stack_lo: hi.saturating_sub(size),
                stack_hi: hi,
            }
        };
        let (shared_tx, shared_rx) = std::sync::mpsc::channel::<Arc<Shared>>();
        let watchdog = thread::Builder::new()
            .name("owo-mux-hang-watchdog".into())
            .spawn(move || match shared_rx.recv() {
                Ok(shared) => watch(&shared, target, threshold, &*on_hang),
                Err(err) => eprintln!("owo-mux hang watchdog got no state: {err}"),
            })
            .map_err(|err| format!("spawn hang watchdog: {err}"))?;
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            busy_since_ns: AtomicU64::new(0),
            watchdog: watchdog.thread().clone(),
        });
        shared_tx
            .send(Arc::clone(&shared))
            .map_err(|err| format!("hand state to hang watchdog: {err}"))?;
        let info: *mut c_void = Arc::into_raw(shared).cast_mut().cast();
        add_observer(START_ACTIVITIES, isize::MIN, info)?;
        add_observer(END_ACTIVITIES, isize::MAX, info)
    }

    /// Watchdog loop: parks while idle, samples once per stretch that crosses `threshold`, reports
    /// when it ends. Returns when the target thread is gone.
    fn watch(shared: &Shared, target: Target, threshold: Duration, on_hang: &dyn Fn(HangReport)) {
        let threshold_ns = u64::try_from(threshold.as_nanos()).unwrap_or(u64::MAX);
        let signpost_log = SignpostLog::new();
        loop {
            let since = shared.busy_since_ns.load(Ordering::SeqCst);
            if since == 0 {
                thread::park();
                continue;
            }
            let elapsed = shared.now_ns().saturating_sub(since);
            if elapsed < threshold_ns {
                thread::sleep(Duration::from_nanos(threshold_ns - elapsed));
                continue;
            }
            let detected_ns = shared.now_ns();
            let cpu_at_detect = thread_cpu(target.port);
            let frames = match sample_stack(target) {
                Ok(frames) => frames,
                Err(err) => {
                    eprintln!("owo-mux hang watchdog stopping: {err}");
                    return;
                }
            };
            if shared.busy_since_ns.load(Ordering::SeqCst) != since {
                continue;
            }
            // shortcut: a stretch that never ends (deadlock) is never logged or counted here;
            // `health` still flags it as `ui_stalled`. Log at detection if deadlocks need stacks.
            while shared.busy_since_ns.load(Ordering::SeqCst) == since {
                thread::sleep(HANG_END_POLL);
            }
            let ended_ns = shared.now_ns();
            signpost_log.emit_event();
            let cpu = cpu_at_detect
                .zip(thread_cpu(target.port))
                .map(|(start, end)| end.saturating_sub(start));
            on_hang(HangReport {
                wall: Duration::from_nanos(ended_ns.saturating_sub(since)),
                observed: Duration::from_nanos(ended_ns.saturating_sub(detected_ns)),
                cpu,
                stack: frames.iter().map(|&pc| symbolize(pc)).collect(),
            });
        }
    }

    /// Suspends `target`, copies its pc, lr and frame-pointer chain into a fixed array, and
    /// resumes it. Errors when the thread cannot be suspended (it exited).
    ///
    /// Nothing between suspend and resume allocates or takes a lock, so a target suspended while
    /// holding the malloc or dyld lock cannot deadlock the watchdog.
    fn sample_stack(target: Target) -> Result<Vec<u64>, String> {
        let mut frames = [0_u64; MAX_STACK_FRAMES];
        let mut len = 0;
        let mut state = [0_u64; ARM_THREAD_STATE64_COUNT as usize / 2];
        let mut count = ARM_THREAD_STATE64_COUNT;
        // SAFETY: `target.port` names a thread of this process; `state` holds
        // `ARM_THREAD_STATE64_COUNT` words. Frame reads stay inside the target's stack bounds,
        // which are mapped for the life of the thread.
        let (state_rc, resume_rc) = unsafe {
            let suspend_rc = thread_suspend(target.port);
            if suspend_rc != KERN_SUCCESS {
                return Err(format!("thread_suspend failed ({suspend_rc})"));
            }
            let state_rc = thread_get_state(
                target.port,
                ARM_THREAD_STATE64,
                state.as_mut_ptr().cast(),
                &raw mut count,
            );
            if state_rc == KERN_SUCCESS {
                // lr names the caller when the thread sits in a frameless leaf like a syscall stub.
                for pc in [state[STATE_PC], state[STATE_LR]] {
                    let pc = pc & PAC_STRIP_MASK;
                    if pc != 0 {
                        frames[len] = pc;
                        len += 1;
                    }
                }
                let mut fp = state[STATE_FP];
                while len < MAX_STACK_FRAMES
                    && fp % 8 == 0
                    && fp >= target.stack_lo
                    && fp.saturating_add(16) <= target.stack_hi
                {
                    let record = fp as *const u64;
                    let next_fp = record.read_volatile();
                    let ret = record.add(1).read_volatile() & PAC_STRIP_MASK;
                    if ret == 0 {
                        break;
                    }
                    if len == 0 || frames[len - 1] != ret {
                        frames[len] = ret;
                        len += 1;
                    }
                    if next_fp <= fp {
                        break;
                    }
                    fp = next_fp;
                }
            }
            (state_rc, thread_resume(target.port))
        };
        if resume_rc != KERN_SUCCESS {
            eprintln!("owo-mux hang watchdog: thread_resume failed ({resume_rc})");
        }
        if state_rc != KERN_SUCCESS {
            eprintln!("owo-mux hang watchdog: thread_get_state failed ({state_rc})");
        }
        Ok(frames[..len].to_vec())
    }

    /// Total user + system CPU time of `port`, or `None` if the kernel refuses.
    fn thread_cpu(port: u32) -> Option<Duration> {
        let mut info = [0_i32; THREAD_BASIC_INFO_COUNT as usize];
        let mut count = THREAD_BASIC_INFO_COUNT;
        // SAFETY: `info` holds `THREAD_BASIC_INFO_COUNT` words for `thread_basic_info`.
        let rc = unsafe { thread_info(port, THREAD_BASIC_INFO, info.as_mut_ptr(), &raw mut count) };
        if rc != KERN_SUCCESS {
            return None;
        }
        let micros = |secs: i32, us: i32| {
            u64::try_from(secs).unwrap_or(0) * 1_000_000 + u64::try_from(us).unwrap_or(0)
        };
        Some(Duration::from_micros(
            micros(info[0], info[1]) + micros(info[2], info[3]),
        ))
    }

    /// Formats `pc` as `symbol+0xoff` when the image exports a symbol, else `image+0xoff`.
    ///
    /// Release builds strip local symbols, so app frames come out as `owo-mux+0x...`; feed them to
    /// `atos -o <unstripped binary> -l 0x100000000` from the same commit.
    fn symbolize(pc: u64) -> String {
        let mut info = DlInfo {
            fname: std::ptr::null(),
            fbase: std::ptr::null_mut(),
            sname: std::ptr::null(),
            saddr: std::ptr::null_mut(),
        };
        // SAFETY: `dladdr` only reads loader tables; `info` is a valid out-pointer.
        if unsafe { dladdr(pc as *const c_void, &raw mut info) } == 0 || info.fname.is_null() {
            return format!("0x{pc:x}");
        }
        // SAFETY: non-null `dli_*` strings are NUL-terminated and owned by dyld for the image's life.
        let (name, base) = unsafe {
            if info.sname.is_null() {
                let path = CStr::from_ptr(info.fname).to_string_lossy();
                let image = path.rsplit('/').next().unwrap_or_default().to_string();
                (image, info.fbase as u64)
            } else {
                let symbol = CStr::from_ptr(info.sname).to_string_lossy().into_owned();
                (symbol, info.saddr as u64)
            }
        };
        format!("{name}+0x{:x}", pc.saturating_sub(base))
    }

    /// `PointsOfInterest` log handle so hangs show up in Instruments.
    struct SignpostLog(*mut c_void);

    impl SignpostLog {
        /// Opens the app's `PointsOfInterest` log.
        fn new() -> Self {
            // SAFETY: both arguments are NUL-terminated literals; `os_log_create` never fails.
            Self(unsafe {
                os_log_create(
                    c"dev.constdecimalserrno.owo-mux".as_ptr(),
                    c"PointsOfInterest".as_ptr(),
                )
            })
        }

        /// Emits one `ui-hang` event signpost; a no-op unless a tracing tool has the log enabled.
        fn emit_event(&self) {
            // SAFETY: `self.0` is a live `os_log_t`; name and format live in `__oslogstring` like
            // the C macro's literals; the two-byte buffer is the empty-argument encoding.
            unsafe {
                if self.0.is_null() || !os_signpost_enabled(self.0) {
                    return;
                }
                let mut buf = [0_u8; 2];
                _os_signpost_emit_with_name_impl(
                    (&raw const __dso_handle).cast(),
                    self.0,
                    SIGNPOST_EVENT,
                    os_signpost_id_generate(self.0),
                    SIGNPOST_NAME.as_ptr().cast(),
                    SIGNPOST_FORMAT.as_ptr().cast(),
                    buf.as_mut_ptr(),
                    2,
                );
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::cell::Cell;
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        use super::super::{DEFAULT_HANG_THRESHOLD, HangReport, install_on_current_thread};
        use super::{
            ACTIVITY_BEFORE_WAITING, CFRunLoopAddObserver, CFRunLoopGetCurrent,
            CFRunLoopObserverCreate, CfRunLoopActivity, CfRunLoopObserverCallback, END_ACTIVITIES,
            START_ACTIVITIES,
        };

        /// `CFRunLoopTimerCallBack`.
        type TimerCallback = extern "C" fn(*mut c_void, *mut c_void);

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            static kCFRunLoopDefaultMode: *const c_void;
            fn CFAbsoluteTimeGetCurrent() -> f64;
            fn CFRunLoopTimerCreate(
                allocator: *const c_void,
                fire_date: f64,
                interval: f64,
                flags: usize,
                order: isize,
                callout: TimerCallback,
                context: *mut c_void,
            ) -> *mut c_void;
            fn CFRunLoopAddTimer(run_loop: *mut c_void, timer: *mut c_void, mode: *const c_void);
            fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after: u8) -> i32;
        }

        /// A deliberate hang that outlasts utility-QoS timer leeway: under `taskpolicy -c utility`
        /// the watchdog's 50 ms sleep stretches to about 200 ms, past the end of a 120 ms hang.
        const TEST_HANG: Duration = Duration::from_millis(600);

        extern "C" fn sleep_test_hang(_timer: *mut c_void, _info: *mut c_void) {
            std::thread::sleep(TEST_HANG);
        }

        extern "C" fn no_op(_timer: *mut c_void, _info: *mut c_void) {}

        /// Work in the short pass.
        const SHORT_PASS: Duration = Duration::from_millis(10);

        /// Spins rather than sleeps: utility-QoS timer leeway stretches a 10 ms sleep to about 80 ms.
        extern "C" fn spin_10ms(_timer: *mut c_void, _info: *mut c_void) {
            let start = Instant::now();
            while start.elapsed() < SHORT_PASS {
                std::hint::spin_loop();
            }
        }

        /// Runs `body` on a fresh thread with the detector installed, then returns every report
        /// produced (collected until 300 ms pass with none) and what `body` returned.
        fn reports_from<T: Send + 'static>(
            body: fn() -> Result<T, String>,
        ) -> Result<(Vec<HangReport>, T), String> {
            let (tx, rx) = mpsc::channel();
            let runner = std::thread::spawn(move || -> Result<T, String> {
                install_on_current_thread(DEFAULT_HANG_THRESHOLD, move |report| {
                    if let Err(err) = tx.send(report) {
                        eprintln!("hang report dropped: {err}");
                    }
                })?;
                // An empty mode makes CF sleep without `BeforeWaiting`; a real app loop never is.
                add_timer(1000.0, 1000.0, no_op)?;
                body()
            });
            let out = runner
                .join()
                .map_err(|payload| format!("run-loop thread panicked: {payload:?}"))??;
            let reports =
                std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(300)).ok()).collect();
            Ok((reports, out))
        }

        /// Adds a timer firing `callout` after `delay` seconds, repeating every `interval` (0: once).
        fn add_timer(delay: f64, interval: f64, callout: TimerCallback) -> Result<(), String> {
            // SAFETY: CF calls on this thread's own run loop; the loop owns the timer.
            unsafe {
                let timer = CFRunLoopTimerCreate(
                    std::ptr::null(),
                    CFAbsoluteTimeGetCurrent() + delay,
                    interval,
                    0,
                    0,
                    callout,
                    std::ptr::null_mut(),
                );
                if timer.is_null() {
                    return Err("CFRunLoopTimerCreate returned null".into());
                }
                CFRunLoopAddTimer(CFRunLoopGetCurrent(), timer, kCFRunLoopDefaultMode);
            }
            Ok(())
        }

        /// Fires `callout` once after 20 ms, then runs the loop for 1 s.
        fn run_timer(callout: TimerCallback) -> Result<(), String> {
            add_timer(0.02, 0.0, callout)?;
            // SAFETY: CF call on this thread's own run loop.
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0) };
            Ok(())
        }

        fn assert_one_off_cpu_hang(reports: &[HangReport]) {
            assert_eq!(reports.len(), 1, "{reports:?}");
            let report = &reports[0];
            eprintln!("{report}");
            assert!(report.wall >= TEST_HANG, "{report}");
            assert!(report.observed <= report.wall, "{report}");
            assert!(report.stack.len() >= 2, "{report}");
            let line = report.to_string();
            assert!(line.starts_with("owo-mux ui hang: wall="), "{line}");
            assert!(line.contains("(off-cpu)"), "{line}");
        }

        #[test]
        fn deliberate_600ms_sleep_reports_one_off_cpu_hang_with_stack() -> Result<(), String> {
            assert_one_off_cpu_hang(&reports_from(|| run_timer(sleep_test_hang))?.0);
            Ok(())
        }

        /// Short-pass attempts before the test gives up on finding one that load left short.
        const SHORT_PASS_ATTEMPTS: usize = 5;
        /// Margin for the detector's `observe` call, which runs before the test's own start stamp.
        const STRETCH_SLACK: Duration = Duration::from_millis(10);

        thread_local! {
            /// When the open stretch began, as the test's observers saw it.
            static STRETCH_START: Cell<Option<Instant>> = const { Cell::new(None) };
            /// Longest finished stretch the test's observers measured on this thread.
            static LONGEST_STRETCH: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        }

        extern "C" fn stretch_starts(_: *mut c_void, _: CfRunLoopActivity, _: *mut c_void) {
            if STRETCH_START.get().is_none() {
                STRETCH_START.set(Some(Instant::now()));
            }
        }

        extern "C" fn stretch_ends(_: *mut c_void, _: CfRunLoopActivity, _: *mut c_void) {
            if let Some(start) = STRETCH_START.take() {
                LONGEST_STRETCH.set(LONGEST_STRETCH.get().max(start.elapsed()));
            }
        }

        /// Adds a repeating observer for `activities` at `order` in the default mode.
        fn add_test_observer(
            activities: CfRunLoopActivity,
            order: isize,
            callout: CfRunLoopObserverCallback,
        ) -> Result<(), String> {
            // SAFETY: CF calls on this thread's own run loop; the loop retains the observer.
            unsafe {
                let observer = CFRunLoopObserverCreate(
                    std::ptr::null(),
                    activities,
                    1,
                    order,
                    callout,
                    std::ptr::null_mut(),
                );
                if observer.is_null() {
                    return Err("CFRunLoopObserverCreate returned null".into());
                }
                CFRunLoopAddObserver(CFRunLoopGetCurrent(), observer, kCFRunLoopDefaultMode);
            }
            Ok(())
        }

        /// Runs the 10 ms pass and returns the longest stretch the run loop actually ran, measured
        /// from the first activity that starts one, so it covers the detector's stretch within
        /// `STRETCH_SLACK`.
        fn measured_short_pass() -> Result<Duration, String> {
            add_test_observer(START_ACTIVITIES, isize::MIN, stretch_starts)?;
            add_test_observer(END_ACTIVITIES, isize::MAX, stretch_ends)?;
            run_timer(spin_10ms)?;
            Ok(LONGEST_STRETCH.get())
        }

        #[test]
        fn short_pass_reports_nothing() -> Result<(), String> {
            // Load can stretch a 10 ms pass past the threshold, and then a report is right; so only
            // attempts whose measured stretches all stayed short are checked, and one must exist.
            let mut too_long = Vec::new();
            for _ in 0..SHORT_PASS_ATTEMPTS {
                let (reports, longest) = reports_from(measured_short_pass)?;
                assert!(
                    longest >= SHORT_PASS,
                    "observers missed the pass: {longest:?}"
                );
                if longest + STRETCH_SLACK < DEFAULT_HANG_THRESHOLD {
                    assert_eq!(reports, Vec::new(), "longest measured stretch {longest:?}");
                    return Ok(());
                }
                too_long.push(longest);
            }
            Err(format!(
                "load stretched every attempt past the threshold: {too_long:?}"
            ))
        }

        #[test]
        fn work_between_run_loop_exits_counts_like_appkit_event_dispatch() -> Result<(), String> {
            assert_one_off_cpu_hang(
                &reports_from(|| {
                    // SAFETY: CF calls on this thread's own run loop.
                    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0) };
                    std::thread::sleep(TEST_HANG);
                    // SAFETY: as above.
                    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0) };
                    Ok(())
                })?
                .0,
            );
            Ok(())
        }

        /// Set once the late observer has slept, so it stalls only the first `BeforeWaiting`.
        static LATE_OBSERVER_SLEPT: AtomicBool = AtomicBool::new(false);

        extern "C" fn sleep_test_hang_once(
            _obs: *mut c_void,
            _act: CfRunLoopActivity,
            _: *mut c_void,
        ) {
            if !LATE_OBSERVER_SLEPT.swap(true, Ordering::SeqCst) {
                std::thread::sleep(TEST_HANG);
            }
        }

        #[test]
        fn stall_in_late_before_waiting_observer_counts_like_ca_commit() -> Result<(), String> {
            assert_one_off_cpu_hang(
                &reports_from(|| {
                    // SAFETY: CF calls on this thread's own run loop; the loop retains the observer.
                    unsafe {
                        let observer = CFRunLoopObserverCreate(
                            std::ptr::null(),
                            ACTIVITY_BEFORE_WAITING,
                            1,
                            2_000_000,
                            sleep_test_hang_once,
                            std::ptr::null_mut(),
                        );
                        if observer.is_null() {
                            return Err("CFRunLoopObserverCreate returned null".into());
                        }
                        CFRunLoopAddObserver(
                            CFRunLoopGetCurrent(),
                            observer,
                            kCFRunLoopDefaultMode,
                        );
                        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0);
                    }
                    Ok(())
                })?
                .0,
            );
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{HangReport, is_on_cpu};

    #[test]
    fn on_cpu_needs_half_the_observed_window() {
        let ms = Duration::from_millis;
        assert!(is_on_cpu(ms(35), ms(70)));
        assert!(!is_on_cpu(ms(34), ms(70)));
        assert!(!is_on_cpu(ms(0), ms(0)));
    }

    #[test]
    fn unknown_cpu_is_labelled_not_guessed() {
        let report = HangReport {
            wall: Duration::from_millis(80),
            observed: Duration::from_millis(30),
            cpu: None,
            stack: vec!["owo-mux+0x10".into()],
        };
        assert_eq!(
            report.to_string(),
            "owo-mux ui hang: wall=80ms cpu=?ms of last 30ms (cpu unknown) stack=[owo-mux+0x10]"
        );
    }
}
