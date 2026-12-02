use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;

use code_buddy_core::{
    CoreError, DEFAULT_FALLBACK_LOGIN_SHELL, SessionBackend, SessionId, SessionOutputEvent,
    SessionProcessLiveness, SessionSpawnConfig, TerminalSize,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Read buffer size (8 KiB) matching macOS kernel pipe/PTY chunk sizes for low-latency streaming.
const PTY_READ_BUFFER_BYTES: usize = 8192;
/// Bounded PTY output event queue size applying kernel backpressure on fast output bursts.
const MAX_QUEUED_PTY_EVENTS: usize = 512;
/// Maximum PTY events drained per UI tick so output bursts never starve keyboard input.
const MAX_EVENTS_PER_POLL: usize = 128;
/// Bounded per-session write queue so large pastes never block the GPUI main thread.
const MAX_QUEUED_PTY_WRITES: usize = 256;
/// POSIX `EIO` (errno 5 on macOS/BSD), returned when reading a PTY master after slave exit.
const POSIX_EIO_ERRNO: i32 = 5;
/// POSIX `ESRCH` (errno 3 on macOS/BSD), returned when signaling an already-exited child process.
const POSIX_ESRCH_ERRNO: i32 = 3;
/// Interactive shell executable basenames where `tcgetpgrp == shell_pid` or `pane_current_command` means the prompt is idle.
const INTERACTIVE_SHELL_NAMES: [&str; 4] = ["zsh", "bash", "fish", "sh"];
/// Fallback UTF-8 locale applied when both `LANG` and `LC_ALL` are absent (`PROG-051`, `RULE-027`).
pub(crate) const DEFAULT_UTF8_LANG: &str = "en_US.UTF-8";
/// Truecolor hint advertised to local shells and isolated `tmux` servers (`PROG-051`, `RULE-027`).
pub(crate) const DEFAULT_COLORTERM: &str = "truecolor";
/// Terminal program identifier advertised to local shells and isolated `tmux` servers (`PROG-051`, `RULE-027`).
pub(crate) const DEFAULT_TERM_PROGRAM: &str = "CodeBuddy";
/// Parent-terminal env vars stripped so nested CLI agents (`claude`, `tmux`, etc.) launch cleanly.
pub(crate) const SCRUBBED_PARENT_ENV_VARS: [&str; 5] = [
    "CLAUDECODE",
    "TMUX",
    "TMUX_PANE",
    "TERM_PROGRAM_VERSION",
    "ITERM_SESSION_ID",
];

/// Returns `true` when `command` names an idle interactive shell (`zsh`, `bash`, `fish`, `sh`, with optional leading `-` or path).
pub(crate) fn is_idle_interactive_shell_command(command: &str) -> bool {
    let trimmed = command.trim();
    let basename = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let normalized = basename.strip_prefix('-').unwrap_or(basename);
    INTERACTIVE_SHELL_NAMES.contains(&normalized)
}

/// Live handles and metadata for one local PTY Session owned by `LocalPtySessionBackend`.
struct LiveLocalPtySession {
    /// Master PTY handle used for window resizes and foreground process-group queries (`tcgetpgrp`).
    master: Box<dyn MasterPty + Send>,
    /// Bounded channel forwarding user bytes to the dedicated per-Session writer thread.
    write_tx: SyncSender<Vec<u8>>,
    /// Thread-safe child process killer used on `close_session` and backend `Drop`.
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// Root shell PID captured at spawn for liveness comparisons and macOS `proc_pidinfo` fallback.
    shell_pid: Option<u32>,
    /// `true` when the spawned command is an interactive shell (affecting `tcgetpgrp` idle detection).
    is_interactive_shell: bool,
}

/// Native macOS local PTY `SessionBackend` built on `portable-pty`.
///
/// Spawns the user's real login shell or command with zero prompt injection and zero
/// modifications to agent CLI configs so native CLI OAuth matches iTerm2 identically.
pub struct LocalPtySessionBackend {
    /// Active local PTY Sessions keyed by `SessionId`.
    sessions: HashMap<SessionId, LiveLocalPtySession>,
    /// Shared bounded sender cloned into every Session reader/writer thread for backpressure.
    event_tx: SyncSender<SessionOutputEvent>,
    /// Receiving end drained in bounded batches on each `poll_events` tick.
    event_rx: Receiver<SessionOutputEvent>,
}

impl Default for LocalPtySessionBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalPtySessionBackend {
    /// Creates a new local PTY Session manager with bounded output backpressure.
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(MAX_QUEUED_PTY_EVENTS);
        Self {
            sessions: HashMap::new(),
            event_tx,
            event_rx,
        }
    }

    /// Resolves the default user login shell from `$SHELL`, falling back to `DEFAULT_FALLBACK_LOGIN_SHELL`.
    pub fn default_login_shell() -> String {
        std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FALLBACK_LOGIN_SHELL.to_string())
    }
}

