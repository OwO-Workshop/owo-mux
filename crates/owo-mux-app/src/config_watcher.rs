//! Pillar 1 `QOS_CLASS_UTILITY` `kqueue` (`EVFILT_VNODE`) watcher for `~/.config/owo/{owo.toml,mux.toml,mcp-policy.toml}`.
//!
//! Watches both the directory vnode (for creations and atomic renames) and the individual config file
//! vnodes (for in-place writes), blocking with zero wakeups while idle (0% idle CPU) and waking
//! immediately via `EVFILT_USER` on `Drop`. Deduplicates against `owod` via `(file, blake3)`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use owo_mux_core::{
    MCP_POLICY_FILENAME, MUX_CONFIG_FILE_NAME, OWO_SHARED_CONFIG_FILE_NAME,
    find_active_ghostty_config_path, load_ghostty_config_snapshot,
    read_config_file_blake3_bounded,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};
use crate::owod_client::EchoSuppressor;

/// Config filenames watched inside `~/.config/owo/`.
const WATCHED_CONFIG_FILES: [&str; 3] = [
    OWO_SHARED_CONFIG_FILE_NAME,
    MUX_CONFIG_FILE_NAME,
    MCP_POLICY_FILENAME,
];
/// Synthetic `ConfigReloadEvent::file` identifier emitted by `GhosttyConfigWatcher`.
pub const GHOSTTY_CONFIG_RELOAD_KEY: &str = "ghostty-config";

/// Non-echo config change event emitted by `owod` or the standalone `kqueue` watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigReloadEvent {
    pub file: String,
    pub blake3: String,
}

/// Callback invoked whenever a non-echo `owo.toml`, `mux.toml`, or `mcp-policy.toml` change is observed.
pub type ConfigReloadCallback = Arc<dyn Fn(ConfigReloadEvent) + Send + Sync>;

/// Owned background `QOS_CLASS_UTILITY` `kqueue` (`EVFILT_VNODE`) watcher on `~/.config/owo/`.
pub struct ConfigDirWatcher {
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    kq_fd: Arc<std::os::fd::OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigDirWatcher {
    /// Registers `kqueue` watchers, seeds `echo_suppressor`, and spawns the watcher thread.
    pub fn spawn(
        config_dir: PathBuf,
        echo_suppressor: Arc<Mutex<EchoSuppressor>>,
        on_reload: ConfigReloadCallback,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);

        #[cfg(target_os = "macos")]
        {
            let kq = Arc::new(macos_kq::create_kqueue()?);
            macos_kq::register_stop_event(&kq)?;
            let mut watched = macos_kq::WatchedDescriptors::new();
            watched.refresh(&kq, &config_dir);
            seed_initial_hashes(&config_dir, &echo_suppressor);
            let thread_kq = Arc::clone(&kq);
            let thread = thread::Builder::new()
                .name("owo-mux-config-kqueue".into())
                .spawn(move || {
                    apply_thread_qos(ThreadQosClass::Utility);
                    macos_kq::run_kqueue_loop(
                        &thread_kq,
                        watched,
                        &config_dir,
                        &echo_suppressor,
                        &on_reload,
                        &thread_stop,
                    );
                })
                .map_err(|err| format!("failed to spawn config kqueue watcher thread: {err}"))?;
            Ok(Self {
                stop,
                kq_fd: kq,
                thread: Some(thread),
            })
        }

        #[cfg(not(target_os = "macos"))]
        {
            seed_initial_hashes(&config_dir, &echo_suppressor);
            let thread = thread::Builder::new()
                .name("owo-mux-config-watch".into())
                .spawn(move || {
                    apply_thread_qos(ThreadQosClass::Utility);
                    fallback::run_fallback_loop(
                        &config_dir,
                        &echo_suppressor,
                        &on_reload,
                        &thread_stop,
                    );
                })
                .map_err(|err| format!("failed to spawn config watcher thread: {err}"))?;
            Ok(Self {
                stop,
                thread: Some(thread),
            })
        }
    }
}

