//! Coalescing Apple Silicon E-core (`QOS_CLASS_UTILITY`) background atomic persistence worker.
//!
//! Offloads `write_text_file_atomic` (`0o600`, `sync_all`, `rename`) off the GPUI main P-core
//! thread using latest-wins per-path slots and a synchronous `flush_and_join()` durability barrier.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use owo_mux_core::{AssetFileChange, write_text_file_atomic};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// OS thread name assigned to the coalescing persistence background worker (`PROG-051`).
const PERSISTENCE_WORKER_THREAD_NAME: &str = "owo-mux-persist";

/// Callback type performing one atomic UTF-8 file write for `PersistenceWorker`.
pub(crate) type AtomicWriterFn =
    dyn Fn(&Path, &str) -> Result<(), (String, std::io::Error)> + Send + Sync + 'static;

/// One pending disk operation for a path.
enum PendingOp {
    /// Atomic UTF-8 write through the worker's writer.
    Write(String),
    /// Asset file or directory change applied with `AssetFileChange::apply`.
    Change(AssetFileChange),
}

/// Shared queue state synchronized between UI producers and the single E-core writer thread.
#[derive(Default)]
struct WorkerState {
    /// Latest-wins pending operations keyed by destination file or directory path.
    pending: BTreeMap<PathBuf, PendingOp>,
    /// Signals the background worker to drain remaining entries and exit cleanly.
    shutdown: bool,
}

/// RAII guard marking the worker shut down on any exit path so future `enqueue` calls degrade to synchronous writes (`RULE-025`).
struct WorkerExitGuard {
    state: Arc<(Mutex<WorkerState>, Condvar)>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock_state(lock);
        guard.shutdown = true;
        cvar.notify_all();
    }
}

/// Coalescing background atomic file writer running on `ThreadQosClass::Utility`.
///
/// Repeated `enqueue(path, payload)` calls for the same target path overwrite the pending slot
/// (latest-wins), keeping APFS `F_FULLFSYNC` off the GPUI main P-core thread while guaranteeing
/// durability via `flush_and_join()` on `Cmd+Q` and `Drop`.
pub(crate) struct PersistenceWorker {
    state: Arc<(Mutex<WorkerState>, Condvar)>,
    writer: Arc<AtomicWriterFn>,
    thread: Option<JoinHandle<()>>,
}

impl Default for PersistenceWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl PersistenceWorker {
    /// Creates a new coalescing E-core persistence worker backed by `owo_mux_core::write_text_file_atomic`.
    pub(crate) fn new() -> Self {
        Self::with_writer_arc(Arc::new(write_text_file_atomic))
    }

    /// Creates a coalescing E-core persistence worker with an injected writer seam for deterministic tests (`PROG-038`).
    #[cfg(test)]
    pub(crate) fn with_writer(writer: Box<AtomicWriterFn>) -> Self {
        Self::with_writer_arc(Arc::from(writer))
    }

