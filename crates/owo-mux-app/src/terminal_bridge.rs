//! Optional Apple Silicon E-core (`QOS_CLASS_UTILITY`) hardware state bridge for OwO Terminal
//! S1-Audio (V3) over local USB CDC Wire Protocol v1 (`MUX-06`).
//!
//! Fails closed when `[terminal_bridge].enabled = false`: zero threads spawned, zero IOKit
//! enumeration calls, zero serial probes, and zero idle wakeups.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_mux_core::{
    ActiveRunningPhase, CoreError, OwOAvatarState, Session, SessionId, TerminalBridgeConfig,
    TerminalBridgePort, TerminalBridgeSnapshot, TerminalBridgeUpdate,
    advance_terminal_bridge_state,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// OS thread name assigned to the background OwO Terminal serial worker (`PROG-051`).
const TERMINAL_BRIDGE_THREAD_NAME: &str = "owo-mux-term-bridge";

/// Shared bounded latest-wins slot synchronized between the GPUI UI thread and the E-core worker.
#[derive(Default)]
struct WorkerSlot {
    /// Latest coalesced hardware update awaiting USB transmission (capacity 1, latest-wins).
    pending: Option<TerminalBridgeUpdate>,
    /// Signals the background worker thread to disconnect and exit cleanly.
    shutdown: bool,
}

/// Coalescing Apple Silicon E-core (`QOS_CLASS_UTILITY`) worker driving a `TerminalBridgePort`.
pub(crate) struct TerminalBridgeWorker {
    slot: Arc<(Mutex<WorkerSlot>, Condvar)>,
    shutdown_flag: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TerminalBridgeWorker {
    /// Starts the E-core hardware bridge worker if `config.enabled` is `true`; returns `None`
    /// immediately with zero thread/IOKit/serial side effects when disabled.
    pub(crate) fn start_if_enabled(config: TerminalBridgeConfig) -> Option<Self> {
        if !config.enabled {
            return None;
        }
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let port: Box<dyn TerminalBridgePort> = Box::new(MacOsUsbSerialBridge::new(
            config.clone(),
            Arc::clone(&shutdown_flag),
        ));
        Self::start_with_port_and_shutdown(config, port, shutdown_flag)
    }

    /// Starts the E-core worker with an injected `TerminalBridgePort` seam (`PROG-038`).
    #[cfg(test)]
    pub(crate) fn start_with_port(
        config: TerminalBridgeConfig,
        port: Box<dyn TerminalBridgePort>,
    ) -> Option<Self> {
        Self::start_with_port_and_shutdown(config, port, Arc::new(AtomicBool::new(false)))
    }

    /// Spawns the `QOS_CLASS_UTILITY` worker thread bound to `port` and `shutdown_flag`.
    fn start_with_port_and_shutdown(
        config: TerminalBridgeConfig,
        port: Box<dyn TerminalBridgePort>,
        shutdown_flag: Arc<AtomicBool>,
    ) -> Option<Self> {
        if !config.enabled {
            return None;
        }
        let slot = Arc::new((Mutex::new(WorkerSlot::default()), Condvar::new()));
        let thread_slot = Arc::clone(&slot);
        let thread = match thread::Builder::new()
            .name(TERMINAL_BRIDGE_THREAD_NAME.into())
            .spawn(move || run_worker_loop(thread_slot, config, port))
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "terminal_bridge", None, None, &format!("owo-mux failed to spawn terminal bridge worker: {err}"));
                return None;
            }
        };
        Some(Self {
            slot,
            shutdown_flag,
            thread,
        })
    }

    /// Publishes `update` into the latest-wins slot without blocking the GPUI render thread.
    ///
    /// Preserves any unsent Foley clip from an overwritten pending update of the same
    /// `(state, rgb_hex)` so bursty subtitle updates never silently drop edge audio cues.
    pub(crate) fn publish(&self, mut update: TerminalBridgeUpdate) {
        let (lock, cvar) = &*self.slot;
        let mut guard = lock_slot(lock);
        if guard.shutdown {
            return;
        }
        if update.foley.is_none()
            && let Some(prev_pending) = &guard.pending
            && prev_pending.state == update.state
            && prev_pending.rgb_hex == update.rgb_hex
        {
            update.foley = prev_pending.foley;
        }
        guard.pending = Some(update);
        cvar.notify_one();
    }

    /// Signals shutdown, wakes any backoff/debounce/poll wait promptly, and joins the worker thread.
    pub(crate) fn shutdown_and_join(&mut self) {
        self.shutdown_flag.store(true, Ordering::Release);
        {
            let (lock, cvar) = &*self.slot;
            let mut guard = lock_slot(lock);
            guard.shutdown = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "terminal_bridge", None, None, "owo-mux terminal bridge worker panicked during shutdown");
        }
    }
}

impl Drop for TerminalBridgeWorker {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// High-level shell controller pairing pure `TerminalBridgeSnapshot` deduplication with `TerminalBridgeWorker`.
pub(crate) struct TerminalBridgeController {
    snapshot: TerminalBridgeSnapshot,
    worker: TerminalBridgeWorker,
}

impl TerminalBridgeController {
    /// Initializes the bridge controller when `config.enabled` is `true`, or returns `None` when disabled.
    pub(crate) fn start_if_enabled(config: TerminalBridgeConfig) -> Option<Self> {
        let sleep_after_secs = config.sleep_after_secs;
        let worker = TerminalBridgeWorker::start_if_enabled(config)?;
        Some(Self {
            snapshot: TerminalBridgeSnapshot::with_sleep_after_secs(sleep_after_secs),
            worker,
        })
    }

