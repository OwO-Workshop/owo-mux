//! Always-on main-thread hang detector (`#400`).
//!
//! A `CFRunLoopObserver` stamps when the installing thread's run loop starts a pass and clears the
//! stamp when it goes back to sleep. A parked watchdog thread wakes only while a pass is running;
//! once a single pass runs past the threshold it suspends the thread just long enough to walk its
//! frame-pointer chain, then waits for the pass to end and reports wall time, the thread's CPU time
//! over the observed window (on-CPU vs off-CPU), and the stack. Idle cost is one atomic store per
//! run-loop activity and a parked thread.

use std::fmt;
use std::time::Duration;

/// Main-thread pass length past which a pass counts as a hang.
pub const DEFAULT_HANG_THRESHOLD: Duration = Duration::from_millis(50);

/// Most frames captured per hang; the walk runs while the target thread is suspended.
const MAX_STACK_FRAMES: usize = 64;

/// One finished main-thread hang.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HangReport {
    /// Whole pass length, from the run-loop activity that started it to the one that ended it.
    pub wall: Duration,
    /// Window from detection (threshold crossed) to the end of the pass.
    pub observed: Duration,
    /// Target thread CPU time spent inside `observed`.
    pub cpu: Duration,
    /// Frames as `image+0xoffset` (or `symbol+0xoffset` when the image exports one), innermost first.
    pub stack: Vec<String>,
}

impl HangReport {
    /// True when the thread burned at least half of the observed window on a CPU.
    pub fn on_cpu(&self) -> bool {
        is_on_cpu(self.cpu, self.observed)
    }
}

/// Classifies a hang window as on-CPU when `cpu` covers at least half of `observed`.
pub fn is_on_cpu(cpu: Duration, observed: Duration) -> bool {
    cpu.saturating_mul(2) >= observed && !observed.is_zero()
}

impl fmt::Display for HangReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "owo-mux ui hang: wall={}ms cpu={}ms of last {}ms ({}) stack=[{}]",
            self.wall.as_millis(),
            self.cpu.as_millis(),
            self.observed.as_millis(),
            if self.on_cpu() { "on-cpu" } else { "off-cpu" },
            self.stack.join(" ")
        )
    }
}

