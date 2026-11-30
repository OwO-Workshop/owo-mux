use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use code_buddy_core::{
    CoreError, SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig, TerminalSize,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Read buffer size for draining local PTY stdout/stderr chunks.
const PTY_READ_BUFFER_BYTES: usize = 8192;
/// Fallback login shell when `$SHELL` is unset or empty on macOS.
const FALLBACK_LOGIN_SHELL: &str = "/bin/zsh";

struct LiveLocalPtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

/// Native macOS local PTY `SessionBackend` built on `portable-pty`.
///
/// Spawns the user's real login shell or command with zero prompt injection and zero
/// modifications to agent CLI configs so native CLI OAuth matches iTerm2 identically.
pub struct LocalPtySessionBackend {
    sessions: HashMap<SessionId, LiveLocalPtySession>,
    event_tx: Sender<SessionOutputEvent>,
    event_rx: Receiver<SessionOutputEvent>,
}

impl Default for LocalPtySessionBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalPtySessionBackend {
    /// Creates a new local PTY Session manager.
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            sessions: HashMap::new(),
            event_tx,
            event_rx,
        }
    }

    /// Resolves the default user login shell from `$SHELL`, falling back to `/bin/zsh`.
    pub fn default_login_shell() -> String {
        std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.trim().is_empty())
            .unwrap_or_else(|| FALLBACK_LOGIN_SHELL.to_string())
    }
}

impl SessionBackend for LocalPtySessionBackend {
    fn spawn_session(&mut self, config: SessionSpawnConfig) -> Result<(), CoreError> {
        let pty_system = native_pty_system();
        let pty_pair = pty_system
            .openpty(to_pty_size(config.initial_size))
            .map_err(|err| CoreError::backend("open local pty", err.to_string()))?;

        let (program, args) = match config.program {
            Some(explicit_program) => (explicit_program, config.args),
            None => {
                let shell = Self::default_login_shell();
                let mut shell_args = config.args;
                if shell_args.is_empty() {
                    // Start as a login shell so PATH and CLI OAuth credentials match iTerm2.
                    shell_args.push("-l".to_string());
                }
                (shell, shell_args)
            }
        };

        let mut command = CommandBuilder::new(program);
        for arg in args {
            command.arg(arg);
        }
        if let Some(dir) = config.working_directory {
            command.cwd(dir);
        } else if let Ok(home) = std::env::var("HOME") {
            command.cwd(home);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "CodeBuddy");

        let mut child = pty_pair
            .slave
            .spawn_command(command)
            .map_err(|err| CoreError::backend("spawn local pty child", err.to_string()))?;
        let killer = child.clone_killer();

        // Drop the slave handle in the parent so EOF fires cleanly when the child exits.
        drop(pty_pair.slave);

        let mut reader = pty_pair
            .master
            .try_clone_reader()
            .map_err(|err| CoreError::backend("clone pty reader", err.to_string()))?;
        let writer = pty_pair
            .master
            .take_writer()
            .map_err(|err| CoreError::backend("take pty writer", err.to_string()))?;

        let session_id = config.session_id;
        let tx = self.event_tx.clone();
        thread::Builder::new()
            .name(format!("code-buddy-pty-{}", session_id.raw()))
            .spawn(move || {
                let mut buffer = [0u8; PTY_READ_BUFFER_BYTES];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if tx
                                .send(SessionOutputEvent::Output {
                                    session_id,
                                    bytes: buffer[..count].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(err) => {
                            // EIO on macOS PTY masters indicates the slave side closed cleanly.
                            if err.raw_os_error() != Some(libc_eio()) {
                                let _ = tx.send(SessionOutputEvent::Error {
                                    session_id,
                                    message: err.to_string(),
                                });
                            }
                            break;
                        }
                    }
                }

                let exit_code = child
                    .wait()
                    .ok()
                    .and_then(|status| i32::try_from(status.exit_code()).ok());
                let _ = tx.send(SessionOutputEvent::Exited {
                    session_id,
                    exit_code,
                });
            })
            .map_err(|err| CoreError::backend("spawn pty reader thread", err.to_string()))?;

        self.sessions.insert(
            session_id,
            LiveLocalPtySession {
                master: pty_pair.master,
                writer,
                killer,
            },
        );

        Ok(())
    }

    fn write_input(&mut self, session_id: SessionId, bytes: &[u8]) -> Result<(), CoreError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session
            .writer
            .write_all(bytes)
            .and_then(|()| session.writer.flush())
            .map_err(|err| CoreError::backend("write local pty", err.to_string()))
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
        let _ = session.killer.kill();
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<SessionOutputEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            events.push(event);
        }
        events
    }
}

impl Drop for LocalPtySessionBackend {
    fn drop(&mut self) {
        for (_, mut session) in self.sessions.drain() {
            let _ = session.killer.kill();
        }
    }
}

fn to_pty_size(size: TerminalSize) -> PtySize {
    let pixel_width =
        u16::try_from(u32::from(size.cols).saturating_mul(size.cell_width_px)).unwrap_or(u16::MAX);
    let pixel_height =
        u16::try_from(u32::from(size.rows).saturating_mul(size.cell_height_px)).unwrap_or(u16::MAX);
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width,
        pixel_height,
    }
}

/// POSIX `EIO` (errno 5 on macOS/BSD/Linux), returned when reading a PTY master after slave exit.
const fn libc_eio() -> i32 {
    5
}