impl SessionBackend for LocalPtySessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        if self.sessions.contains_key(&config.session_id) {
            return Err(CoreError::DuplicateSession(config.session_id));
        }

        // Resolve program, args, and working directory before opening a PTY (PROG-064).
        let (program, args, is_interactive_shell) = match config.program {
            Some(explicit_program) => {
                let trimmed = explicit_program.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::backend(
                        "spawn local pty",
                        "program cannot be empty",
                    ));
                }
                let interactive = is_interactive_shell_invocation(trimmed, &config.args);
                (trimmed.to_string(), config.args, interactive)
            }
            None => {
                let shell = Self::default_login_shell();
                let mut shell_args = config.args;
                if shell_args.is_empty() {
                    // Start as a login shell so PATH and CLI OAuth credentials match iTerm2.
                    shell_args.push("-l".to_string());
                }
                let interactive = is_interactive_shell_invocation(&shell, &shell_args);
                (shell, shell_args, interactive)
            }
        };

        let resolved_cwd = match config
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            Some(raw_dir) => {
                let home = std::env::var("HOME").ok();
                Some(expand_tilde_with_home(raw_dir, home.as_deref())?)
            }
            None => std::env::var("HOME")
                .ok()
                .filter(|home| !home.trim().is_empty()),
        };

        let pty_system = native_pty_system();
        let pty_pair = pty_system
            .openpty(to_pty_size(config.initial_size))
            .map_err(|err| CoreError::backend("open local pty", err.to_string()))?;

        // Acquire reader and writer before spawning the child so setup failures cannot leak a process.
        let mut reader = pty_pair
            .master
            .try_clone_reader()
            .map_err(|err| CoreError::backend("clone pty reader", err.to_string()))?;
        let mut writer = pty_pair
            .master
            .take_writer()
            .map_err(|err| CoreError::backend("take pty writer", err.to_string()))?;

        let mut command = CommandBuilder::new(program);
        for arg in args {
            command.arg(arg);
        }
        if let Some(dir) = resolved_cwd {
            command.cwd(dir);
        }
        for env_key in SCRUBBED_PARENT_ENV_VARS {
            command.env_remove(env_key);
        }
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            command.env("LANG", DEFAULT_UTF8_LANG);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", DEFAULT_COLORTERM);
        command.env("TERM_PROGRAM", DEFAULT_TERM_PROGRAM);

        let mut child = pty_pair
            .slave
            .spawn_command(command)
            .map_err(|err| CoreError::backend("spawn local pty child", err.to_string()))?;
        let shell_pid = child.process_id();
        let killer = child.clone_killer();

        // Drop the slave handle in the parent so EOF fires cleanly when the child exits.
        drop(pty_pair.slave);

        let session_id = config.session_id;
        let (write_tx, write_rx) = mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_PTY_WRITES);
        let write_error_tx = self.event_tx.clone();
        let writer_thread = thread::Builder::new()
            .name(format!("code-buddy-pty-in-{}", session_id.raw()))
            .spawn(move || {
                while let Ok(payload) = write_rx.recv() {
                    if let Err(err) = writer.write_all(&payload).and_then(|()| writer.flush()) {
                        let _ = write_error_tx.send(SessionOutputEvent::Error {
                            session_id,
                            message: format!("write local pty failed: {err}"),
                        });
                        break;
                    }
                }
            });

        if let Err(err) = writer_thread {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::backend(
                "spawn pty writer thread",
                err.to_string(),
            ));
        }

        let read_event_tx = self.event_tx.clone();
        let reader_thread = thread::Builder::new()
            .name(format!("code-buddy-pty-out-{}", session_id.raw()))
            .spawn(move || {
                let mut buffer = [0u8; PTY_READ_BUFFER_BYTES];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if read_event_tx
                                .send(SessionOutputEvent::Output {
                                    session_id,
                                    bytes: buffer[..count].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            // EIO on macOS PTY masters indicates the slave side closed cleanly.
                            if err.raw_os_error() != Some(POSIX_EIO_ERRNO) {
                                let _ = read_event_tx.send(SessionOutputEvent::Error {
                                    session_id,
                                    message: err.to_string(),
                                });
                            }
                            break;
                        }
                    }
                }

                match child.wait() {
                    Ok(status) => {
                        let raw_code = status.exit_code();
                        let exit_code = i32::try_from(raw_code).unwrap_or(1);
                        let _ = read_event_tx.send(SessionOutputEvent::Exited {
                            session_id,
                            exit_code: Some(exit_code),
                        });
                    }
                    Err(err) => {
                        let _ = read_event_tx.send(SessionOutputEvent::Error {
                            session_id,
                            message: format!("wait for child exit failed: {err}"),
                        });
                    }
                }
            });

        if let Err(err) = reader_thread {
            drop(write_tx);
            let _ = killer.clone_killer().kill();
            return Err(CoreError::backend(
                "spawn pty reader thread",
                err.to_string(),
            ));
        }

        self.sessions.insert(
            session_id,
            LiveLocalPtySession {
                master: pty_pair.master,
                write_tx,
                killer,
                shell_pid,
                is_interactive_shell,
            },
        );

        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        match session.write_tx.try_send(bytes.to_vec()) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(CoreError::backend(
                "write local pty",
                "session input queue is full; process is not reading stdin",
            )),
            Err(TrySendError::Disconnected(_)) => Err(CoreError::backend(
                "write local pty",
                "session writer closed",
            )),
        }
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        size: TerminalSize,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session
            .master
            .resize(to_pty_size(size))
            .map_err(|err| CoreError::backend("resize local pty", err.to_string()))
    }

    fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let mut session = self
            .sessions
            .remove(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        drop(session.write_tx);
        terminate_child(&mut *session.killer)
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        let mut events = Vec::new();
        while events.len() < MAX_EVENTS_PER_POLL {
            match self.event_rx.try_recv() {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        events
    }

    #[cfg(unix)]
    fn session_liveness(&self, session_id: SessionId) -> Option<SessionProcessLiveness> {
        let session = self.sessions.get(&session_id)?;
        let foreground_pgid = session
            .master
            .process_group_leader()
            .filter(|&pid| pid > 0)
            .and_then(|pid| u32::try_from(pid).ok());
        let foreground_job_active = if session.is_interactive_shell {
            foreground_pgid.is_some_and(|pgid| {
                if session.shell_pid.is_none_or(|shell_pid| pgid != shell_pid) {
                    return true;
                }
                // Handle zsh's tail-exec optimization (`zsh -lic "/bin/sleep 1"`), where the
                // spawned command replaces `shell_pid` in-place while keeping `pgid == shell_pid`.
                foreground_pid_is_non_shell(pgid)
            })
        } else {
            foreground_pgid.is_some()
        };
        Some(SessionProcessLiveness {
            foreground_job_active,
        })
    }

    #[cfg(target_os = "macos")]
    fn session_working_directory(&self, session_id: SessionId) -> Option<String> {
        let session = self.sessions.get(&session_id)?;
        let foreground_pgid = session.master.process_group_leader().filter(|&pid| pid > 0);
        if let Some(pgid) = foreground_pgid
            && let Some(dir) = macos_proc::process_working_directory(pgid)
        {
            return Some(dir);
        }
        let shell_pid = session
            .shell_pid
            .and_then(|pid| i32::try_from(pid).ok())
            .filter(|&pid| pid > 0);
        if shell_pid != foreground_pgid
            && let Some(pid) = shell_pid
        {
            return macos_proc::process_working_directory(pid);
        }
        None
    }
}

impl Drop for LocalPtySessionBackend {
    fn drop(&mut self) {
        for (session_id, mut session) in self.sessions.drain() {
            drop(session.write_tx);
            if let Err(err) = terminate_child(&mut *session.killer) {
                eprintln!("code-buddy failed to terminate local session {session_id}: {err}");
            }
        }
    }
}

fn expand_tilde_with_home(raw: &str, home: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let suffix = if trimmed == "~" {
        Some("")
    } else {
        trimmed.strip_prefix("~/")
    };
    let Some(rest) = suffix else {
        return Ok(trimmed.to_string());
    };
    let resolved_home = home
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set",
            )
        })?;
    let trimmed_rest = rest.trim_start_matches('/');
    if trimmed_rest.is_empty() {
        Ok(resolved_home.to_string())
    } else {
        let joined = std::path::Path::new(resolved_home).join(trimmed_rest);
        Ok(joined.to_string_lossy().into_owned())
    }
}