impl Drop for ConfigDirWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        macos_kq::trigger_stop_event(&self.kq_fd);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Owned background `QOS_CLASS_UTILITY` `kqueue` (`EVFILT_VNODE`) watcher for Ghostty config files,
/// symlink parent directories, canonical target vnodes, and `config-file` includes.
pub struct GhosttyConfigWatcher {
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    kq_fd: Arc<std::os::fd::OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl GhosttyConfigWatcher {
    /// Registers `kqueue` watchers across `candidate_paths` (e.g. `~/.config/ghostty/config`),
    /// their symlink parent directories, and canonical target/include vnodes.
    pub fn spawn(
        candidate_paths: Vec<PathBuf>,
        on_reload: ConfigReloadCallback,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);

        #[cfg(target_os = "macos")]
        {
            let kq = Arc::new(macos_kq::create_kqueue()?);
            macos_kq::register_stop_event(&kq)?;
            let mut watched = macos_kq::WatchedGhosttyDescriptors::new();
            let initial_state = inspect_ghostty_watch_state(&candidate_paths);
            watched.refresh(&kq, &initial_state.watch_dirs, &initial_state.watch_files);
            let initial_digest = initial_state.combined_blake3.unwrap_or_default();
            let thread_kq = Arc::clone(&kq);
            let thread = thread::Builder::new()
                .name("owo-mux-ghostty-kqueue".into())
                .spawn(move || {
                    apply_thread_qos(ThreadQosClass::Utility);
                    macos_kq::run_ghostty_kqueue_loop(
                        &thread_kq,
                        watched,
                        &candidate_paths,
                        initial_digest,
                        &on_reload,
                        &thread_stop,
                    );
                })
                .map_err(|err| format!("failed to spawn ghostty kqueue watcher thread: {err}"))?;
            Ok(Self {
                stop,
                kq_fd: kq,
                thread: Some(thread),
            })
        }

        #[cfg(not(target_os = "macos"))]
        {
            let initial_digest = inspect_ghostty_watch_state(&candidate_paths)
                .combined_blake3
                .unwrap_or_default();
            let thread = thread::Builder::new()
                .name("owo-mux-ghostty-watch".into())
                .spawn(move || {
                    apply_thread_qos(ThreadQosClass::Utility);
                    fallback::run_ghostty_fallback_loop(
                        &candidate_paths,
                        initial_digest,
                        &on_reload,
                        &thread_stop,
                    );
                })
                .map_err(|err| format!("failed to spawn ghostty watcher thread: {err}"))?;
            Ok(Self {
                stop,
                thread: Some(thread),
            })
        }
    }
}

