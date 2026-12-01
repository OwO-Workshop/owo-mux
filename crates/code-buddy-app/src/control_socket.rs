use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use code_buddy_core::{
    ControlCommand, ControlError, ControlServer, JsonValue, MAX_CONTROL_MESSAGE_BYTES, McpConfig,
    McpPolicy, McpServer, decode_control_socket_response, encode_control_socket_request,
    handle_control_socket_line, validate_unix_socket_path,
};

/// Strict POSIX directory permissions for the control socket's parent folder (`rwx------`).
const CONTROL_DIR_MODE: u32 = 0o700;
/// Strict POSIX file permissions for `control.sock` (`rw-------`, user-only).
const CONTROL_SOCKET_MODE: u32 = 0o600;
/// Maximum simultaneous client connections accepted by `UnixControlListener` so no rogue caller can exhaust threads.
const MAX_CONCURRENT_CONTROL_CLIENTS: usize = 16;
/// Per-operation read/write timeout on `control.sock` streams so a stalled client never blocks cleanup.
const CONTROL_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Short poll timeout on the non-blocking `UnixListener::accept` loop so `Drop` joins cleanly even if wake connect fails.
const ACCEPT_POLL_SLEEP: Duration = Duration::from_millis(25);
/// Single-request JSON-RPC identifier sent by `UnixControlClient` over each socket round-trip.
const SOCKET_CLIENT_REQUEST_ID: i64 = 1;

/// Parsed CLI invocation for the `code-buddy` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Launch the native macOS GPUI 4-panel desktop application.
    LaunchApp {
        allow_orchestrate: bool,
        socket_path: Option<PathBuf>,
    },
    /// Run the strictly opt-in stdio MCP JSON-RPC 2.0 server proxying to `control.sock`.
    Mcp {
        allow_orchestrate: bool,
        socket_path: Option<PathBuf>,
        config_path: Option<PathBuf>,
    },
    /// Print CLI usage and exit cleanly.
    Help,
}

/// Returns concise one-screen CLI usage text for `code-buddy --help`.
pub fn cli_usage_text() -> &'static str {
    "Usage:
  code-buddy [--allow-orchestrate] [--socket <path>]
  code-buddy mcp [--allow-orchestrate] [--socket <path>] [--config <path>]

Options:
  --allow-orchestrate   Opt into cross-session orchestrate tools (create_session, dispatch_ticket, send_keys).
  --socket <path>       Override the 0o600 Unix control socket path.
  --config <path>       Override ~/.config/code-buddy/config.toml (mcp subcommand).
  -h, --help            Print this help message."
}

/// Parses `std::env::args()` into a validated `CliCommand`, rejecting unknown flags loudly (`PROG-075`).
pub fn parse_cli_args<I>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _program_name = iter.next();

    let Some(first) = iter.next() else {
        return Ok(CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        });
    };

    if first == "-h" || first == "--help" {
        return Ok(CliCommand::Help);
    }

    if first == "mcp" {
        let mut allow_orchestrate = false;
        let mut socket_path = None;
        let mut config_path = None;
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "-h" | "--help" => return Ok(CliCommand::Help),
                "--allow-orchestrate" => allow_orchestrate = true,
                "--socket" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "missing path value after `--socket`".to_string())?;
                    socket_path = Some(PathBuf::from(value));
                }
                "--config" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "missing path value after `--config`".to_string())?;
                    config_path = Some(PathBuf::from(value));
                }
                other => {
                    return Err(format!("unknown argument for `code-buddy mcp`: `{other}`"));
                }
            }
        }
        return Ok(CliCommand::Mcp {
            allow_orchestrate,
            socket_path,
            config_path,
        });
    }

    // LaunchApp mode: `first` was already consumed as the first option.
    let mut allow_orchestrate = false;
    let mut socket_path = None;
    let mut remaining = std::iter::once(first).chain(iter);
    while let Some(flag) = remaining.next() {
        match flag.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--allow-orchestrate" => allow_orchestrate = true,
            "--socket" => {
                let value = remaining
                    .next()
                    .ok_or_else(|| "missing path value after `--socket`".to_string())?;
                socket_path = Some(PathBuf::from(value));
            }
            other => {
                return Err(format!("unknown argument for `code-buddy`: `{other}`"));
            }
        }
    }

    Ok(CliCommand::LaunchApp {
        allow_orchestrate,
        socket_path,
    })
}

