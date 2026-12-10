//! Serial background pasteboard writer keeping `NSPasteboard` IPC off the GPUI main thread.
//!
//! Copy-on-select and OSC 52 writes land in one latest-wins slot drained by a `QOS_CLASS_USER_INITIATED`
//! thread; `flush()` lets a paste wait for an in-flight copy so copy-then-paste keeps its order.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// OS thread name assigned to the pasteboard writer (`PROG-051`).
const CLIPBOARD_WRITER_THREAD_NAME: &str = "owo-mux-clipboard";
/// Longest a paste waits for an in-flight copy before reading the pasteboard anyway.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

/// Callback type performing one plain-text pasteboard write for `ClipboardWriter`.
type ClipboardWriteFn = dyn Fn(&str) + Send + Sync + 'static;

/// Slot shared between the UI thread and the writer thread.
#[derive(Default)]
struct WriterState {
    /// Latest text waiting to be written; older unwritten text is dropped.
    pending: Option<String>,
    /// `true` while the writer thread is inside a pasteboard write.
    writing: bool,
    /// Tells the writer thread to drain the slot and exit.
    shutdown: bool,
}

/// Latest-wins background writer for the macOS general pasteboard.
pub(crate) struct ClipboardWriter {
    state: Arc<(Mutex<WriterState>, Condvar)>,
    writer: Arc<ClipboardWriteFn>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardWriter {
    /// Starts a writer backed by the macOS general pasteboard.
    pub(crate) fn new() -> Self {
        Self::with_writer_arc(Arc::new(write_general_pasteboard))
    }

    /// Starts a writer with an injected write seam for deterministic tests (`PROG-038`).
    #[cfg(test)]
    fn with_writer(writer: Box<ClipboardWriteFn>) -> Self {
        Self::with_writer_arc(Arc::from(writer))
    }

    /// Spawns the writer thread, falling back to synchronous writes if the spawn fails (`RULE-025`).
    fn with_writer_arc(writer: Arc<ClipboardWriteFn>) -> Self {
        let state = Arc::new((Mutex::new(WriterState::default()), Condvar::new()));
        let thread_state = Arc::clone(&state);
        let thread_writer = Arc::clone(&writer);
        let thread = match thread::Builder::new()
            .name(CLIPBOARD_WRITER_THREAD_NAME.into())
            .spawn(move || run_writer_loop(&thread_state, &*thread_writer))
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "clipboard_writer", None, None, &format!("owo-mux failed to spawn clipboard writer thread: {err}; falling back to synchronous writes"));
                lock_state(&state.0).shutdown = true;
                None
            }
        };
        Self {
            state,
            writer,
            thread,
        }
    }

    /// Queues `text` for the pasteboard without waiting on it.
    pub(crate) fn write(&self, text: String) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock_state(lock);
        if guard.shutdown {
            drop(guard);
            (self.writer)(&text);
            return;
        }
        guard.pending = Some(text);
        cvar.notify_all();
    }

    /// Waits, at most `FLUSH_TIMEOUT`, until every queued write has reached the pasteboard; call before reading it.
    pub(crate) fn flush(&self) {
        let (lock, cvar) = &*self.state;
        let guard = lock_state(lock);
        let waited = cvar.wait_timeout_while(guard, FLUSH_TIMEOUT, |state| {
            !state.shutdown && (state.pending.is_some() || state.writing)
        });
        if waited.is_ok_and(|(_, result)| result.timed_out()) {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "clipboard_writer", None, None, &format!("owo-mux clipboard write still in flight after {FLUSH_TIMEOUT:?}; reading the pasteboard anyway"));
        }
    }
}

impl Drop for ClipboardWriter {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            lock_state(lock).shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "clipboard_writer", None, None, "owo-mux clipboard writer thread panicked during shutdown");
        }
    }
}