    /// Evaluates aggregate cockpit state at `now_ms` and publishes only edge transitions off-thread.
    pub(crate) fn sync(
        &mut self,
        sessions: &[Session],
        active_id: Option<SessionId>,
        active_running_phase: ActiveRunningPhase,
        now_ms: u64,
    ) {
        let (next_snapshot, update) = advance_terminal_bridge_state(
            sessions,
            active_id,
            active_running_phase,
            now_ms,
            &self.snapshot,
        );
        self.snapshot = next_snapshot;
        if let Some(emitted) = update {
            self.worker.publish(emitted);
        }
    }

    /// Returns the next monotonic millisecond deadline for transient `happy` expiry or `idle -> sleeping`.
    pub(crate) fn next_deadline_ms(&self) -> Option<u64> {
        self.snapshot.next_deadline_ms()
    }

    /// Stops and joins the background E-core serial worker cleanly on app quit.
    pub(crate) fn shutdown_and_join(&mut self) {
        self.worker.shutdown_and_join();
    }
}

/// Acquires `lock`, recovering cleanly if a prior holder panicked (`RULE-025`).
fn lock_slot(lock: &Mutex<WorkerSlot>) -> MutexGuard<'_, WorkerSlot> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Background E-core worker loop performing debounced coalescing and exponential reconnect backoff.
fn run_worker_loop(
    slot: Arc<(Mutex<WorkerSlot>, Condvar)>,
    config: TerminalBridgeConfig,
    mut port: Box<dyn TerminalBridgePort>,
) {
    apply_thread_qos(ThreadQosClass::Utility);
    let (lock, cvar) = &*slot;
    let debounce = Duration::from_millis(config.debounce_ms);
    let initial_backoff = Duration::from_millis(config.reconnect_initial_ms);
    let max_backoff = Duration::from_millis(config.reconnect_max_ms);

    let mut current_backoff = initial_backoff;
    let mut last_desired: Option<TerminalBridgeUpdate> = None;
    let mut needs_retry = false;

    loop {
        let next_update = {
            let mut guard = lock_slot(lock);
            if needs_retry && guard.pending.is_none() && !guard.shutdown {
                let deadline = Instant::now() + current_backoff;
                while guard.pending.is_none() && !guard.shutdown {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    guard = match cvar.wait_timeout(guard, remaining) {
                        Ok((next, _)) => next,
                        Err(poisoned) => poisoned.into_inner().0,
                    };
                }
            } else {
                while guard.pending.is_none() && !guard.shutdown {
                    guard = match cvar.wait(guard) {
                        Ok(next) => next,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
            }

            if guard.shutdown {
                break;
            }

            if !debounce.is_zero()
                && guard
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.state != OwOAvatarState::Alert)
            {
                let deadline = Instant::now() + debounce;
                while !guard.shutdown
                    && guard
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.state != OwOAvatarState::Alert)
                {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    guard = match cvar.wait_timeout(guard, remaining) {
                        Ok((next, _)) => next,
                        Err(poisoned) => poisoned.into_inner().0,
                    };
                }
            }

            if guard.shutdown {
                break;
            }

            match guard.pending.take() {
                Some(fresh) => {
                    last_desired = Some(fresh.clone());
                    Some(fresh)
                }
                None if needs_retry => last_desired.clone(),
                None => None,
            }
        };

        let Some(update) = next_update else {
            continue;
        };

        let send_outcome = catch_unwind(AssertUnwindSafe(|| port.send_update(&update)));
        match send_outcome {
            Ok(Ok(())) => {
                needs_retry = false;
                current_backoff = initial_backoff;
            }
            Ok(Err(_)) | Err(_) => {
                let _ = catch_unwind(AssertUnwindSafe(|| port.disconnect()));
                if needs_retry {
                    current_backoff = current_backoff.saturating_mul(2).min(max_backoff);
                } else {
                    needs_retry = true;
                    current_backoff = initial_backoff;
                }
            }
        }
    }

    let _ = catch_unwind(AssertUnwindSafe(|| port.disconnect()));
}

/// Native macOS USB CDC serial adapter targeting Espressif `VID 0x303A` (Port 2) via IOKit + POSIX `termios`.
struct MacOsUsbSerialBridge {
    config: TerminalBridgeConfig,
    next_seq: u16,
    #[cfg(target_os = "macos")]
    shutdown: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    connection: Option<macos_serial::RawSerialConnection>,
}

impl MacOsUsbSerialBridge {
    /// Creates a new disconnected USB CDC serial bridge (performs zero IOKit/serial calls until enabled send).
    fn new(config: TerminalBridgeConfig, shutdown: Arc<AtomicBool>) -> Self {
        #[cfg(not(target_os = "macos"))]
        let _ = shutdown;
        Self {
            config,
            next_seq: 1,
            #[cfg(target_os = "macos")]
            shutdown,
            #[cfg(target_os = "macos")]
            connection: None,
        }
    }
}

impl TerminalBridgePort for MacOsUsbSerialBridge {
    fn send_update(&mut self, update: &TerminalBridgeUpdate) -> Result<(), CoreError> {
        #[cfg(target_os = "macos")]
        {
            if self.connection.is_none() {
                self.connection = Some(macos_serial::connect_and_handshake(
                    &self.config,
                    &mut self.next_seq,
                    &self.shutdown,
                )?);
            }
            let frames =
                owo_mux_core::encode_update_frames(update, &self.config, &mut self.next_seq)?;
            let Some(conn) = self.connection.as_mut() else {
                return Err(CoreError::backend(
                    "terminal_bridge",
                    "serial connection unavailable",
                ));
            };
            for frame in &frames {
                if let Err(err) = conn.write_all_bounded(frame, &self.shutdown) {
                    self.connection = None;
                    return Err(err);
                }
            }
            conn.drain_rx_nonblocking();
            Ok(())
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = update;
            Err(CoreError::backend(
                "terminal_bridge",
                "MacOsUsbSerialBridge is only supported on macOS",
            ))
        }
    }