/// Callback type executing validated `ControlCommand`s on behalf of `UnixControlListener`.
type DispatchFn = Arc<dyn Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync>;

/// Running `0o600` Unix domain socket server hosted by the GPUI desktop app (and integration tests).
///
/// Enforces server-side fail-closed `McpPolicy` checks on every incoming request before dispatching
/// to the cockpit, and cleanly unlinks its own socket file on `Drop`.
pub struct UnixControlListener {
    socket_path: PathBuf,
    bound_identity: (u64, u64),
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl UnixControlListener {
    /// Binds a user-only `0o600` Unix domain socket at `socket_path` (parent dir `0o700`),
    /// cleans up any stale socket left by a dead process without clobbering a live instance,
    /// and starts the background request acceptor.
    pub fn bind<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        validate_unix_socket_path(&socket_path)?;
        prepare_socket_directory(&socket_path)?;
        cleanup_stale_socket_if_present(&socket_path)?;

        let listener = UnixListener::bind(&socket_path).map_err(|err| ControlError::Io {
            context: format!("bind control socket {}", socket_path.display()),
            message: err.to_string(),
        })?;

        if let Err(err) =
            fs::set_permissions(&socket_path, Permissions::from_mode(CONTROL_SOCKET_MODE))
        {
            let _ = fs::remove_file(&socket_path);
            return Err(ControlError::Io {
                context: format!("chmod 0600 {}", socket_path.display()),
                message: err.to_string(),
            });
        }

        let meta = fs::symlink_metadata(&socket_path).map_err(|err| {
            let _ = fs::remove_file(&socket_path);
            ControlError::Io {
                context: format!("stat control socket {}", socket_path.display()),
                message: err.to_string(),
            }
        })?;
        let actual_mode = meta.permissions().mode() & 0o777;
        if actual_mode != CONTROL_SOCKET_MODE {
            let _ = fs::remove_file(&socket_path);
            return Err(ControlError::UnsafeSocketPath {
                path: socket_path,
                reason: format!(
                    "expected mode 0o{CONTROL_SOCKET_MODE:03o}, found 0o{actual_mode:03o}"
                ),
            });
        }
        let bound_identity = (meta.dev(), meta.ino());

        listener.set_nonblocking(true).map_err(|err| {
            let _ = fs::remove_file(&socket_path);
            ControlError::Io {
                context: "set nonblocking on control listener".into(),
                message: err.to_string(),
            }
        })?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));
        let dispatch_arc: DispatchFn = Arc::new(dispatcher);
        let thread_shutdown = Arc::clone(&shutdown);

        let accept_thread = thread::Builder::new()
            .name("code-buddy-control-sock".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    policy,
                    dispatch_arc,
                    thread_shutdown,
                    active_clients,
                );
            })
            .map_err(|err| {
                let _ = fs::remove_file(&socket_path);
                ControlError::Io {
                    context: "spawn control socket acceptor thread".into(),
                    message: err.to_string(),
                }
            })?;

        Ok(Self {
            socket_path,
            bound_identity,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    /// Returns the filesystem path of the active `0o600` control socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl Drop for UnixControlListener {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Nudge the listener thread and join before unlinking so no half-accepted stream races teardown.
        let _ = UnixStream::connect(&self.socket_path);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Ok(meta) = fs::symlink_metadata(&self.socket_path)
            && (meta.dev(), meta.ino()) == self.bound_identity
        {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

fn prepare_socket_directory(socket_path: &Path) -> Result<(), ControlError> {
    let Some(parent) = socket_path.parent() else {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "control socket path has no parent directory".into(),
        });
    };
    if parent.as_os_str().is_empty() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "control socket parent directory cannot be empty".into(),
        });
    }
    fs::create_dir_all(parent).map_err(|err| ControlError::Io {
        context: format!("create control socket dir {}", parent.display()),
        message: err.to_string(),
    })?;
    fs::set_permissions(parent, Permissions::from_mode(CONTROL_DIR_MODE)).map_err(|err| {
        ControlError::Io {
            context: format!("chmod 0700 {}", parent.display()),
            message: err.to_string(),
        }
    })?;
    Ok(())
}