/// Installs the detector on the calling thread's run loop and spawns its watchdog thread.
///
/// Both live for the rest of the process. `on_hang` runs on the watchdog thread once per hang,
/// after the hung pass ends.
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::{self, Thread};
    use std::time::{Duration, Instant};

    use super::{HangReport, MAX_STACK_FRAMES};

    type CfRunLoopActivity = usize;
    type CfRunLoopObserverCallback = extern "C" fn(*mut c_void, CfRunLoopActivity, *mut c_void);

    const ACTIVITY_ENTRY: CfRunLoopActivity = 1;
    const ACTIVITY_BEFORE_TIMERS: CfRunLoopActivity = 1 << 1;
    const ACTIVITY_BEFORE_SOURCES: CfRunLoopActivity = 1 << 2;
    const ACTIVITY_BEFORE_WAITING: CfRunLoopActivity = 1 << 5;
    const ACTIVITY_AFTER_WAITING: CfRunLoopActivity = 1 << 6;
    const ACTIVITY_EXIT: CfRunLoopActivity = 1 << 7;
    const BUSY_ACTIVITIES: CfRunLoopActivity =
        ACTIVITY_ENTRY | ACTIVITY_BEFORE_TIMERS | ACTIVITY_BEFORE_SOURCES | ACTIVITY_AFTER_WAITING;
    const IDLE_ACTIVITIES: CfRunLoopActivity = ACTIVITY_BEFORE_WAITING | ACTIVITY_EXIT;

    /// `ARM_THREAD_STATE64` flavor and its `u32` word count (`<mach/arm/thread_status.h>`).
    const ARM_THREAD_STATE64: c_int = 6;
    const ARM_THREAD_STATE64_COUNT: u32 = 68;
    /// `THREAD_BASIC_INFO` flavor and its `i32` word count (`<mach/thread_info.h>`).
    const THREAD_BASIC_INFO: c_int = 3;
    const THREAD_BASIC_INFO_COUNT: u32 = 10;
    const KERN_SUCCESS: c_int = 0;
    /// Strips pointer-authentication bits from return addresses signed by arm64e system code.
    const PAC_STRIP_MASK: u64 = 0x0000_000F_FFFF_FFFF;
    /// Poll interval while waiting for an already-reported hang to end.
    const HANG_END_POLL: Duration = Duration::from_millis(5);

    const SIGNPOST_INTERVAL_BEGIN: u8 = 1;
    const SIGNPOST_INTERVAL_END: u8 = 2;

    #[repr(C)]
    struct CfRunLoopObserverContext {
        version: isize,
        info: *mut c_void,
        retain: *const c_void,
        release: *const c_void,
        copy_description: *const c_void,
    }

    #[repr(C)]
    struct DlInfo {
        fname: *const c_char,
        fbase: *mut c_void,
        sname: *const c_char,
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

    /// Signpost name and empty format, placed where the `os_signpost` C macros put their literals.
    #[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
    static SIGNPOST_NAME: [u8; 8] = *b"ui-hang\0";
    #[unsafe(link_section = "__TEXT,__oslogstring,cstring_literals")]
    static SIGNPOST_FORMAT: [u8; 1] = *b"\0";

    /// State shared by the run-loop observer and the watchdog thread.
    struct Shared {
        epoch: Instant,
        /// Nanoseconds since `epoch` when the current pass began; `0` while the run loop sleeps.
        busy_since_ns: AtomicU64,
        watchdog_parked: AtomicBool,
        watchdog: Thread,
    }

    impl Shared {
        fn now_ns(&self) -> u64 {
            u64::try_from(self.epoch.elapsed().as_nanos())
                .unwrap_or(u64::MAX)
                .max(1)
        }
    }

    /// The watched thread: its mach port for suspend/state/CPU reads and its stack bounds.
    #[derive(Clone, Copy)]
    struct Target {
        port: u32,
        stack_lo: u64,
        stack_hi: u64,
    }

    extern "C" fn observe(_observer: *mut c_void, activity: CfRunLoopActivity, info: *mut c_void) {
        // SAFETY: `info` is the `Arc<Shared>` leaked in `install`; it is never freed.
        let shared = unsafe { &*info.cast::<Shared>() };
        if activity & IDLE_ACTIVITIES != 0 {
            shared.busy_since_ns.store(0, Ordering::SeqCst);
            return;
        }
        shared
            .busy_since_ns
            .store(shared.now_ns(), Ordering::SeqCst);
        if shared.watchdog_parked.swap(false, Ordering::SeqCst) {
            shared.watchdog.unpark();
        }
    }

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
            .spawn(move || {
                if let Ok(shared) = shared_rx.recv() {
                    watch(&shared, target, threshold, &*on_hang);
                }
            })
            .map_err(|err| format!("spawn hang watchdog: {err}"))?;
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            busy_since_ns: AtomicU64::new(0),
            watchdog_parked: AtomicBool::new(false),
            watchdog: watchdog.thread().clone(),
        });
        shared_tx
            .send(Arc::clone(&shared))
            .map_err(|err| format!("hand state to hang watchdog: {err}"))?;
        let mut context = CfRunLoopObserverContext {
            version: 0,
            info: Arc::into_raw(shared).cast_mut().cast(),
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        // SAFETY: CF copies `context`; `info` stays valid forever because the Arc is leaked.
        // The observer is owned by the run loop for the rest of the thread's life.
        let observer = unsafe {
            CFRunLoopObserverCreate(
                std::ptr::null(),
                BUSY_ACTIVITIES | IDLE_ACTIVITIES,
                1,
                0,
                observe,
                &raw mut context,
            )
        };
        if observer.is_null() {
            return Err("CFRunLoopObserverCreate returned null".into());
        }
        // SAFETY: `observer` is a live observer and the mode is CF's own constant.
        unsafe { CFRunLoopAddObserver(CFRunLoopGetCurrent(), observer, kCFRunLoopCommonModes) };
        Ok(())
    }

    fn watch(shared: &Shared, target: Target, threshold: Duration, on_hang: &dyn Fn(HangReport)) {
        let threshold_ns = u64::try_from(threshold.as_nanos()).unwrap_or(u64::MAX);
        let signpost_log = SignpostLog::new();
        loop {
            let since = shared.busy_since_ns.load(Ordering::SeqCst);
            if since == 0 {
                shared.watchdog_parked.store(true, Ordering::SeqCst);
                if shared.busy_since_ns.load(Ordering::SeqCst) == 0 {
                    thread::park();
                }
                shared.watchdog_parked.store(false, Ordering::SeqCst);
                continue;
            }
            let elapsed = shared.now_ns().saturating_sub(since);
            if elapsed < threshold_ns {
                thread::sleep(Duration::from_nanos(threshold_ns - elapsed));
                continue;
            }
            if shared.busy_since_ns.load(Ordering::SeqCst) != since {
                continue;
            }
            let detected_ns = shared.now_ns();
            let cpu_at_detect = thread_cpu(target.port);
            let frames = sample_stack(target);
            let signpost_id = signpost_log.emit(SIGNPOST_INTERVAL_BEGIN, None);
            while shared.busy_since_ns.load(Ordering::SeqCst) == since {
                thread::sleep(HANG_END_POLL);
            }
            let ended_ns = shared.now_ns();
            signpost_log.emit(SIGNPOST_INTERVAL_END, signpost_id);
            let cpu = match (cpu_at_detect, thread_cpu(target.port)) {
                (Some(start), Some(end)) => end.saturating_sub(start),
                _ => Duration::ZERO,
            };
            on_hang(HangReport {
                wall: Duration::from_nanos(ended_ns.saturating_sub(since)),
                observed: Duration::from_nanos(ended_ns.saturating_sub(detected_ns)),
                cpu,
                stack: frames.iter().map(|&pc| symbolize(pc)).collect(),
            });
        }
    }

    /// Suspends `target`, copies its pc and frame-pointer chain into a fixed array, and resumes it.
    ///
    /// Nothing between suspend and resume allocates or takes a lock, so a target suspended while
    /// holding the malloc or dyld lock cannot deadlock the watchdog.
    fn sample_stack(target: Target) -> Vec<u64> {
        let mut frames = [0_u64; MAX_STACK_FRAMES];
        let mut len = 0;
        let mut state = [0_u64; ARM_THREAD_STATE64_COUNT as usize / 2];
        let mut count = ARM_THREAD_STATE64_COUNT;
        // SAFETY: `target.port` names a live thread of this process; `state` holds
        // `ARM_THREAD_STATE64_COUNT` words. Frame reads stay inside the target's stack bounds,
        // which are mapped for the life of the thread.
        unsafe {
            if thread_suspend(target.port) != KERN_SUCCESS {
                return Vec::new();
            }
            if thread_get_state(
                target.port,
                ARM_THREAD_STATE64,
                state.as_mut_ptr().cast(),
                &raw mut count,
            ) == KERN_SUCCESS
            {
                frames[0] = state[32] & PAC_STRIP_MASK;
                len = 1;
                let mut fp = state[29];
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
                    frames[len] = ret;
                    len += 1;
                    if next_fp <= fp {
                        break;
                    }
                    fp = next_fp;
                }
            }
            thread_resume(target.port);
        }
        frames[..len].to_vec()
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

    /// `PointsOfInterest` log handle so hangs show as intervals in Instruments.
    struct SignpostLog(*mut c_void);

    impl SignpostLog {
        fn new() -> Self {
            // SAFETY: both arguments are NUL-terminated literals; `os_log_create` never fails.
            Self(unsafe {
                os_log_create(
                    c"dev.constdecimalserrno.owo-mux".as_ptr(),
                    c"PointsOfInterest".as_ptr(),
                )
            })
        }

        /// Emits a signpost of `kind`, reusing `id` (an interval end) or generating one (a begin).
        /// Skipped entirely, and returns `None`, unless a tracing tool has the log enabled.
        fn emit(&self, kind: u8, id: Option<u64>) -> Option<u64> {
            // SAFETY: `self.0` is a live `os_log_t`; name and format live in `__oslogstring` like
            // the C macro's literals; the two-byte buffer is the empty-argument encoding.
            unsafe {
                if self.0.is_null() || !os_signpost_enabled(self.0) {
                    return None;
                }
                let id = id.unwrap_or_else(|| os_signpost_id_generate(self.0));
                let mut buf = [0_u8; 2];
                _os_signpost_emit_with_name_impl(
                    (&raw const __dso_handle).cast(),
                    self.0,
                    kind,
                    id,
                    SIGNPOST_NAME.as_ptr().cast(),
                    SIGNPOST_FORMAT.as_ptr().cast(),
                    buf.as_mut_ptr(),
                    2,
                );
                Some(id)
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::ffi::c_void;
        use std::sync::mpsc;
        use std::time::Duration;

        use super::super::{HangReport, install_on_current_thread};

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
            fn CFRunLoopGetCurrent() -> *mut c_void;
            fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after: u8) -> i32;
        }

        extern "C" fn sleep_120ms(_timer: *mut c_void, _info: *mut c_void) {
            std::thread::sleep(Duration::from_millis(120));
        }

        extern "C" fn sleep_10ms(_timer: *mut c_void, _info: *mut c_void) {
            std::thread::sleep(Duration::from_millis(10));
        }

        /// Runs a fresh run loop on its own thread with the detector installed and one timer that
        /// fires `callout` after 20 ms, then returns every report the detector produced.
        fn run_loop_with_timer(callout: TimerCallback) -> Result<Vec<HangReport>, String> {
            let (tx, rx) = mpsc::channel();
            let runner = std::thread::spawn(move || -> Result<(), String> {
                install_on_current_thread(super::super::DEFAULT_HANG_THRESHOLD, move |report| {
                    if let Err(err) = tx.send(report) {
                        eprintln!("hang report dropped: {err}");
                    }
                })?;
                // SAFETY: CF calls on this thread's own run loop; the timer is owned by the loop.
                unsafe {
                    let timer = CFRunLoopTimerCreate(
                        std::ptr::null(),
                        CFAbsoluteTimeGetCurrent() + 0.02,
                        0.0,
                        0,
                        0,
                        callout,
                        std::ptr::null_mut(),
                    );
                    if timer.is_null() {
                        return Err("CFRunLoopTimerCreate returned null".into());
                    }
                    CFRunLoopAddTimer(CFRunLoopGetCurrent(), timer, kCFRunLoopDefaultMode);
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.4, 0);
                }
                Ok(())
            });
            runner
                .join()
                .map_err(|_| "run-loop thread panicked".to_string())??;
            std::thread::sleep(Duration::from_millis(50));
            Ok(rx.try_iter().collect())
        }

        #[test]
        fn deliberate_120ms_sleep_reports_one_off_cpu_hang_with_stack() -> Result<(), String> {
            let reports = run_loop_with_timer(sleep_120ms)?;
            assert_eq!(reports.len(), 1, "{reports:?}");
            let report = &reports[0];
            eprintln!("{report}");
            assert!(report.wall >= Duration::from_millis(110), "{report}");
            assert!(report.observed <= report.wall, "{report}");
            assert!(!report.on_cpu(), "{report}");
            assert!(report.stack.len() >= 2, "{report}");
            let line = report.to_string();
            assert!(line.starts_with("owo-mux ui hang: wall="), "{line}");
            assert!(line.contains("(off-cpu)"), "{line}");
            Ok(())
        }

        #[test]
        fn short_pass_reports_nothing() -> Result<(), String> {
            assert_eq!(run_loop_with_timer(sleep_10ms)?, Vec::new());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::is_on_cpu;

    #[test]
    fn on_cpu_needs_half_the_observed_window() {
        let ms = Duration::from_millis;
        assert!(is_on_cpu(ms(35), ms(70)));
        assert!(!is_on_cpu(ms(34), ms(70)));
        assert!(!is_on_cpu(ms(0), ms(0)));
    }
}