impl Drop for GhosttyConfigWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        macos_kq::trigger_stop_event(&self.kq_fd);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct GhosttyWatchState {
    /// `Some("")` when no config file exists, `Some(hex)` on clean load, `None` on transient read error.
    combined_blake3: Option<String>,
    watch_dirs: Vec<PathBuf>,
    watch_files: Vec<PathBuf>,
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

fn nearest_existing_dir_following_symlinks(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(dir) = current {
        if fs::metadata(dir).is_ok_and(|meta| meta.file_type().is_dir()) {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

fn record_watch_dir_and_symlink_parent(watch_dirs: &mut Vec<PathBuf>, parent: &Path) {
    if let Some(dir) = nearest_existing_dir_following_symlinks(parent) {
        push_unique_path(watch_dirs, dir);
    }
    if fs::symlink_metadata(parent).is_ok_and(|meta| meta.file_type().is_symlink())
        && let Some(grandparent) = parent.parent()
        && let Some(dir) = nearest_existing_dir_following_symlinks(grandparent)
    {
        push_unique_path(watch_dirs, dir);
    }
}

fn inspect_ghostty_watch_state(candidate_paths: &[PathBuf]) -> GhosttyWatchState {
    let mut watch_dirs = Vec::new();
    let mut watch_files = Vec::new();

    for candidate in candidate_paths {
        if let Some(parent) = candidate.parent() {
            record_watch_dir_and_symlink_parent(&mut watch_dirs, parent);
        }
    }

    let Some(active_path) = find_active_ghostty_config_path(candidate_paths) else {
        return GhosttyWatchState {
            combined_blake3: Some(String::new()),
            watch_dirs,
            watch_files,
        };
    };

    match load_ghostty_config_snapshot(active_path) {
        Ok(snapshot) => {
            for p in &snapshot.watch_paths {
                if let Some(parent) = p.parent() {
                    record_watch_dir_and_symlink_parent(&mut watch_dirs, parent);
                }
                if let Ok(canonical) = fs::canonicalize(p) {
                    if let Some(parent) = canonical.parent()
                        && let Some(dir) = nearest_existing_dir_following_symlinks(parent)
                    {
                        push_unique_path(&mut watch_dirs, dir);
                    }
                    if fs::metadata(&canonical).is_ok_and(|meta| meta.file_type().is_file()) {
                        push_unique_path(&mut watch_files, canonical);
                    }
                }
            }
            GhosttyWatchState {
                combined_blake3: Some(snapshot.combined_blake3),
                watch_dirs,
                watch_files,
            }
        }
        Err(_) => {
            if let Ok(canonical) = fs::canonicalize(active_path) {
                if let Some(parent) = canonical.parent()
                    && let Some(dir) = nearest_existing_dir_following_symlinks(parent)
                {
                    push_unique_path(&mut watch_dirs, dir);
                }
                if fs::metadata(&canonical).is_ok_and(|meta| meta.file_type().is_file()) {
                    push_unique_path(&mut watch_files, canonical);
                }
            }
            GhosttyWatchState {
                combined_blake3: None,
                watch_dirs,
                watch_files,
            }
        }
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn mcp_policy_file_has_safe_mode(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).is_ok_and(|meta| {
            !meta.file_type().is_symlink()
                && meta.file_type().is_file()
                && (meta.permissions().mode() & 0o077) == 0
        })
    }
    #[cfg(not(unix))]
    {
        fs::symlink_metadata(path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
    }
}

fn seed_initial_hashes(config_dir: &Path, echo_suppressor: &Arc<Mutex<EchoSuppressor>>) {
    if !is_real_dir(config_dir) {
        return;
    }
    for file_name in WATCHED_CONFIG_FILES {
        let path = config_dir.join(file_name);
        match read_config_file_blake3_bounded(&path) {
            Ok(Some(digest)) => {
                let effective = if file_name == MCP_POLICY_FILENAME
                    && !mcp_policy_file_has_safe_mode(&path)
                {
                    "invalid"
                } else {
                    digest.as_str()
                };
                if let Ok(mut sup) = echo_suppressor.lock() {
                    sup.record_local_hash(file_name, effective);
                }
            }
            Ok(None) if file_name == MCP_POLICY_FILENAME => {
                if let Ok(mut sup) = echo_suppressor.lock() {
                    sup.record_local_hash(file_name, "missing");
                }
            }
            Err(_) if file_name == MCP_POLICY_FILENAME => {
                if let Ok(mut sup) = echo_suppressor.lock() {
                    sup.record_local_hash(file_name, "invalid");
                }
            }
            Ok(None) | Err(_) => {}
        }
    }
}

fn scan_config_dir(
    config_dir: &Path,
    echo_suppressor: &Arc<Mutex<EchoSuppressor>>,
    on_reload: &ConfigReloadCallback,
) {
    if !is_real_dir(config_dir) {
        return;
    }
    for file_name in WATCHED_CONFIG_FILES {
        let path = config_dir.join(file_name);
        match read_config_file_blake3_bounded(&path) {
            Ok(Some(digest)) => {
                let effective = if file_name == MCP_POLICY_FILENAME
                    && !mcp_policy_file_has_safe_mode(&path)
                {
                    "invalid".to_string()
                } else {
                    digest
                };
                let should_reload = echo_suppressor
                    .lock()
                    .map(|mut sup| sup.should_apply(file_name, &effective))
                    .unwrap_or(false);
                if should_reload {
                    if file_name == OWO_SHARED_CONFIG_FILE_NAME {
                        let _ = owo_mux_core::reload_log_level_from_owo_toml(config_dir);
                    }
                    on_reload(ConfigReloadEvent {
                        file: file_name.into(),
                        blake3: effective,
                    });
                }
            }
            Ok(None) => {
                if file_name == MCP_POLICY_FILENAME {
                    let should_reload = echo_suppressor
                        .lock()
                        .map(|mut sup| sup.should_apply(file_name, "missing"))
                        .unwrap_or(false);
                    if should_reload {
                        on_reload(ConfigReloadEvent {
                            file: file_name.into(),
                            blake3: "missing".into(),
                        });
                    }
                }
            }
            Err(err) => {
                eprintln!("owo-mux: config watcher refused {}: {err}", path.display());
                if file_name == MCP_POLICY_FILENAME {
                    let should_reload = echo_suppressor
                        .lock()
                        .map(|mut sup| sup.should_apply(file_name, "invalid"))
                        .unwrap_or(false);
                    if should_reload {
                        on_reload(ConfigReloadEvent {
                            file: file_name.into(),
                            blake3: "invalid".into(),
                        });
                    }
                }
            }
        }
    }
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(dir) = current {
        if is_real_dir(dir) {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

#[cfg(target_os = "macos")]
mod macos_kq {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use super::{
        ConfigReloadCallback, ConfigReloadEvent, GHOSTTY_CONFIG_RELOAD_KEY, WATCHED_CONFIG_FILES,
        inspect_ghostty_watch_state, is_real_dir, nearest_existing_dir, scan_config_dir,
    };
    use crate::owod_client::EchoSuppressor;

    const O_EVTONLY: c_int = 0x0000_8000;
    const O_DIRECTORY: c_int = 0x0010_0000;
    const O_NOFOLLOW: c_int = 0x0000_0100;
    const O_CLOEXEC: c_int = 0x0100_0000;

    const EVFILT_VNODE: i16 = -4;
    const EVFILT_USER: i16 = -10;
    const EV_ADD: u16 = 0x0001;
    const EV_ENABLE: u16 = 0x0004;
    const EV_CLEAR: u16 = 0x0020;
    const NOTE_TRIGGER: u32 = 0x0100_0000;
    const VNODE_FFLAGS: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004 | 0x0000_0008 | 0x0000_0020;

    const STOP_USER_IDENT: usize = 1;
    const DEBOUNCE_NS: i64 = 2_000_000;
    const MAX_DEBOUNCE_PASSES: usize = 16;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Kevent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    unsafe extern "C" {
        fn kqueue() -> c_int;
        fn kevent(
            kq: c_int,
            changelist: *const Kevent,
            nchanges: c_int,
            eventlist: *mut Kevent,
            nevents: c_int,
            timeout: *const Timespec,
        ) -> c_int;
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
    }

    fn zero_kevent() -> Kevent {
        Kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    pub(super) fn create_kqueue() -> Result<OwnedFd, String> {
        let raw = unsafe { kqueue() };
        if raw < 0 {
            return Err(format!(
                "kqueue() failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    pub(super) fn register_stop_event(kq: &OwnedFd) -> Result<(), String> {
        let change = Kevent {
            ident: STOP_USER_IDENT,
            filter: EVFILT_USER,
            flags: EV_ADD | EV_ENABLE | EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let rc = unsafe {
            kevent(
                kq.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            return Err(format!(
                "EVFILT_USER registration failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    pub(super) fn trigger_stop_event(kq: &OwnedFd) {
        let change = Kevent {
            ident: STOP_USER_IDENT,
            filter: EVFILT_USER,
            flags: 0,
            fflags: NOTE_TRIGGER,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe {
            let _ = kevent(
                kq.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            );
        }
    }

    fn open_evtonly(path: &Path, is_dir: bool) -> Option<OwnedFd> {
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut flags = O_EVTONLY | O_NOFOLLOW | O_CLOEXEC;
        if is_dir {
            flags |= O_DIRECTORY;
        }
        let raw = unsafe { open(c_path.as_ptr(), flags) };
        if raw < 0 {
            return None;
        }
        Some(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    /// Opens `path` with `O_EVTONLY | O_CLOEXEC` (without `O_NOFOLLOW`) so symlinked Nix/Stow
    /// Ghostty configs watch their canonical target vnode read-only.
    fn open_evtonly_following_symlinks(path: &Path, is_dir: bool) -> Option<OwnedFd> {
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut flags = O_EVTONLY | O_CLOEXEC;
        if is_dir {
            flags |= O_DIRECTORY;
        }
        let raw = unsafe { open(c_path.as_ptr(), flags) };
        if raw < 0 {
            return None;
        }
        Some(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn register_vnode(kq: &OwnedFd, fd: &OwnedFd) -> bool {
        let change = Kevent {
            ident: fd.as_raw_fd() as usize,
            filter: EVFILT_VNODE,
            flags: EV_ADD | EV_ENABLE | EV_CLEAR,
            fflags: VNODE_FFLAGS,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let rc = unsafe {
            kevent(
                kq.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        rc >= 0
    }

    pub(super) struct WatchedDescriptors {
        dir_path: Option<PathBuf>,
        dir_identity: Option<(u64, u64)>,
        dir_fd: Option<OwnedFd>,
        file_fds: Vec<OwnedFd>,
    }

    impl WatchedDescriptors {
        pub(super) fn new() -> Self {
            Self {
                dir_path: None,
                dir_identity: None,
                dir_fd: None,
                file_fds: Vec::new(),
            }
        }

        pub(super) fn refresh(&mut self, kq: &OwnedFd, config_dir: &Path) {
            self.file_fds.clear();
            let target_dir = nearest_existing_dir(config_dir);
            let target_identity = target_dir.as_deref().and_then(|dir| {
                fs::symlink_metadata(dir)
                    .ok()
                    .filter(|meta| meta.file_type().is_dir())
                    .map(|meta| (meta.dev(), meta.ino()))
            });
            if target_dir != self.dir_path
                || target_identity != self.dir_identity
                || self.dir_fd.is_none()
            {
                self.dir_fd = target_dir
                    .as_deref()
                    .and_then(|dir| open_evtonly(dir, true))
                    .filter(|fd| register_vnode(kq, fd));
                if self.dir_fd.is_some() {
                    self.dir_path = target_dir;
                    self.dir_identity = target_identity;
                } else {
                    self.dir_path = None;
                    self.dir_identity = None;
                }
            }
            if self.dir_path.as_deref() == Some(config_dir) {
                for file_name in WATCHED_CONFIG_FILES {
                    let path = config_dir.join(file_name);
                    if let Some(fd) = open_evtonly(&path, false)
                        && register_vnode(kq, &fd)
                    {
                        self.file_fds.push(fd);
                    }
                }
            }
        }
    }

    pub(super) fn run_kqueue_loop(
        kq: &OwnedFd,
        mut watched: WatchedDescriptors,
        config_dir: &Path,
        echo_suppressor: &Arc<Mutex<EchoSuppressor>>,
        on_reload: &ConfigReloadCallback,
        stop: &Arc<AtomicBool>,
    ) {
        let mut events = [zero_kevent(); 8];
        let debounce = Timespec {
            tv_sec: 0,
            tv_nsec: DEBOUNCE_NS,
        };

        while !stop.load(Ordering::Acquire) {
            let n = unsafe {
                kevent(
                    kq.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as c_int,
                    std::ptr::null(),
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if n == 0 {
                continue;
            }

            let count = (n as usize).min(events.len());
            if events[..count]
                .iter()
                .any(|ev| ev.filter == EVFILT_USER && ev.ident == STOP_USER_IDENT)
                || stop.load(Ordering::Acquire)
            {
                break;
            }

            for _ in 0..MAX_DEBOUNCE_PASSES {
                let more = unsafe {
                    kevent(
                        kq.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        events.as_mut_ptr(),
                        events.len() as c_int,
                        &debounce,
                    )
                };
                if more <= 0 {
                    break;
                }
                let more_count = (more as usize).min(events.len());
                if events[..more_count]
                    .iter()
                    .any(|ev| ev.filter == EVFILT_USER && ev.ident == STOP_USER_IDENT)
                {
                    return;
                }
            }

            if stop.load(Ordering::Acquire) {
                break;
            }
            watched.refresh(kq, config_dir);
            if is_real_dir(config_dir) {
                scan_config_dir(config_dir, echo_suppressor, on_reload);
            }
        }
    }

    pub(super) struct WatchedGhosttyDescriptors {
        fds: Vec<OwnedFd>,
    }

    impl WatchedGhosttyDescriptors {
        pub(super) fn new() -> Self {
            Self { fds: Vec::new() }
        }

        pub(super) fn refresh(&mut self, kq: &OwnedFd, dirs: &[PathBuf], files: &[PathBuf]) {
            self.fds.clear();
            for dir in dirs {
                if let Some(fd) = open_evtonly_following_symlinks(dir, true)
                    && register_vnode(kq, &fd)
                {
                    self.fds.push(fd);
                }
            }
            for file in files {
                if let Some(fd) = open_evtonly_following_symlinks(file, false)
                    && register_vnode(kq, &fd)
                {
                    self.fds.push(fd);
                }
            }
        }
    }

    pub(super) fn run_ghostty_kqueue_loop(
        kq: &OwnedFd,
        mut watched: WatchedGhosttyDescriptors,
        candidate_paths: &[PathBuf],
        mut last_blake3: String,
        on_reload: &ConfigReloadCallback,
        stop: &Arc<AtomicBool>,
    ) {
        let mut events = [zero_kevent(); 8];
        let debounce = Timespec {
            tv_sec: 0,
            tv_nsec: DEBOUNCE_NS,
        };

        while !stop.load(Ordering::Acquire) {
            let n = unsafe {
                kevent(
                    kq.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as c_int,
                    std::ptr::null(),
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if n == 0 {
                continue;
            }

            let count = (n as usize).min(events.len());
            if events[..count]
                .iter()
                .any(|ev| ev.filter == EVFILT_USER && ev.ident == STOP_USER_IDENT)
                || stop.load(Ordering::Acquire)
            {
                break;
            }

            for _ in 0..MAX_DEBOUNCE_PASSES {
                let more = unsafe {
                    kevent(
                        kq.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        events.as_mut_ptr(),
                        events.len() as c_int,
                        &debounce,
                    )
                };
                if more <= 0 {
                    break;
                }
                let more_count = (more as usize).min(events.len());
                if events[..more_count]
                    .iter()
                    .any(|ev| ev.filter == EVFILT_USER && ev.ident == STOP_USER_IDENT)
                {
                    return;
                }
            }

            if stop.load(Ordering::Acquire) {
                break;
            }
            let state = inspect_ghostty_watch_state(candidate_paths);
            watched.refresh(kq, &state.watch_dirs, &state.watch_files);
            if let Some(next_blake3) = state.combined_blake3
                && next_blake3 != last_blake3
            {
                last_blake3 = next_blake3.clone();
                on_reload(ConfigReloadEvent {
                    file: GHOSTTY_CONFIG_RELOAD_KEY.into(),
                    blake3: next_blake3,
                });
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod fallback {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use owo_ctl::DirWatcher;

    use super::{
        ConfigReloadCallback, ConfigReloadEvent, GHOSTTY_CONFIG_RELOAD_KEY,
        inspect_ghostty_watch_state, is_real_dir, nearest_existing_dir, scan_config_dir,
    };
    use crate::owod_client::EchoSuppressor;

    const FALLBACK_WAIT_SLICE: Duration = Duration::from_millis(250);

    pub(super) fn run_fallback_loop(
        config_dir: &Path,
        echo_suppressor: &Arc<Mutex<EchoSuppressor>>,
        on_reload: &ConfigReloadCallback,
        stop: &Arc<AtomicBool>,
    ) {
        let mut watched_path: Option<PathBuf> = None;
        let mut watcher: Option<DirWatcher> = None;
        while !stop.load(Ordering::SeqCst) {
            let target_dir = nearest_existing_dir(config_dir);
            if target_dir != watched_path {
                watcher = target_dir
                    .as_deref()
                    .and_then(|dir| DirWatcher::new(dir).ok());
                watched_path = if watcher.is_some() { target_dir } else { None };
            }
            if let Some(ref mut dir_watcher) = watcher {
                if matches!(dir_watcher.wait_change(FALLBACK_WAIT_SLICE), Ok(true))
                    && is_real_dir(config_dir)
                {
                    scan_config_dir(config_dir, echo_suppressor, on_reload);
                }
            } else {
                thread::sleep(FALLBACK_WAIT_SLICE);
            }
        }
    }

    pub(super) fn run_ghostty_fallback_loop(
        candidate_paths: &[PathBuf],
        mut last_blake3: String,
        on_reload: &ConfigReloadCallback,
        stop: &Arc<AtomicBool>,
    ) {
        while !stop.load(Ordering::SeqCst) {
            thread::sleep(FALLBACK_WAIT_SLICE);
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let state = inspect_ghostty_watch_state(candidate_paths);
            if let Some(next_blake3) = state.combined_blake3
                && next_blake3 != last_blake3
            {
                last_blake3 = next_blake3.clone();
                on_reload(ConfigReloadEvent {
                    file: GHOSTTY_CONFIG_RELOAD_KEY.into(),
                    blake3: next_blake3,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use owo_mux_core::{
        HostId, RemoteHostConfig, add_remote_host_to_config_path_with_hook, blake3_hex,
    };

    use super::*;

    fn temp_config_dir(label: &str) -> Result<PathBuf, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "owo-mux-cfg-watch-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
        Ok(dir)
    }

    #[test]
    fn kqueue_watcher_detects_owo_and_mux_toml_edits_standalone() -> Result<(), String> {
        let dir = temp_config_dir("standalone")?;
        let sup = Arc::new(Mutex::new(EchoSuppressor::new()));
        let (tx, rx) = mpsc::channel();
        let _watcher = ConfigDirWatcher::spawn(
            dir.clone(),
            Arc::clone(&sup),
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )?;

        let owo_body = "[theme]\npreset = \"tokyo_night\"\n";
        fs::write(dir.join("owo.toml"), owo_body).map_err(|err| err.to_string())?;
        let ev1 = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("timed out waiting for owo.toml event: {err}"))?;
        assert_eq!(ev1.file, "owo.toml");
        assert_eq!(ev1.blake3, blake3_hex(owo_body.as_bytes()));

        let mux_body = "schema_version = 1\n[theme]\npreset = \"nord\"\n";
        fs::write(dir.join("mux.toml"), mux_body).map_err(|err| err.to_string())?;
        let ev2 = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("timed out waiting for mux.toml event: {err}"))?;
        assert_eq!(ev2.file, "mux.toml");
        assert_eq!(ev2.blake3, blake3_hex(mux_body.as_bytes()));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn kqueue_watcher_suppresses_echo_for_local_mux_write() -> Result<(), String> {
        let dir = temp_config_dir("echo")?;
        let sup = Arc::new(Mutex::new(EchoSuppressor::new()));
        let (tx, rx) = mpsc::channel();
        let _watcher = ConfigDirWatcher::spawn(
            dir.clone(),
            Arc::clone(&sup),
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )?;

        let host = RemoteHostConfig::new(HostId::new("devbox"), "Dev Box", "devbox")
            .map_err(|err| err.to_string())?;
        let mux_path = dir.join("mux.toml");
        let sup_for_hook = Arc::clone(&sup);
        let _digest = add_remote_host_to_config_path_with_hook(&mux_path, &host, |digest| {
            if let Ok(mut guard) = sup_for_hook.lock() {
                guard.record_local_hash("mux.toml", digest);
            }
        })
        .map_err(|err| err.to_string())?;

        assert!(rx.recv_timeout(Duration::from_millis(350)).is_err());

        let external_body = "schema_version = 1\n[theme]\npreset = \"catppuccin_mocha\"\n";
        fs::write(&mux_path, external_body).map_err(|err| err.to_string())?;
        let ev = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("expected external edit reload: {err}"))?;
        assert_eq!(ev.file, "mux.toml");
        assert_eq!(ev.blake3, blake3_hex(external_body.as_bytes()));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn shared_echo_suppressor_deduplicates_owod_and_kqueue_events() -> Result<(), String> {
        let dir = temp_config_dir("dedup")?;
        let sup = Arc::new(Mutex::new(EchoSuppressor::new()));
        let (tx, rx) = mpsc::channel();
        let _watcher = ConfigDirWatcher::spawn(
            dir.clone(),
            Arc::clone(&sup),
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )?;

        let owo_body = "[theme]\npreset = \"solarized_dark\"\n";
        let expected_hash = blake3_hex(owo_body.as_bytes());
        let owod_applied = sup
            .lock()
            .map(|mut guard| guard.should_apply("owo.toml", &expected_hash))
            .unwrap_or(false);
        assert!(owod_applied);

        fs::write(dir.join("owo.toml"), owo_body).map_err(|err| err.to_string())?;
        assert!(rx.recv_timeout(Duration::from_millis(350)).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ghostty_kqueue_watcher_follows_symlinks_swaps_and_includes() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let dir = temp_config_dir("ghostty-symlink")?;
        let xdg_dir = dir.join("xdg");
        let store_dir = dir.join("store");
        fs::create_dir_all(&xdg_dir).map_err(|err| err.to_string())?;
        fs::create_dir_all(&store_dir).map_err(|err| err.to_string())?;

        let include_file = store_dir.join("colors.conf");
        fs::write(&include_file, "theme = Nord\n").map_err(|err| err.to_string())?;
        let target_v1 = store_dir.join("ghostty-v1.conf");
        fs::write(&target_v1, "font-size = 14\nconfig-file = colors.conf\n")
            .map_err(|err| err.to_string())?;
        let link_path = xdg_dir.join("config");
        symlink(&target_v1, &link_path).map_err(|err| err.to_string())?;

        let (tx, rx) = mpsc::channel();
        let _watcher = GhosttyConfigWatcher::spawn(
            vec![link_path.clone()],
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )?;

        // 1. In-place edit to symlinked target fires reload with updated combined BLAKE3.
        fs::write(&target_v1, "font-size = 16\nconfig-file = colors.conf\n")
            .map_err(|err| err.to_string())?;
        let ev1 = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("timed out waiting for symlink target edit: {err}"))?;
        assert_eq!(ev1.file, GHOSTTY_CONFIG_RELOAD_KEY);
        assert!(!ev1.blake3.is_empty());

        // 2. Edit to included config-file fires reload with different combined BLAKE3.
        fs::write(&include_file, "theme = Dracula\n").map_err(|err| err.to_string())?;
        let ev2 = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("timed out waiting for included file edit: {err}"))?;
        assert_eq!(ev2.file, GHOSTTY_CONFIG_RELOAD_KEY);
        assert_ne!(ev2.blake3, ev1.blake3);

        // 3. Atomic symlink swap (Nix home-manager generation switch) fires reload.
        let target_v2 = store_dir.join("ghostty-v2.conf");
        fs::write(&target_v2, "font-size = 18\ntheme = Tokyo Night\n")
            .map_err(|err| err.to_string())?;
        let tmp_link = xdg_dir.join("config.next");
        symlink(&target_v2, &tmp_link).map_err(|err| err.to_string())?;
        fs::rename(&tmp_link, &link_path).map_err(|err| err.to_string())?;
        let ev3 = rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|err| format!("timed out waiting for symlink swap: {err}"))?;
        assert_eq!(ev3.file, GHOSTTY_CONFIG_RELOAD_KEY);
        assert_ne!(ev3.blake3, ev2.blake3);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