/// Returns `true` when `program` is a known shell invoked interactively (including `-i -c` wrappers) where POSIX job control applies.
fn is_interactive_shell_invocation(program: &str, args: &[String]) -> bool {
    let basename = program.rsplit('/').next().unwrap_or(program);
    if !INTERACTIVE_SHELL_NAMES.contains(&basename) {
        return false;
    }
    let mut has_c_flag = false;
    let mut has_i_flag = false;
    let mut has_positional_script = false;
    let mut skip_next_option_value = false;

    for (index, arg) in args.iter().enumerate() {
        if skip_next_option_value {
            skip_next_option_value = false;
            continue;
        }
        if arg == "--" {
            // Any argument following `--` when `-c` was not given is a script file path.
            has_positional_script = index + 1 < args.len();
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            has_positional_script = true;
            break;
        }
        if arg == "--interactive" {
            has_i_flag = true;
            continue;
        }
        if arg == "--command" {
            has_c_flag = true;
            skip_next_option_value = true;
            continue;
        }
        if arg.starts_with("--") {
            continue;
        }
        let flags = &arg.as_bytes()[1..];
        for (flag_idx, &flag) in flags.iter().enumerate() {
            match flag {
                b'i' => has_i_flag = true,
                b'c' => has_c_flag = true,
                b'o' => {
                    // `-o` takes an option name either attached (`-onoclobber`) or as the next arg.
                    if flag_idx + 1 == flags.len() {
                        skip_next_option_value = true;
                    }
                    break;
                }
                _ => {}
            }
        }
    }

    // Plain login shells (`zsh -l`) and interactive command/script invocations (`zsh -lic "..."`,
    // `zsh -lc -i "..."`) enable POSIX job control so `tcgetpgrp` tracks foreground jobs accurately.
    has_i_flag || (!has_c_flag && !has_positional_script)
}