    fn is_connected(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.connection.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    fn disconnect(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.connection = None;
        }
    }
}

/// macOS IOKit (`IOKit/IOKitLib.h`), CoreFoundation, and POSIX serial (`<termios.h>`, `<sys/ioctl.h>`, `<poll.h>`) FFI adapter.
#[cfg(target_os = "macos")]
mod macos_serial {
    use std::ffi::{CString, c_char, c_int, c_short, c_uint, c_ulong, c_void};
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use owo_mux_core::{
        CoreError, OWO_PROTOCOL_FRAME_DELIMITER, OWO_USB_DEFAULT_BAUD_RATE, SerialPortCandidate,
        TerminalBridgeConfig, WireFrameStreamDecoder, encode_hello_frame,
        select_terminal_serial_ports, take_next_sequence, validate_hello_response_frame,
    };

    /// `kIOMainPortDefault` (`0`) passed to `IOServiceGetMatchingServices`.
    const IO_MAIN_PORT_DEFAULT: u32 = 0;
    /// `kIOReturnSuccess` (`0`) from `IOKit/IOReturn.h`.
    const IO_RETURN_SUCCESS: i32 = 0;
    /// `kIORegistryIterateRecursively | kIORegistryIterateParents` (`0x03`) for ancestor USB VID lookup.
    const IO_REGISTRY_ITERATE_PARENTS_RECURSIVELY: u32 = 0x01 | 0x02;
    /// `kCFStringEncodingUTF8` from `CoreFoundation/CFString.h`.
    const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    /// `kCFNumberSInt32Type` (`3`) from `CoreFoundation/CFNumber.h`.
    const CF_NUMBER_SINT32_TYPE: isize = 3;
    /// CoreFoundation `Boolean` false value (`0`).
    const CF_BOOLEAN_FALSE: u8 = 0;
    /// Stack buffer capacity for reading macOS `/dev/cu.*` callout path strings from `CFString`.
    const CALLOUT_PATH_BUF_LEN: usize = 256;

    /// POSIX open flags on macOS: non-controlling TTY, non-blocking, close-on-exec, atomic symlink refusal (`O_NOFOLLOW`).
    const OPEN_NONBLOCK_NOCTTY_CLOEXEC_NOFOLLOW: c_int =
        0x0002_0000 | 0x0000_0004 | 0x0100_0000 | 0x0000_0100;
    /// Maximum single `poll(2)` slice so app quit cancels in-flight serial I/O within 50 ms.
    const SERIAL_POLL_SLICE_MS: c_int = 50;
    /// macOS `termios` `c_cflag` bits (`CS8`, `CREAD`, `CLOCAL`, `PARENB`, `CSTOPB`, `CSIZE`, `CRTSCTS`).
    const CS8: c_ulong = 0x0300;
    const CREAD: c_ulong = 0x0800;
    const CLOCAL: c_ulong = 0x8000;
    const PARENB: c_ulong = 0x1000;
    const CSTOPB: c_ulong = 0x0400;
    const CSIZE: c_ulong = 0x0300;
    const CRTSCTS: c_ulong = 0x0003_0000;
    /// macOS `tcsetattr` immediate apply action (`TCSANOW = 0`).
    const TCSANOW: c_int = 0;
    /// macOS `ioctl` request `TIOCMBIS` (`0x8004_746c`) to assert modem control lines.
    const TIOCMBIS: c_ulong = 0x8004_746c;
    /// macOS modem control bit `TIOCM_DTR` (`0x02`) recommended by `PROTOCOL.md` §2.
    const TIOCM_DTR: c_int = 0x02;

    /// POSIX `poll(2)` event masks on macOS (`<sys/poll.h>`).
    const POLLIN: c_short = 0x0001;
    const POLLOUT: c_short = 0x0004;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;

    /// Bounded write timeout per Wire Protocol v1 frame (`500 ms`).
    const SERIAL_WRITE_TIMEOUT_MS: u64 = 500;
    /// Bounded `hello` handshake probe timeout (`600 ms`, matches `@owo-workshop/mcp`).
    const SERIAL_HELLO_PROBE_TIMEOUT_MS: u64 = 600;
    /// Stack chunk buffer size when draining incoming USB CDC bytes.
    const SERIAL_RX_BUF_LEN: usize = 512;

    /// macOS `aarch64-apple-darwin` `struct termios` layout verified against `MacOSX.sdk` (`sizeof = 72`).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MacOsTermios {
        c_iflag: c_ulong,
        c_oflag: c_ulong,
        c_cflag: c_ulong,
        c_lflag: c_ulong,
        c_cc: [u8; 20],
        c_ispeed: c_ulong,
        c_ospeed: c_ulong,
    }