fn cleanup_stale_socket_if_present(socket_path: &Path) -> Result<(), ControlError> {
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(ControlError::Io {
                context: format!("inspect existing socket {}", socket_path.display()),
                message: err.to_string(),
            });
        }
    };

    let file_type = meta.file_type();
    if file_type.is_symlink() || !file_type.is_socket() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "existing path is not a Unix domain socket".into(),
        });
    }

    match UnixStream::connect(socket_path) {
        Ok(_live_stream) => Err(ControlError::AlreadyListening {
            path: socket_path.to_path_buf(),
        }),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            fs::remove_file(socket_path).map_err(|remove_err| ControlError::Io {
                context: format!("remove stale socket {}", socket_path.display()),
                message: remove_err.to_string(),
            })
        }
        Err(err) => Err(ControlError::Io {
            context: format!("probe existing socket {}", socket_path.display()),
            message: err.to_string(),
        }),
    }
}

struct ActiveClientGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

fn try_acquire_client_slot(counter: &Arc<AtomicUsize>) -> Option<ActiveClientGuard> {
    let mut current = counter.load(Ordering::SeqCst);
    while current < MAX_CONCURRENT_CONTROL_CLIENTS {
        match counter.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {
                return Some(ActiveClientGuard {
                    counter: Arc::clone(counter),
                });
            }
            Err(observed) => current = observed,
        }
    }
    None
}

fn accept_loop(
    listener: UnixListener,
    policy: McpPolicy,
    dispatcher: DispatchFn,
    shutdown: Arc<AtomicBool>,
    active_clients: Arc<AtomicUsize>,
) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let Some(slot_guard) = try_acquire_client_slot(&active_clients) else {
                    let mut busy_stream = stream;
                    let _ = writeln!(
                        busy_stream,
                        r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32603,"message":"control socket busy: too many concurrent clients"}}}}"#
                    );
                    continue;
                };
                let client_dispatch = Arc::clone(&dispatcher);
                let spawn_result = thread::Builder::new()
                    .name("code-buddy-control-client".into())
                    .spawn(move || {
                        let _guard = slot_guard;
                        handle_client_stream(stream, policy, client_dispatch);
                    });
                if let Err(err) = spawn_result {
                    eprintln!("code-buddy failed to spawn control client thread: {err}");
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_SLEEP);
            }
            Err(err) => {
                if !shutdown.load(Ordering::SeqCst) {
                    eprintln!("code-buddy control socket accept error: {err}");
                    thread::sleep(ACCEPT_POLL_SLEEP);
                }
            }
        }
    }
}

fn handle_client_stream(stream: UnixStream, policy: McpPolicy, dispatcher: DispatchFn) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT));

    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let response = handle_control_socket_line(&line, policy, |cmd| dispatcher(cmd));
                if writeln!(writer, "{response}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                let err_line = format!(
                    r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32700,"message":"{}"}}}}"#,
                    err.to_string().replace('"', "'")
                );
                let _ = writeln!(writer, "{err_line}");
                let _ = writer.flush();
                break;
            }
        }
    }
}

/// Real `ControlServer` adapter proxying validated commands to the running GPUI app over `control.sock`.
#[derive(Debug, Clone)]
pub struct UnixControlClient {
    socket_path: PathBuf,
}