#[cfg(target_os = "macos")]
fn foreground_pid_is_non_shell(pgid: u32) -> bool {
    let Ok(pid) = i32::try_from(pgid) else {
        return false;
    };
    let Some(name) = macos_proc::process_name(pid) else {
        return false;
    };
    !is_idle_interactive_shell_command(&name)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn foreground_pid_is_non_shell(_pgid: u32) -> bool {
    false
}

/// Terminates a child process via `killer`, treating `ESRCH` (already exited) as success.
fn terminate_child(killer: &mut dyn ChildKiller) -> Result<(), CoreError> {
    match killer.kill() {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(POSIX_ESRCH_ERRNO) => Ok(()),
        Err(err) => Err(CoreError::backend(
            "terminate local pty child",
            err.to_string(),
        )),
    }
}

/// Converts a core `TerminalSize` into a POSIX `portable_pty::PtySize`, saturating pixel dimensions to `u16::MAX`.
fn to_pty_size(size: TerminalSize) -> PtySize {
    // Clamp pixel dimensions to u16::MAX because POSIX winsize stores pixel fields as u16.
    let pixel_width = u16::try_from(u32::from(size.cols()).saturating_mul(size.cell_width_px()))
        .unwrap_or(u16::MAX);
    let pixel_height = u16::try_from(u32::from(size.rows()).saturating_mul(size.cell_height_px()))
        .unwrap_or(u16::MAX);
    PtySize {
        rows: size.rows(),
        cols: size.cols(),
        pixel_width,
        pixel_height,
    }
}

#[cfg(target_os = "macos")]
mod macos_proc {
    use std::ffi::{c_int, c_void};
    use std::mem::size_of;

    /// `PROC_PIDVNODEPATHINFO` flavor constant from macOS `<sys/proc_info.h>`.
    const PROC_PIDVNODEPATHINFO: c_int = 9;
    /// `MAXPATHLEN` (`PATH_MAX`) byte buffer length from macOS `<sys/param.h>`.
    const MACOS_MAXPATHLEN: usize = 1024;
    /// Buffer length for macOS `proc_name` (`2 * MAXCOMLEN` = 32 is sufficient; 256 gives headroom).
    const MACOS_PROC_NAME_BUF_LEN: usize = 256;
    /// Expected ABI byte size of `struct proc_vnodepathinfo` on 64-bit macOS.
    const EXPECTED_PROC_VNODEPATHINFO_BYTES: usize = 2352;

    /// macOS `<sys/proc_info.h>` `struct vinfo_stat` ABI layout embedded inside `VNodeInfo`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VInfoStat {
        vst_dev: u32,
        vst_mode: u16,
        vst_nlink: u16,
        vst_ino: u64,
        vst_uid: u32,
        vst_gid: u32,
        vst_atime: i64,
        vst_atimensec: i64,
        vst_mtime: i64,
        vst_mtimensec: i64,
        vst_ctime: i64,
        vst_ctimensec: i64,
        vst_birthtime: i64,
        vst_birthtimensec: i64,
        vst_size: i64,
        vst_blocks: i64,
        vst_blksize: i32,
        vst_flags: u32,
        vst_gen: u32,
        vst_rdev: u32,
        vst_qspare: [i64; 2],
    }

    /// macOS `<sys/proc_info.h>` `struct vnode_info` ABI layout embedded inside `VNodeInfoPath`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VNodeInfo {
        vi_stat: VInfoStat,
        vi_type: c_int,
        vi_pad: c_int,
        vi_fsid: [i32; 2],
    }

    /// macOS `<sys/proc_info.h>` `struct vnode_info_path` holding vnode metadata and a NUL-terminated path buffer.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VNodeInfoPath {
        vip_vi: VNodeInfo,
        vip_path: [u8; MACOS_MAXPATHLEN],
    }

    /// macOS `<sys/proc_info.h>` `struct proc_vnodepathinfo` returned by `proc_pidinfo(PROC_PIDVNODEPATHINFO)`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcVNodePathInfo {
        /// Current working directory vnode and path for the queried process.
        pvi_cdir: VNodeInfoPath,
        /// Root directory vnode and path for the queried process.
        pvi_rdir: VNodeInfoPath,
    }

    const _: () = assert!(size_of::<ProcVNodePathInfo>() == EXPECTED_PROC_VNODEPATHINFO_BYTES);

    // SAFETY: Signatures match Apple's macOS SDK header `<libproc.h>`.
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;

        fn proc_name(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    }

    /// Queries the live executable name of `pid` via macOS `proc_name`.
    pub(super) fn process_name(pid: i32) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        let mut buffer = [0_u8; MACOS_PROC_NAME_BUF_LEN];
        let buffer_size = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `buffer` is valid writable storage of length `buffer_size`.
        let written = unsafe { proc_name(pid, buffer.as_mut_ptr().cast::<c_void>(), buffer_size) };
        if written <= 0 {
            return None;
        }
        let len = usize::try_from(written).ok()?.min(buffer.len());
        let nul_pos = buffer[..len]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(len);
        if nul_pos == 0 {
            return None;
        }
        std::str::from_utf8(&buffer[..nul_pos])
            .ok()
            .filter(|name| !name.is_empty())
            .map(ToString::to_string)
    }

    /// Queries the live current working directory of `pid` via macOS `proc_pidinfo(PROC_PIDVNODEPATHINFO)`.
    pub(super) fn process_working_directory(pid: i32) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        // SAFETY: `ProcVNodePathInfo` is a `#[repr(C)]` POD struct of integer/byte fields where all-zeros is valid.
        let mut info: ProcVNodePathInfo = unsafe { std::mem::zeroed() };
        let buffer_size = c_int::try_from(size_of::<ProcVNodePathInfo>()).ok()?;
        // SAFETY: `info` is valid, properly aligned, and `buffer_size` equals `size_of::<ProcVNodePathInfo>()`.
        let written = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut ProcVNodePathInfo).cast::<c_void>(),
                buffer_size,
            )
        };
        if written != buffer_size {
            return None;
        }
        let raw_bytes = &info.pvi_cdir.vip_path;
        let nul_pos = raw_bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(raw_bytes.len());
        if nul_pos == 0 {
            return None;
        }
        std::str::from_utf8(&raw_bytes[..nul_pos])
            .ok()
            .filter(|path| !path.is_empty())
            .map(ToString::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_tilde_with_home, is_interactive_shell_invocation};
    use code_buddy_core::CoreError;

    #[test]
    fn expand_tilde_with_home_handles_bare_subpath_named_user_and_missing_home()
    -> Result<(), CoreError> {
        assert_eq!(
            expand_tilde_with_home("~", Some("/Users/mini"))?,
            "/Users/mini"
        );
        assert_eq!(
            expand_tilde_with_home("~/", Some("/Users/mini"))?,
            "/Users/mini"
        );
        assert_eq!(
            expand_tilde_with_home("~/Office/code-buddy", Some("/Users/mini/"))?,
            "/Users/mini/Office/code-buddy"
        );
        assert_eq!(
            expand_tilde_with_home("~alice/work", Some("/Users/mini"))?,
            "~alice/work"
        );
        assert_eq!(
            expand_tilde_with_home("/Volumes/Tabletop/Office", None)?,
            "/Volumes/Tabletop/Office"
        );
        assert_eq!(
            expand_tilde_with_home("~", None),
            Err(CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set"
            ))
        );
        assert_eq!(
            expand_tilde_with_home("~/Office", Some("   ")),
            Err(CoreError::backend(
                "expand working directory",
                "cannot expand '~': HOME is not set"
            ))
        );
        Ok(())
    }

    #[test]
    fn is_interactive_shell_invocation_distinguishes_lic_wrappers_from_non_interactive_c() {
        assert!(is_interactive_shell_invocation("/bin/zsh", &["-l".into()]));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lic".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-i".into(), "-c".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lc".into(), "-i".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-c".into(), "-i".into(), "agy; exec zsh -l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-onoclobber".into(), "-l".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-l".into(), "--".into()]
        ));
        assert!(is_interactive_shell_invocation(
            "/bin/zsh",
            &["-i".into(), "script.sh".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["script.sh".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["-l".into(), "--".into(), "-c".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/sh",
            &["-c".into(), "/bin/sleep 1".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/bin/zsh",
            &["-lc".into(), "echo hi".into()]
        ));
        assert!(!is_interactive_shell_invocation(
            "/usr/bin/env",
            &["-i".into()]
        ));
    }
}