    /// POSIX `struct pollfd` matching macOS `<sys/poll.h>`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            main_port: u32,
            matching: *mut c_void,
            existing: *mut u32,
        ) -> i32;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IOObjectRelease(object: u32) -> i32;
        fn IORegistryEntryCreateCFProperty(
            entry: u32,
            key: *const c_void,
            allocator: *const c_void,
            options: u32,
        ) -> *const c_void;
        fn IORegistryEntrySearchCFProperty(
            entry: u32,
            plane: *const c_char,
            key: *const c_void,
            allocator: *const c_void,
            options: u32,
        ) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> *const c_void;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFRelease(cf: *const c_void);

        fn tcgetattr(fd: c_int, termios_p: *mut MacOsTermios) -> c_int;
        fn cfmakeraw(termios_p: *mut MacOsTermios);
        fn cfsetspeed(termios_p: *mut MacOsTermios, speed: c_ulong) -> c_int;
        fn tcsetattr(fd: c_int, optional_actions: c_int, termios_p: *const MacOsTermios) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_uint, timeout: c_int) -> c_int;
    }

    /// RAII guard releasing an owned IOKit `io_object_t` or CoreFoundation `CFTypeRef` on drop.
    enum OwnedNativeHandle {
        IoObject(u32),
        CfRef(*const c_void),
    }

    impl OwnedNativeHandle {
        /// Borrows the underlying `CFTypeRef` pointer without transferring ownership.
        const fn as_cf_ptr(&self) -> *const c_void {
            match *self {
                Self::CfRef(ptr) => ptr,
                Self::IoObject(_) => ptr::null(),
            }
        }
    }

    impl Drop for OwnedNativeHandle {
        fn drop(&mut self) {
            // SAFETY: Each variant holds an exclusively owned handle returned by IOKit (`IOServiceGetMatchingServices`/`IOIteratorNext`) or CoreFoundation (`CFStringCreateWithBytes`/`IORegistryEntry*CFProperty`).
            unsafe {
                match *self {
                    Self::IoObject(obj) if obj != 0 => {
                        let _ = IOObjectRelease(obj);
                    }
                    Self::CfRef(ptr) if !ptr.is_null() => CFRelease(ptr),
                    _ => {}
                }
            }
        }
    }

    /// Creates an owned `CFString` from a Rust UTF-8 string slice.
    ///
    /// # Safety
    /// Caller ensures `CoreFoundation` is linked (guaranteed on `target_os = "macos"`).
    unsafe fn create_cf_string(text: &str) -> Option<OwnedNativeHandle> {
        let len = isize::try_from(text.len()).ok()?;
        let ptr = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                text.as_ptr(),
                len,
                CF_STRING_ENCODING_UTF8,
                CF_BOOLEAN_FALSE,
            )
        };
        if ptr.is_null() {
            None
        } else {
            Some(OwnedNativeHandle::CfRef(ptr))
        }
    }

    /// Extracts a UTF-8 `String` if `cf_ref` is a `CFString` fitting in `CALLOUT_PATH_BUF_LEN`.
    ///
    /// # Safety
    /// `cf_ref` must be null or a valid CoreFoundation object reference.
    unsafe fn cf_ref_to_string(cf_ref: *const c_void) -> Option<String> {
        if cf_ref.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(cf_ref) != CFStringGetTypeID() {
                return None;
            }
            let mut buf = [0_i8; CALLOUT_PATH_BUF_LEN];
            let ok = CFStringGetCString(
                cf_ref,
                buf.as_mut_ptr(),
                buf.len() as isize,
                CF_STRING_ENCODING_UTF8,
            );
            if ok == 0 {
                return None;
            }
            let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let bytes: Vec<u8> = buf[..nul_pos].iter().map(|&b| b as u8).collect();
            String::from_utf8(bytes).ok()
        }
    }

    /// Extracts a `u16` USB identifier if `cf_ref` is a `CFNumber` within `0..=0xFFFF`.
    ///
    /// # Safety
    /// `cf_ref` must be null or a valid CoreFoundation object reference.
    unsafe fn cf_ref_to_u16(cf_ref: *const c_void) -> Option<u16> {
        if cf_ref.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(cf_ref) != CFNumberGetTypeID() {
                return None;
            }
            let mut value: i32 = 0;
            let ok = CFNumberGetValue(
                cf_ref,
                CF_NUMBER_SINT32_TYPE,
                (&raw mut value).cast::<c_void>(),
            );
            if ok == 0 {
                return None;
            }
            u16::try_from(value).ok()
        }
    }

    /// Enumerates local macOS USB serial ports directly via IOKit `IOSerialBSDClient` with zero subprocesses.
    pub(super) fn enumerate_serial_ports() -> Vec<SerialPortCandidate> {
        let mut candidates = Vec::new();
        let Ok(service_class) = CString::new("IOSerialBSDClient") else {
            return candidates;
        };
        let Ok(plane_name) = CString::new("IOService") else {
            return candidates;
        };

        // SAFETY: All IOKit/CoreFoundation keys, iterators, services, and property refs are uniquely owned by `OwnedNativeHandle` RAII guards; `IOServiceMatching`'s dictionary is consumed by `IOServiceGetMatchingServices`.
        unsafe {
            let Some(callout_key) = create_cf_string("IOCalloutDevice") else {
                return candidates;
            };
            let Some(vid_key) = create_cf_string("idVendor") else {
                return candidates;
            };

            let matching = IOServiceMatching(service_class.as_ptr());
            if matching.is_null() {
                return candidates;
            }
            let mut raw_iterator: u32 = 0;
            if IOServiceGetMatchingServices(IO_MAIN_PORT_DEFAULT, matching, &raw mut raw_iterator)
                != IO_RETURN_SUCCESS
                || raw_iterator == 0
            {
                return candidates;
            }
            let _iterator_guard = OwnedNativeHandle::IoObject(raw_iterator);

            loop {
                let raw_service = IOIteratorNext(raw_iterator);
                if raw_service == 0 {
                    break;
                }
                let _service_guard = OwnedNativeHandle::IoObject(raw_service);

                let callout_ref = OwnedNativeHandle::CfRef(IORegistryEntryCreateCFProperty(
                    raw_service,
                    callout_key.as_cf_ptr(),
                    ptr::null(),
                    0,
                ));
                let Some(path) = cf_ref_to_string(callout_ref.as_cf_ptr()) else {
                    continue;
                };

                let vid_ref = OwnedNativeHandle::CfRef(IORegistryEntrySearchCFProperty(
                    raw_service,
                    plane_name.as_ptr(),
                    vid_key.as_cf_ptr(),
                    ptr::null(),
                    IO_REGISTRY_ITERATE_PARENTS_RECURSIVELY,
                ));

                candidates.push(SerialPortCandidate {
                    path,
                    vendor_id: cf_ref_to_u16(vid_ref.as_cf_ptr()),
                });
            }
        }

        candidates
    }

    /// Open non-blocking macOS USB CDC serial device configured as raw `115200 8N1` with DTR asserted.
    pub(super) struct RawSerialConnection {
        file: File,
    }

    impl RawSerialConnection {
        /// Opens `path` atomically refusing symlinks (`O_NOFOLLOW`), verifies `fstat` char device, configures raw `115200 8N1`, and asserts DTR.
        fn open(path: &str) -> Result<Self, CoreError> {
            let metadata = std::fs::symlink_metadata(path).map_err(|err| {
                CoreError::backend("open serial port", format!("stat {path}: {err}"))
            })?;
            if metadata.file_type().is_symlink() || !metadata.file_type().is_char_device() {
                return Err(CoreError::backend(
                    "open serial port",
                    format!("{path} is not a non-symlink character serial device"),
                ));
            }

            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(OPEN_NONBLOCK_NOCTTY_CLOEXEC_NOFOLLOW)
                .open(path)
                .map_err(|err| {
                    CoreError::backend("open serial port", format!("open {path}: {err}"))
                })?;

            let opened_meta = file.metadata().map_err(|err| {
                CoreError::backend("open serial port", format!("fstat {path}: {err}"))
            })?;
            if !opened_meta.file_type().is_char_device() {
                return Err(CoreError::backend(
                    "open serial port",
                    format!("{path} is not a character serial device"),
                ));
            }

            configure_raw_termios(file.as_raw_fd(), path)?;
            Ok(Self { file })
        }

        /// Writes all `bytes` using bounded `poll(POLLOUT)` slices so USB unplug or app quit never stalls.
        pub(super) fn write_all_bounded(
            &mut self,
            bytes: &[u8],
            shutdown: &AtomicBool,
        ) -> Result<(), CoreError> {
            let deadline = Instant::now() + Duration::from_millis(SERIAL_WRITE_TIMEOUT_MS);
            let mut written = 0;
            while written < bytes.len() {
                if shutdown.load(Ordering::Acquire) {
                    return Err(CoreError::backend("serial write", "bridge shutting down"));
                }
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                if remaining_ms == 0 {
                    return Err(CoreError::backend(
                        "serial write",
                        "timed out writing frame to OwO Terminal",
                    ));
                }
                let slice_ms = c_int::try_from(remaining_ms)
                    .unwrap_or(c_int::MAX)
                    .min(SERIAL_POLL_SLICE_MS);
                let revents = poll_single_fd(self.file.as_raw_fd(), POLLOUT, slice_ms)?;
                if (revents & (POLLERR | POLLHUP | POLLNVAL)) != 0 {
                    return Err(CoreError::backend(
                        "serial write",
                        "OwO Terminal serial port disconnected",
                    ));
                }
                if (revents & POLLOUT) == 0 {
                    continue;
                }
                match self.file.write(&bytes[written..]) {
                    Ok(0) => {
                        return Err(CoreError::backend(
                            "serial write",
                            "zero-byte write on OwO Terminal serial port",
                        ));
                    }
                    Ok(n) => written += n,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => continue,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => {
                        return Err(CoreError::backend("serial write", err.to_string()));
                    }
                }
            }
            Ok(())
        }

        /// Reads until one valid `hello` ACK matching `expected_seq` arrives, shutdown fires, or `SERIAL_HELLO_PROBE_TIMEOUT_MS` elapses.
        fn wait_for_hello_ack(
            &mut self,
            expected_seq: u16,
            shutdown: &AtomicBool,
        ) -> Result<(), CoreError> {
            let deadline = Instant::now() + Duration::from_millis(SERIAL_HELLO_PROBE_TIMEOUT_MS);
            let mut decoder = WireFrameStreamDecoder::new();
            let mut rx_buf = [0_u8; SERIAL_RX_BUF_LEN];

            loop {
                if shutdown.load(Ordering::Acquire) {
                    return Err(CoreError::backend(
                        "serial handshake",
                        "bridge shutting down",
                    ));
                }
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                if remaining_ms == 0 {
                    return Err(CoreError::backend(
                        "serial handshake",
                        "timed out waiting for OwO Terminal v1 hello ACK",
                    ));
                }
                let slice_ms = c_int::try_from(remaining_ms)
                    .unwrap_or(c_int::MAX)
                    .min(SERIAL_POLL_SLICE_MS);
                let revents = poll_single_fd(self.file.as_raw_fd(), POLLIN, slice_ms)?;
                if (revents & (POLLERR | POLLHUP | POLLNVAL)) != 0 {
                    return Err(CoreError::backend(
                        "serial handshake",
                        "serial port disconnected during hello probe",
                    ));
                }
                if (revents & POLLIN) == 0 {
                    continue;
                }

                match self.file.read(&mut rx_buf) {
                    Ok(0) => {
                        return Err(CoreError::backend(
                            "serial handshake",
                            "EOF during hello probe",
                        ));
                    }
                    Ok(n) => {
                        for item in decoder.feed(&rx_buf[..n]) {
                            if let Ok(frame) = item
                                && validate_hello_response_frame(&frame, expected_seq).is_ok()
                            {
                                return Ok(());
                            }
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => continue,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => {
                        return Err(CoreError::backend("serial handshake", err.to_string()));
                    }
                }
            }
        }

        /// Drains any pending ACK/event bytes non-blockingly so the USB CDC RX buffer stays clear.
        pub(super) fn drain_rx_nonblocking(&mut self) {
            let mut rx_buf = [0_u8; SERIAL_RX_BUF_LEN];
            for _ in 0..8 {
                match self.file.read(&mut rx_buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        }
    }

    /// Configures `fd` as raw `115200 8N1` with no flow control and asserts DTR.
    fn configure_raw_termios(fd: c_int, path: &str) -> Result<(), CoreError> {
        // SAFETY: `fd` is an open owned serial file descriptor; `tio` and `dtr_flag` are valid initialized stack values matching macOS `termios`/`ioctl` ABI.
        unsafe {
            let mut tio = MacOsTermios::default();
            if tcgetattr(fd, &raw mut tio) != 0 {
                return Err(CoreError::backend(
                    "configure serial",
                    format!(
                        "tcgetattr failed on {path}: {}",
                        std::io::Error::last_os_error()
                    ),
                ));
            }
            cfmakeraw(&raw mut tio);
            tio.c_cflag &= !(PARENB | CSTOPB | CSIZE | CRTSCTS);
            tio.c_cflag |= CS8 | CREAD | CLOCAL;
            if cfsetspeed(&raw mut tio, c_ulong::from(OWO_USB_DEFAULT_BAUD_RATE)) != 0 {
                return Err(CoreError::backend(
                    "configure serial",
                    format!(
                        "cfsetspeed failed on {path}: {}",
                        std::io::Error::last_os_error()
                    ),
                ));
            }
            if tcsetattr(fd, TCSANOW, &raw const tio) != 0 {
                return Err(CoreError::backend(
                    "configure serial",
                    format!(
                        "tcsetattr failed on {path}: {}",
                        std::io::Error::last_os_error()
                    ),
                ));
            }
            let mut dtr_flag = TIOCM_DTR;
            let _ = ioctl(fd, TIOCMBIS, &raw mut dtr_flag);
        }
        Ok(())
    }

    /// Polls one open file descriptor for `events` up to `timeout_ms`, retrying transparently on `EINTR`.
    fn poll_single_fd(fd: c_int, events: c_short, timeout_ms: c_int) -> Result<c_short, CoreError> {
        loop {
            let mut pfd = PollFd {
                fd,
                events,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid single-element `PollFd` pointer with `nfds = 1` for an open fd.
            let rc = unsafe { poll(&raw mut pfd, 1, timeout_ms) };
            if rc >= 0 {
                return Ok(pfd.revents);
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(CoreError::backend("serial poll", err.to_string()));
        }
    }

    /// Auto-discovers OwO Terminal (`VID 0x303A` Port 2 only; excludes CP2102N `VID 0x10C4`), opens, flushes, and completes `hello`.
    pub(super) fn connect_and_handshake(
        config: &TerminalBridgeConfig,
        next_seq: &mut u16,
        shutdown: &AtomicBool,
    ) -> Result<RawSerialConnection, CoreError> {
        if shutdown.load(Ordering::Acquire) {
            return Err(CoreError::backend(
                "terminal_bridge",
                "bridge shutting down",
            ));
        }
        let discovered = if config.serial_port.is_some() {
            Vec::new()
        } else {
            enumerate_serial_ports()
        };
        let ranked = select_terminal_serial_ports(&discovered, config.serial_port.as_deref());
        if ranked.is_empty() {
            return Err(CoreError::backend(
                "terminal_bridge",
                "no OwO Terminal USB CDC port detected (VID 0x303A)",
            ));
        }

        for path in &ranked {
            if shutdown.load(Ordering::Acquire) {
                return Err(CoreError::backend(
                    "terminal_bridge",
                    "bridge shutting down",
                ));
            }
            let Ok(mut conn) = RawSerialConnection::open(path) else {
                continue;
            };
            if conn
                .write_all_bounded(&[OWO_PROTOCOL_FRAME_DELIMITER], shutdown)
                .is_err()
            {
                continue;
            }
            let seq = take_next_sequence(next_seq);
            let Ok(hello_wire) = encode_hello_frame(seq) else {
                continue;
            };
            if conn.write_all_bounded(&hello_wire, shutdown).is_err() {
                continue;
            }
            if conn.wait_for_hello_ack(seq, shutdown).is_ok() {
                return Ok(conn);
            }
        }

        Err(CoreError::backend(
            "terminal_bridge",
            format!(
                "probed {} candidate port(s) without a valid OwO Terminal v1 hello ACK",
                ranked.len()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use owo_mux_core::{
        CoreError, OwOAvatarState, OwOFoleyClip, SimTerminalBridge, TerminalBridgeConfig,
        TerminalBridgePort, TerminalBridgeUpdate,
    };

    use super::TerminalBridgeWorker;
    #[cfg(target_os = "macos")]
    use crate::macos_qos::{ThreadQosClass, current_thread_qos};

    /// Synchronization gate pairing `(worker_started, release_worker)` flags with a `Condvar`.
    type TestGate = Arc<(Mutex<(bool, bool)>, Condvar)>;

    /// Test double wrapping `SimTerminalBridge` with synchronization hooks and QoS capture.
    struct InstrumentedPort {
        sim: SimTerminalBridge,
        send_count: Arc<AtomicUsize>,
        recorded: Arc<Mutex<Vec<TerminalBridgeUpdate>>>,
        #[cfg(target_os = "macos")]
        observed_qos: Arc<Mutex<Vec<Option<ThreadQosClass>>>>,
        gate: Option<TestGate>,
        fail_first_n: usize,
        panic_on_subtitle: Option<&'static str>,
    }

    impl TerminalBridgePort for InstrumentedPort {
        fn send_update(&mut self, update: &TerminalBridgeUpdate) -> Result<(), CoreError> {
            #[cfg(target_os = "macos")]
            if let Ok(mut guard) = self.observed_qos.lock() {
                guard.push(current_thread_qos());
            }

            if self
                .panic_on_subtitle
                .is_some_and(|needle| update.subtitle == needle)
            {
                #[expect(
                    clippy::panic,
                    reason = "intentionally triggers a port panic to verify worker loop isolation"
                )]
                std::panic::panic_any("expected test port panic");
            }

            if let Some(ref gate) = self.gate
                && update.subtitle == "first"
            {
                let (lock, cvar) = &**gate;
                let mut state = match lock.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                state.0 = true;
                cvar.notify_all();
                while !state.1 {
                    state = match cvar.wait(state) {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
            }

            if self.fail_first_n > 0 {
                self.fail_first_n -= 1;
                self.sim.inject_next_error("simulated unplug");
            }
            self.sim.send_update(update)?;
            if let Ok(mut guard) = self.recorded.lock() {
                guard.push(update.clone());
            }
            self.send_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn is_connected(&self) -> bool {
            self.sim.is_connected()
        }

        fn disconnect(&mut self) {
            self.sim.disconnect();
        }
    }

    /// Creates a minimal `TerminalBridgeUpdate` fixture for worker tests.
    fn sample_update(state: OwOAvatarState, subtitle: &str) -> TerminalBridgeUpdate {
        TerminalBridgeUpdate {
            state,
            subtitle: subtitle.to_string(),
            duration_ms: 0,
            foley: if state == OwOAvatarState::Alert {
                Some(OwOFoleyClip::ToneAlert)
            } else {
                None
            },
            rgb_hex: "#E3B341",
        }
    }

    #[test]
    fn disabled_config_returns_none_and_spawns_zero_worker_threads() {
        let default_cfg = TerminalBridgeConfig::default();
        assert!(!default_cfg.enabled);
        assert!(TerminalBridgeWorker::start_if_enabled(default_cfg.clone()).is_none());
        assert!(
            TerminalBridgeWorker::start_with_port(
                default_cfg.clone(),
                Box::new(SimTerminalBridge::new(default_cfg)),
            )
            .is_none()
        );
    }

    #[test]
    fn enabled_worker_runs_on_utility_qos_and_coalesces_burst_to_latest() -> Result<(), CoreError> {
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let recorded = Arc::new(Mutex::new(Vec::<TerminalBridgeUpdate>::new()));
        let send_count = Arc::new(AtomicUsize::new(0));
        #[cfg(target_os = "macos")]
        let observed_qos = Arc::new(Mutex::new(Vec::<Option<ThreadQosClass>>::new()));

        let config = TerminalBridgeConfig {
            enabled: true,
            debounce_ms: 0,
            ..TerminalBridgeConfig::default()
        };
        let port = InstrumentedPort {
            sim: SimTerminalBridge::new(config.clone()),
            send_count: Arc::clone(&send_count),
            recorded: Arc::clone(&recorded),
            #[cfg(target_os = "macos")]
            observed_qos: Arc::clone(&observed_qos),
            gate: Some(Arc::clone(&gate)),
            fail_first_n: 0,
            panic_on_subtitle: None,
        };

        let mut worker = TerminalBridgeWorker::start_with_port(config, Box::new(port))
            .ok_or_else(|| CoreError::backend("test", "expected enabled worker"))?;
        worker.publish(sample_update(OwOAvatarState::Working, "first"));

        {
            let (lock, cvar) = &*gate;
            let mut state = lock
                .lock()
                .map_err(|_| CoreError::backend("lock gate", "poisoned"))?;
            let timeout = Duration::from_secs(2);
            while !state.0 {
                let (next, wait_res) = cvar
                    .wait_timeout(state, timeout)
                    .map_err(|_| CoreError::backend("wait gate", "poisoned"))?;
                state = next;
                if wait_res.timed_out() && !state.0 {
                    return Err(CoreError::backend(
                        "test",
                        "worker did not begin first send",
                    ));
                }
            }
            for idx in 2..=40 {
                worker.publish(sample_update(OwOAvatarState::Working, &format!("v{idx}")));
            }
            worker.publish(TerminalBridgeUpdate {
                state: OwOAvatarState::Alert,
                subtitle: "1 error".to_string(),
                duration_ms: 0,
                foley: Some(OwOFoleyClip::ToneAlert),
                rgb_hex: "#FF6A5C",
            });
            worker.publish(TerminalBridgeUpdate {
                state: OwOAvatarState::Alert,
                subtitle: "2 errors".to_string(),
                duration_ms: 0,
                foley: None,
                rgb_hex: "#FF6A5C",
            });
            state.1 = true;
            cvar.notify_all();
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while send_count.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        worker.shutdown_and_join();

        let sent = recorded
            .lock()
            .map_err(|_| CoreError::backend("lock recorded", "poisoned"))?
            .clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].subtitle, "first");
        assert_eq!(sent[1].subtitle, "2 errors");
        assert_eq!(sent[1].foley, Some(OwOFoleyClip::ToneAlert));

        #[cfg(target_os = "macos")]
        {
            let qoses = observed_qos
                .lock()
                .map_err(|_| CoreError::backend("lock qos", "poisoned"))?
                .clone();
            assert_eq!(
                qoses,
                vec![Some(ThreadQosClass::Utility), Some(ThreadQosClass::Utility)]
            );
        }
        Ok(())
    }

    #[test]
    fn worker_recovers_after_disconnect_and_replays_latest_state() -> Result<(), CoreError> {
        let recorded = Arc::new(Mutex::new(Vec::<TerminalBridgeUpdate>::new()));
        let send_count = Arc::new(AtomicUsize::new(0));
        #[cfg(target_os = "macos")]
        let observed_qos = Arc::new(Mutex::new(Vec::<Option<ThreadQosClass>>::new()));

        let config = TerminalBridgeConfig {
            enabled: true,
            debounce_ms: 0,
            reconnect_initial_ms: 100,
            reconnect_max_ms: 200,
            ..TerminalBridgeConfig::default()
        };
        let port = InstrumentedPort {
            sim: SimTerminalBridge::new(config.clone()),
            send_count: Arc::clone(&send_count),
            recorded: Arc::clone(&recorded),
            #[cfg(target_os = "macos")]
            observed_qos,
            gate: None,
            fail_first_n: 1,
            panic_on_subtitle: None,
        };

        let mut worker = TerminalBridgeWorker::start_with_port(config, Box::new(port))
            .ok_or_else(|| CoreError::backend("test", "expected enabled worker"))?;
        worker.publish(sample_update(OwOAvatarState::Alert, "1 error"));

        let deadline = Instant::now() + Duration::from_secs(2);
        while send_count.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        worker.shutdown_and_join();

        let sent = recorded
            .lock()
            .map_err(|_| CoreError::backend("lock recorded", "poisoned"))?
            .clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].state, OwOAvatarState::Alert);
        Ok(())
    }

    #[test]
    fn panicking_port_is_isolated_and_shutdown_wakes_during_long_backoff() -> Result<(), CoreError>
    {
        let recorded = Arc::new(Mutex::new(Vec::<TerminalBridgeUpdate>::new()));
        let send_count = Arc::new(AtomicUsize::new(0));
        #[cfg(target_os = "macos")]
        let observed_qos = Arc::new(Mutex::new(Vec::<Option<ThreadQosClass>>::new()));

        let config = TerminalBridgeConfig {
            enabled: true,
            debounce_ms: 0,
            reconnect_initial_ms: 30_000,
            reconnect_max_ms: 60_000,
            ..TerminalBridgeConfig::default()
        };
        let port = InstrumentedPort {
            sim: SimTerminalBridge::new(config.clone()),
            send_count: Arc::clone(&send_count),
            recorded: Arc::clone(&recorded),
            #[cfg(target_os = "macos")]
            observed_qos,
            gate: None,
            fail_first_n: 0,
            panic_on_subtitle: Some("boom"),
        };

        let mut worker = TerminalBridgeWorker::start_with_port(config, Box::new(port))
            .ok_or_else(|| CoreError::backend("test", "expected enabled worker"))?;
        worker.publish(sample_update(OwOAvatarState::Working, "boom"));
        std::thread::sleep(Duration::from_millis(30));
        worker.publish(sample_update(OwOAvatarState::Idle, "Ready"));

        let deadline = Instant::now() + Duration::from_secs(2);
        while send_count.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let started_shutdown = Instant::now();
        worker.shutdown_and_join();
        assert!(started_shutdown.elapsed() < Duration::from_secs(1));

        let sent = recorded
            .lock()
            .map_err(|_| CoreError::backend("lock recorded", "poisoned"))?
            .clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].subtitle, "Ready");
        Ok(())
    }
}