impl UnixControlClient {
    /// Creates a `UnixControlClient` targeting `socket_path`.
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    /// Returns the target `control.sock` path.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl ControlServer for UnixControlClient {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        let tool_name = command.tool_name();
        let tier = command.tier();
        let request_line = encode_control_socket_request(SOCKET_CLIENT_REQUEST_ID, &command);

        let mut stream = UnixStream::connect(&self.socket_path).map_err(|err| {
            ControlError::ServerUnavailable {
                path: self.socket_path.clone(),
                message: err.to_string(),
            }
        })?;
        let _ = stream.set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT));

        writeln!(stream, "{request_line}").map_err(|err| ControlError::Io {
            context: "write control socket request".into(),
            message: err.to_string(),
        })?;
        stream.flush().map_err(|err| ControlError::Io {
            context: "flush control socket request".into(),
            message: err.to_string(),
        })?;

        let mut reader = BufReader::new(stream);
        let Some(response_line) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? else {
            return Err(ControlError::ServerUnavailable {
                path: self.socket_path.clone(),
                message: "control socket closed before replying".into(),
            });
        };

        decode_control_socket_response(tool_name, tier, &response_line)
    }
}

/// Runs the strictly opt-in `code-buddy mcp` stdio server against `control.sock`.
///
/// Validates configuration before opening any socket (`PROG-075`), keeps `orchestrate` disabled
/// fail-closed unless explicitly opted in via `--allow-orchestrate` or `[mcp] allow_orchestrate = true`,
/// and speaks newline-delimited JSON-RPC 2.0 on stdin/stdout with logs strictly on stderr (`PROG-076`).
pub fn run_mcp_stdio(
    allow_orchestrate_flag: bool,
    socket_path_override: Option<PathBuf>,
    config_path_override: Option<PathBuf>,
) -> Result<(), ControlError> {
    let config = match config_path_override {
        Some(path) => McpConfig::load_from_path(&path)?,
        None => McpConfig::load_default()?,
    };
    let policy = McpPolicy::with_orchestrate(allow_orchestrate_flag || config.allow_orchestrate);
    let socket_path = config.resolve_socket_path(socket_path_override.as_deref())?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();

    run_mcp_io(reader, writer, policy, UnixControlClient::new(socket_path))
}

/// Runs the newline-delimited MCP JSON-RPC 2.0 loop over arbitrary `BufRead` / `Write` streams.
pub fn run_mcp_io<R, W, S>(
    mut reader: R,
    mut writer: W,
    policy: McpPolicy,
    backend: S,
) -> Result<(), ControlError>
where
    R: BufRead,
    W: Write,
    S: ControlServer,
{
    let mut server = McpServer::new(policy, backend);
    while let Some(line) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? {
        if let Some(response) = server.handle_json_line(&line) {
            writeln!(writer, "{response}").map_err(|err| ControlError::Io {
                context: "write MCP stdout response".into(),
                message: err.to_string(),
            })?;
            writer.flush().map_err(|err| ControlError::Io {
                context: "flush MCP stdout response".into(),
                message: err.to_string(),
            })?;
        }
    }
    Ok(())
}

/// Reads a single UTF-8 line capped at `max_bytes` so untrusted peers cannot trigger unbounded allocation.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ControlError> {
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buffer = Vec::new();
    let bytes_read = reader
        .take(limit)
        .read_until(b'\n', &mut buffer)
        .map_err(|err| ControlError::Io {
            context: "read JSON-RPC line".into(),
            message: err.to_string(),
        })?;
    if bytes_read == 0 {
        return Ok(None);
    }
    if buffer.len() > max_bytes {
        return Err(ControlError::ParseError(format!(
            "message line exceeded maximum {max_bytes} bytes"
        )));
    }
    String::from_utf8(buffer)
        .map(Some)
        .map_err(|_| ControlError::ParseError("message line was not valid UTF-8".into()))
}