    /// Starts the background `QOS_CLASS_UTILITY` writer thread, falling back to synchronous writes if thread spawn fails (`RULE-025`).
    fn with_writer_arc(writer: Arc<AtomicWriterFn>) -> Self {
        let state = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
        let thread_state = Arc::clone(&state);
        let thread_writer = Arc::clone(&writer);
        let thread = match thread::Builder::new()
            .name(PERSISTENCE_WORKER_THREAD_NAME.into())
            .spawn(move || run_worker_loop(thread_state, thread_writer))
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "persistence_worker", None, None, &format!("owo-mux failed to spawn persistence worker thread: {err}; falling back to synchronous writes"));
                let mut guard = lock_state(&state.0);
                guard.shutdown = true;
                None
            }
        };
        Self {
            state,
            writer,
            thread,
        }
    }

    /// Enqueues a latest-wins atomic write of `payload` to `path` without blocking the caller on disk I/O.
    ///
    /// If the worker has already been shut down (or failed to spawn), performs the atomic write
    /// synchronously so shutdown persistence never loses data (`RULE-025`).
    pub(crate) fn enqueue(&self, path: PathBuf, payload: String) {
        self.enqueue_op(path, PendingOp::Write(payload));
    }

    /// Enqueues a latest-wins asset file or directory change, replacing any change still pending for the same path.
    pub(crate) fn enqueue_change(&self, change: AssetFileChange) {
        self.enqueue_op(change.path().to_path_buf(), PendingOp::Change(change));
    }

    /// Queues `op` for `path`, or applies it synchronously once the worker is shut down (`RULE-025`).
    fn enqueue_op(&self, path: PathBuf, op: PendingOp) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock_state(lock);
        if guard.shutdown {
            drop(guard);
            apply_and_log(&*self.writer, &path, &op);
            return;
        }
        guard.pending.insert(path, op);
        cvar.notify_one();
    }

    /// Synchronously drains all queued writes and joins the background writer thread (`RULE-025`).
    ///
    /// Safe and idempotent to call multiple times (for example from both `on_app_quit` and `Drop`).
    pub(crate) fn flush_and_join(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock_state(lock);
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "persistence_worker", None, None, "owo-mux persistence worker thread panicked during shutdown");
        }
        let remaining = std::mem::take(&mut lock_state(&self.state.0).pending);
        for (path, op) in remaining {
            apply_and_log(&*self.writer, &path, &op);
        }
    }
}

impl Drop for PersistenceWorker {
    fn drop(&mut self) {
        self.flush_and_join();
    }
}

/// Acquires `lock`, recovering cleanly if a prior holder panicked (`RULE-025`).
fn lock_state(lock: &Mutex<WorkerState>) -> MutexGuard<'_, WorkerState> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Applies `op` for `path`, logging any I/O failure to stderr without aborting (`RULE-025`).
fn apply_and_log(writer: &AtomicWriterFn, path: &Path, op: &PendingOp) {
    let result = match op {
        PendingOp::Write(payload) => {
            writer(path, payload).map_err(|(context, err)| format!("{context}: {err}"))
        }
        PendingOp::Change(change) => change.apply().map_err(|err| err.to_string()),
    };
    if let Err(err) = result {
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "persistence_worker", None, None, &format!("owo-mux failed to persist {} ({err})", path.display()));
    }
}