/// Acquires `lock`, recovering cleanly if a prior holder panicked (`RULE-025`).
fn lock_state(lock: &Mutex<WriterState>) -> MutexGuard<'_, WriterState> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Writer thread: writes the latest queued text until shutdown with an empty slot.
fn run_writer_loop(state: &(Mutex<WriterState>, Condvar), writer: &ClipboardWriteFn) {
    apply_thread_qos(ThreadQosClass::UserInitiated);
    let (lock, cvar) = state;
    loop {
        let text = {
            let mut guard = lock_state(lock);
            while guard.pending.is_none() && !guard.shutdown {
                guard = match cvar.wait(guard) {
                    Ok(next) => next,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            let Some(text) = guard.pending.take() else {
                break;
            };
            guard.writing = true;
            text
        };
        if catch_unwind(AssertUnwindSafe(|| writer(&text))).is_err() {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "clipboard_writer", None, None, "owo-mux clipboard writer panicked; continuing");
        }
        lock_state(lock).writing = false;
        cvar.notify_all();
    }
}

/// Replaces the general pasteboard contents with `text` as `NSPasteboardTypeString`.
///
/// `NSPasteboard` is not main-thread-only; the autorelease pool frees objects on this non-AppKit thread.
#[cfg(target_os = "macos")]
fn write_general_pasteboard(text: &str) {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::NSString;

    objc2::rc::autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit constant valid for the process lifetime.
        let string_type = unsafe { NSPasteboardTypeString };
        if !pasteboard.setString_forType(&NSString::from_str(text), string_type) {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "clipboard_writer", None, None, &format!("owo-mux failed to write {} bytes to the pasteboard",
                text.len()));
        }
    });
}

/// Non-macOS builds have no pasteboard; the write is logged and dropped.
#[cfg(not(target_os = "macos"))]
fn write_general_pasteboard(text: &str) {
    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "clipboard_writer", None, None, &format!("owo-mux clipboard writes need macOS; dropped {} bytes",
        text.len()));
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use owo_mux_core::CoreError;

    use super::ClipboardWriter;

    /// Locks the shared recording, mapping poison to a test error (`RULE-025`).
    fn recorded(writes: &Mutex<Vec<String>>) -> Result<Vec<String>, CoreError> {
        writes
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| CoreError::backend("lock recorded writes", "poisoned"))
    }

    #[test]
    fn write_returns_before_the_pasteboard_write_and_flush_waits_for_latest_text()
    -> Result<(), CoreError> {
        let writes = Arc::new(Mutex::new(Vec::<String>::new()));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let writes_for_writer = Arc::clone(&writes);
        let writer = ClipboardWriter::with_writer(Box::new(move |text| {
            if text == "first" {
                let _ = entered_tx.send(());
                if let Ok(rx) = release_rx.lock() {
                    let _ = rx.recv();
                }
            }
            if let Ok(mut guard) = writes_for_writer.lock() {
                guard.push(text.to_string());
            }
        }));

        writer.write("first".into());
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("wait for first write", err.to_string()))?;
        writer.write("second".into());
        writer.write("third".into());
        assert!(recorded(&writes)?.is_empty());

        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            let _ = release_tx.send(());
        });
        writer.flush();
        assert_eq!(recorded(&writes)?, vec!["first", "third"]);
        releaser
            .join()
            .map_err(|_| CoreError::backend("join releaser", "panicked"))?;
        Ok(())
    }

    #[test]
    fn drop_drains_the_queued_text_and_flush_on_idle_writer_returns() -> Result<(), CoreError> {
        let writes = Arc::new(Mutex::new(Vec::<String>::new()));
        let writes_for_writer = Arc::clone(&writes);
        {
            let writer = ClipboardWriter::with_writer(Box::new(move |text| {
                if let Ok(mut guard) = writes_for_writer.lock() {
                    guard.push(text.to_string());
                }
            }));
            writer.flush();
            writer.write("kept".into());
        }
        assert_eq!(recorded(&writes)?, vec!["kept"]);
        Ok(())
    }
}