/// Background E-core loop draining full dirty batches of latest-wins write or remove slots until shutdown and queue empty.
fn run_worker_loop(state: Arc<(Mutex<WorkerState>, Condvar)>, writer: Arc<AtomicWriterFn>) {
    let _exit_guard = WorkerExitGuard {
        state: Arc::clone(&state),
    };
    apply_thread_qos(ThreadQosClass::Utility);
    let (lock, cvar) = &*state;
    loop {
        let batch = {
            let mut guard = lock_state(lock);
            while guard.pending.is_empty() && !guard.shutdown {
                guard = match cvar.wait(guard) {
                    Ok(next) => next,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if !guard.pending.is_empty() {
                std::mem::take(&mut guard.pending)
            } else if guard.shutdown {
                break;
            } else {
                continue;
            }
        };
        for (path, op) in batch {
            if catch_unwind(AssertUnwindSafe(|| {
                apply_and_log(&*writer, &path, &op);
            }))
            .is_err()
            {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "persistence_worker", None, None, &format!("owo-mux persistence writer panicked while saving {}; continuing",
                    path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    use owo_mux_core::{
        AssetFileChange, AssetRegistry, CoreError, CustomBuddyFrameInput, CustomBuddyState,
    };

    use super::PersistenceWorker;
    #[cfg(target_os = "macos")]
    use crate::macos_qos::{ThreadQosClass, current_thread_qos};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn new(label: &str) -> Result<Self, CoreError> {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "owo-mux-persist-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path)
                .map_err(|err| CoreError::backend("create temp test dir", err.to_string()))?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn latest_wins_coalescing_drops_intermediate_payloads_and_runs_at_utility_qos()
    -> Result<(), CoreError> {
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let recorded = Arc::new(Mutex::new(Vec::<(PathBuf, String)>::new()));
        #[cfg(target_os = "macos")]
        let observed_qos = Arc::new(Mutex::new(Vec::<Option<ThreadQosClass>>::new()));

        let gate_for_writer = Arc::clone(&gate);
        let recorded_for_writer = Arc::clone(&recorded);
        #[cfg(target_os = "macos")]
        let qos_for_writer = Arc::clone(&observed_qos);

        let mut worker = PersistenceWorker::with_writer(Box::new(move |path, payload| {
            #[cfg(target_os = "macos")]
            if let Ok(mut guard) = qos_for_writer.lock() {
                guard.push(current_thread_qos());
            }
            if payload == "v1" {
                let (lock, cvar) = &*gate_for_writer;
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
            if let Ok(mut guard) = recorded_for_writer.lock() {
                guard.push((path.to_path_buf(), payload.to_string()));
            }
            Ok(())
        }));

        let target = PathBuf::from("/virtual/sessions.json");
        worker.enqueue(target.clone(), "v1".to_string());

        {
            let (lock, cvar) = &*gate;
            let mut state = lock
                .lock()
                .map_err(|_| CoreError::backend("lock gate", "poisoned"))?;
            let timeout = std::time::Duration::from_secs(2);
            while !state.0 {
                let (next, wait_res) = cvar
                    .wait_timeout(state, timeout)
                    .map_err(|_| CoreError::backend("wait gate", "poisoned"))?;
                state = next;
                if wait_res.timed_out() && !state.0 {
                    return Err(CoreError::backend(
                        "wait for worker start",
                        "worker did not begin first write within 2s",
                    ));
                }
            }
            for version in 2..=50 {
                worker.enqueue(target.clone(), format!("v{version}"));
            }
            state.1 = true;
            cvar.notify_all();
        }

        worker.flush_and_join();

        let writes = recorded
            .lock()
            .map_err(|_| CoreError::backend("lock recorded", "poisoned"))?
            .clone();
        assert_eq!(
            writes,
            vec![
                (target.clone(), "v1".to_string()),
                (target, "v50".to_string()),
            ]
        );

        #[cfg(target_os = "macos")]
        {
            let qoses = observed_qos
                .lock()
                .map_err(|_| CoreError::backend("lock observed_qos", "poisoned"))?
                .clone();
            assert_eq!(
                qoses,
                vec![Some(ThreadQosClass::Utility), Some(ThreadQosClass::Utility)]
            );
        }
        Ok(())
    }

    #[test]
    fn per_file_isolation_persists_all_target_files_with_0600_mode_and_no_temp_files()
    -> Result<(), CoreError> {
        let dir = TempTestDir::new("isolation")?;
        let sessions_path = dir.path().join("sessions.json");
        let settings_path = dir.path().join("settings.json");
        let ambient_path = dir.path().join("ambient.json");
        let history_path = dir.path().join("session-history.json");

        let mut worker = PersistenceWorker::new();
        worker.enqueue(sessions_path.clone(), "{\"sessions\":1}\n".into());
        worker.enqueue(settings_path.clone(), "{\"font\":13}\n".into());
        worker.enqueue(ambient_path.clone(), "{\"preset\":\"aurora\"}\n".into());
        worker.enqueue(history_path.clone(), "{\"entries\":[]}\n".into());
        worker.enqueue(sessions_path.clone(), "{\"sessions\":2}\n".into());
        worker.enqueue(settings_path.clone(), "{\"font\":15}\n".into());
        worker.flush_and_join();

        assert_eq!(
            fs::read_to_string(&sessions_path)
                .map_err(|err| CoreError::backend("read sessions", err.to_string()))?,
            "{\"sessions\":2}\n"
        );
        assert_eq!(
            fs::read_to_string(&settings_path)
                .map_err(|err| CoreError::backend("read settings", err.to_string()))?,
            "{\"font\":15}\n"
        );
        assert_eq!(
            fs::read_to_string(&ambient_path)
                .map_err(|err| CoreError::backend("read ambient", err.to_string()))?,
            "{\"preset\":\"aurora\"}\n"
        );
        assert_eq!(
            fs::read_to_string(&history_path)
                .map_err(|err| CoreError::backend("read history", err.to_string()))?,
            "{\"entries\":[]}\n"
        );

        #[cfg(unix)]
        for file_path in [&sessions_path, &settings_path, &ambient_path, &history_path] {
            let mode = fs::metadata(file_path)
                .map_err(|err| CoreError::backend("stat persisted file", err.to_string()))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let entries: Vec<String> = fs::read_dir(dir.path())
            .map_err(|err| CoreError::backend("read temp dir", err.to_string()))?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!entries.iter().any(|name| name.contains(".tmp.")));
        Ok(())
    }

    #[test]
    fn drop_flushes_pending_writes_synchronously_for_crash_safety() -> Result<(), CoreError> {
        let dir = TempTestDir::new("drop-barrier")?;
        let path = dir.path().join("sessions.json");
        {
            let worker = PersistenceWorker::new();
            worker.enqueue(path.clone(), "{\"dropped\":true}\n".into());
        }
        assert_eq!(
            fs::read_to_string(&path)
                .map_err(|err| CoreError::backend("read dropped file", err.to_string()))?,
            "{\"dropped\":true}\n"
        );
        Ok(())
    }

    #[test]
    fn flush_and_join_is_idempotent_and_post_shutdown_enqueue_writes_synchronously()
    -> Result<(), CoreError> {
        let dir = TempTestDir::new("post-shutdown")?;
        let path = dir.path().join("settings.json");
        let mut worker = PersistenceWorker::new();
        worker.enqueue(path.clone(), "{\"phase\":\"before\"}\n".into());
        worker.flush_and_join();
        worker.flush_and_join();
        assert_eq!(
            fs::read_to_string(&path)
                .map_err(|err| CoreError::backend("read before", err.to_string()))?,
            "{\"phase\":\"before\"}\n"
        );

        worker.enqueue(path.clone(), "{\"phase\":\"after\"}\n".into());
        assert_eq!(
            fs::read_to_string(&path)
                .map_err(|err| CoreError::backend("read after", err.to_string()))?,
            "{\"phase\":\"after\"}\n"
        );
        Ok(())
    }

    #[test]
    fn remove_after_queued_write_leaves_no_file_and_missing_remove_is_quiet()
    -> Result<(), CoreError> {
        let dir = TempTestDir::new("remove")?;
        let palette_path = dir.path().join("palette.json");
        let kept_path = dir.path().join("kept.json");
        fs::write(&kept_path, "{\"old\":true}\n")
            .map_err(|err| CoreError::backend("seed kept file", err.to_string()))?;

        let mut worker = PersistenceWorker::new();
        worker.enqueue(palette_path.clone(), "{\"id\":\"dusk\"}\n".into());
        worker.enqueue_change(AssetFileChange::Remove {
            path: palette_path.clone(),
        });
        worker.enqueue_change(AssetFileChange::Remove {
            path: dir.path().join("never-written.json"),
        });
        worker.enqueue_change(AssetFileChange::Remove {
            path: kept_path.clone(),
        });
        worker.enqueue(kept_path.clone(), "{\"new\":true}\n".into());
        worker.flush_and_join();

        assert!(!palette_path.exists());
        assert_eq!(
            fs::read_to_string(&kept_path)
                .map_err(|err| CoreError::backend("read kept file", err.to_string()))?,
            "{\"new\":true}\n"
        );
        Ok(())
    }

    /// One-frame idle Buddy, enough for `stage_buddy_sprite`.
    fn one_frame_states() -> BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>> {
        BTreeMap::from([(
            CustomBuddyState::Idle,
            vec![CustomBuddyFrameInput::Rgba {
                width: 1,
                height: 1,
                rgba: vec![10, 20, 30, 255],
            }],
        )])
    }

    #[test]
    fn buddy_dir_changes_leave_disk_to_a_busy_worker_and_keep_save_then_delete_order()
    -> Result<(), CoreError> {
        let dir = TempTestDir::new("buddy-dir")?;
        let asset_err =
            |err: owo_mux_core::AssetError| CoreError::backend("stage buddy", err.to_string());
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let started_tx = Mutex::new(started_tx);
        let release_rx = Mutex::new(release_rx);
        let mut worker = PersistenceWorker::with_writer(Box::new(move |_path, _payload| {
            let gate_err =
                |context: &str, err: String| (context.to_string(), std::io::Error::other(err));
            started_tx
                .lock()
                .map_err(|err| gate_err("lock started", err.to_string()))?
                .send(())
                .map_err(|err| gate_err("signal started", err.to_string()))?;
            release_rx
                .lock()
                .map_err(|err| gate_err("lock release", err.to_string()))?
                .recv_timeout(Duration::from_secs(10))
                .map_err(|err| gate_err("wait for release", err.to_string()))
        }));
        worker.enqueue(dir.path().join("sessions.json"), "busy".into());
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|err| CoreError::backend("wait for busy writer", err.to_string()))?;

        let mut registry = AssetRegistry::load_from_dir(dir.path()).map_err(asset_err)?;
        let (_, kept) = registry
            .stage_buddy_sprite("kept", None, None, one_frame_states())
            .map_err(asset_err)?;
        let (_, gone) = registry
            .stage_buddy_sprite("gone", None, None, one_frame_states())
            .map_err(asset_err)?;
        let (_, removal) = registry
            .stage_buddy_sprite_removal("gone")
            .map_err(asset_err)?;
        for change in [kept, gone, removal] {
            worker.enqueue_change(
                change.ok_or_else(|| CoreError::backend("stage buddy", "no change"))?,
            );
        }
        assert!(
            !dir.path().join("buddies").exists(),
            "staging and enqueueing must leave every directory write to the worker"
        );

        release_tx
            .send(())
            .map_err(|err| CoreError::backend("release busy writer", err.to_string()))?;
        worker.flush_and_join();
        assert!(dir.path().join("buddies/kept/manifest.json").is_file());
        assert!(dir.path().join("buddies/kept/idle_0.rgba").is_file());
        assert!(
            !dir.path().join("buddies/gone").exists(),
            "a delete queued after a save of the same Buddy must win"
        );
        Ok(())
    }

    #[test]
    fn unwritable_path_does_not_wedge_subsequent_writes() -> Result<(), CoreError> {
        let dir = TempTestDir::new("unwritable")?;
        let blocker_file = dir.path().join("not-a-directory");
        fs::write(&blocker_file, "blocker")
            .map_err(|err| CoreError::backend("create blocker file", err.to_string()))?;
        let invalid_path = blocker_file.join("impossible.json");
        let valid_path = dir.path().join("valid.json");

        let mut worker = PersistenceWorker::new();
        worker.enqueue(invalid_path.clone(), "{\"bad\":true}\n".into());
        worker.enqueue(valid_path.clone(), "{\"ok\":true}\n".into());
        worker.flush_and_join();

        assert!(!invalid_path.exists());
        assert_eq!(
            fs::read_to_string(&valid_path)
                .map_err(|err| CoreError::backend("read valid file", err.to_string()))?,
            "{\"ok\":true}\n"
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "intentionally triggers a writer panic to verify worker loop recovery"
    )]
    fn panicking_writer_does_not_kill_worker_or_drop_subsequent_writes() -> Result<(), CoreError> {
        let recorded = Arc::new(Mutex::new(Vec::<(PathBuf, String)>::new()));
        let recorded_for_writer = Arc::clone(&recorded);
        let mut worker = PersistenceWorker::with_writer(Box::new(move |path, payload| {
            if payload == "boom" {
                std::panic::panic_any("expected writer panic");
            }
            if let Ok(mut guard) = recorded_for_writer.lock() {
                guard.push((path.to_path_buf(), payload.to_string()));
            }
            Ok(())
        }));

        let bad_path = PathBuf::from("/virtual/a-panic.json");
        let good_path = PathBuf::from("/virtual/z-good.json");
        worker.enqueue(bad_path, "boom".into());
        worker.enqueue(good_path.clone(), "ok".into());
        worker.flush_and_join();

        let writes = recorded
            .lock()
            .map_err(|_| CoreError::backend("lock recorded", "poisoned"))?
            .clone();
        assert_eq!(writes, vec![(good_path, "ok".to_string())]);
        Ok(())
    }
}
