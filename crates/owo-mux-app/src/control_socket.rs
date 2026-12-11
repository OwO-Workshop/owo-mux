use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::ffi::{c_int, c_short, c_uint, c_void};
use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(target_os = "macos")]
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use owo_mux_core::{
    ActivePtyPidSnapshot, CapabilityTier, ControlCommand, ControlError, ControlPeerOrigin,
    ControlServer, CoreError, HealthReport, HealthStatus, JSONRPC_INTERNAL_ERROR,
    JSONRPC_PARSE_ERROR, JsonValue, MAX_CONTROL_MESSAGE_BYTES, MAX_PTY_STREAM_FRAME_BYTES,
    McpApprovalQueue, McpPolicy, McpPolicyTier, PtyStreamAttachRequest, PtyStreamEvent,
    PtyStreamFrame, PtyStreamHub, PtyStreamMode, ScreenshotWindow, SessionId, StagedApprovalCard,
    UiHeartbeat,
    UiNavigationTarget, classify_peer_origin_with_session, current_epoch_ms,
    decode_control_health_response, decode_control_socket_response, encode_control_ctl_request,
    encode_control_health_request, encode_control_socket_request,
    encode_control_watch_stage_request, ensure_private_directory_strict, expand_tilde_path,
    handle_control_socket_line_with_approvals_and_targets,
    handle_control_socket_line_with_health_origin_and_session, jsonrpc_error_line,
    parse_control_pty_stream_attach_request, parse_control_watch_stage_request, parse_json,
    parse_pty_stream_frame, validate_unix_socket_path,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};
use crate::macos_window::StageRectHub;
use crate::owod_client::{
    ConfigChangedCallback, EchoSuppressor, EcosystemStateCallback, OwodClientConfig,
    OwodClientHandle, SpeakEventCallback, should_auto_connect_owod, verify_and_consume_pty_stream_approval,
};

/// Strict POSIX file permissions for `control.sock` (`rw-------`, user-only).
const CONTROL_SOCKET_MODE: u32 = 0o600;
/// POSIX group/other permission bits that must be zero on user-only sockets.
const GROUP_AND_OTHER_BITS: u32 = 0o077;
/// Maximum simultaneous general client connections accepted by `UnixControlListener` so no rogue caller can exhaust threads.
const MAX_CONCURRENT_CONTROL_CLIENTS: usize = 16;
/// Reserved overflow slots exclusively serving one-shot `"health"`/`"ping"` probes when all general
/// slots are saturated by blocked `tools/call` clients during a UI stall (`PROG-013`).
const MAX_HEALTH_OVERFLOW_CLIENTS: usize = 4;
/// Per-operation read/write timeout on `control.sock` streams so a stalled client never blocks cleanup.
const CONTROL_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Tight read/write timeout for `control.sock` health probes so a wedged listener can never hang callers (`PROG-013`).
pub const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Single-request JSON-RPC identifier sent by `UnixControlClient` over each socket round-trip.
const SOCKET_CLIENT_REQUEST_ID: i64 = 1;
/// Extra trailing framing bytes (`\r\n`) tolerated beyond `MAX_CONTROL_MESSAGE_BYTES` before stripping EOL.
const MAX_EOL_BYTES: usize = 2;
/// Environment variable overriding the macOS `screencapture` executable path for deterministic offline tests.
const SCREENCAPTURE_BIN_ENV: &str = "OWO_MUX_SCREENCAPTURE_BIN";
/// Canonical macOS system screenshot utility used as fallback or when `OWO_MUX_SCREENCAPTURE_BIN` is set.
const DEFAULT_SCREENCAPTURE_BIN: &str = "/usr/sbin/screencapture";
/// Relative cache directory under `$HOME` used for default screenshots when `--output` is omitted.
const DEFAULT_SCREENSHOT_RELATIVE_DIR: &str = "Library/Caches/owo-mux/screenshots";
/// Owner-only directory mode (`0o700`) enforced on default screenshot cache directories.
#[cfg(unix)]
const DEFAULT_SCREENSHOT_DIR_MODE: u32 = 0o700;
/// Owner-only file mode (`0o600`) enforced on atomically written screenshot PNG files (`PROG-051`).
#[cfg(unix)]
const SCREENSHOT_FILE_MODE: u32 = 0o600;
/// Monotonic counter generating collision-free sibling temp filenames for atomic PNG writes.
static SCREENSHOT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Standard 8-byte PNG file signature validated on every captured screenshot.
const PNG_MAGIC_HEADER: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// Maximum number of `get_state` polls waiting for `windows.settings_window_id` after `--open` opens Settings.
const SETTINGS_WINDOW_ID_POLL_ATTEMPTS: usize = 10;
/// Delay between `get_state` polls when `--open` opens Settings before capturing a screenshot.
const SETTINGS_WINDOW_ID_POLL_DELAY: Duration = Duration::from_millis(50);
/// Actionable macOS Screen Recording TCC remediation guidance appended to screenshot failures.
const SCREEN_RECORDING_TCC_HINT: &str = "Grant Screen Recording access to your terminal/agent in System Settings -> Privacy & Security -> Screen & System Audio Recording and retry.";

/// Typed CLI parsing errors (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// A flag requiring a value was missing its argument or followed by another flag where disallowed.
    MissingValue(&'static str),
    /// An unrecognized argument was passed to `owo-mux`.
    UnknownArgument {
        command: &'static str,
        argument: String,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingValue(flag) => write!(f, "missing value after `{flag}`"),
            Self::UnknownArgument { command, argument } => {
                write!(f, "unknown argument for `{command}`: `{argument}`")
            }
        }
    }
}

impl std::error::Error for CliError {}

/// Environment variable overriding the `0o600` Unix control socket path when `--socket` is omitted.
pub const SOCKET_PATH_ENV: &str = "OWO_MUX_SOCKET_PATH";
/// Environment variable opting into headless/background launch when `--headless` is omitted.
pub const HEADLESS_ENV: &str = "OWO_MUX_HEADLESS";

/// Parsed CLI invocation for the `owo-mux` desktop application binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Launch the native macOS GPUI 4-panel desktop application.
    LaunchApp {
        allow_orchestrate: Option<bool>,
        headless: bool,
        socket_path: Option<PathBuf>,
    },
    /// Print CLI usage and exit cleanly.
    Help,
}

/// Returns concise CLI usage text for launching the `owo-mux` desktop application.
pub fn cli_usage_text() -> &'static str {
    "Usage:
  owo-mux [--allow-orchestrate | --no-orchestrate] [--headless] [--socket <path>]

Options:
  --allow-orchestrate   Explicitly allow cross-session orchestrate MCP tools (default-open).
  --no-orchestrate      Explicitly disable cross-session orchestrate MCP tools.
  --headless            Run hidden with NSApplicationActivationPolicyProhibited (no Dock icon or focus steal).
  --socket <path>       Override the 0o600 Unix control socket path (or set OWO_MUX_SOCKET_PATH).
  -h, --help            Print this help message.

CLI, Health & MCP:
  Use the unified `owo` CLI (`owo mux <action>`, `owo health --service mux`, `owo mcp --service mux`)."
}

/// Applies optional environment variable fallbacks (`OWO_MUX_SOCKET_PATH`, `OWO_MUX_HEADLESS`)
/// without overriding explicit CLI flags (`RULE-024`).
pub fn resolve_launch_env_overrides(
    socket_path: Option<PathBuf>,
    headless: bool,
    env_socket: Option<&str>,
    env_headless: Option<&str>,
) -> (Option<PathBuf>, bool) {
    let resolved_socket = socket_path.or_else(|| {
        env_socket
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from)
    });
    let resolved_headless = headless
        || env_headless.is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        });
    (resolved_socket, resolved_headless)
}

/// Parses `std::env::args()` into a validated `CliCommand`, ignoring macOS LaunchServices `-psn_*` args
/// in desktop launch mode and rejecting unknown flags loudly (`PROG-075`).
pub fn parse_cli_args<I>(args: I) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _program_name = iter.next();
    let remaining: Vec<String> = iter.collect();

    if remaining.is_empty() {
        return Ok(CliCommand::LaunchApp {
            allow_orchestrate: None,
            headless: false,
            socket_path: None,
        });
    }

    let mut allow_orchestrate = None;
    let mut headless = false;
    let mut socket_path = None;
    let mut cursor = remaining.into_iter();

    while let Some(arg) = cursor.next() {
        if arg.starts_with("-psn_") {
            // macOS LaunchServices injects `-psn_0_<digits>` when opening `.app` bundles from Finder/Dock.
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if arg == "--allow-orchestrate" {
            allow_orchestrate = Some(true);
            continue;
        }
        if arg == "--no-orchestrate" {
            allow_orchestrate = Some(false);
            continue;
        }
        if arg == "--headless" {
            headless = true;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("--socket=") {
            socket_path = Some(validate_flag_value("--socket", rest)?);
            continue;
        }
        if arg == "--socket" {
            let raw = cursor.next().ok_or(CliError::MissingValue("--socket"))?;
            socket_path = Some(validate_flag_value("--socket", &raw)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux",
            argument: arg,
        });
    }

    Ok(CliCommand::LaunchApp {
        allow_orchestrate,
        headless,
        socket_path,
    })
}

/// Rejects empty or flag-like values passed to path-taking CLI options, returning `CliError::MissingValue`.
fn validate_flag_value(flag: &'static str, raw: &str) -> Result<PathBuf, CliError> {
    if raw.is_empty() || raw.starts_with('-') {
        return Err(CliError::MissingValue(flag));
    }
    Ok(PathBuf::from(raw))
}

/// Callback type executing validated `ControlCommand`s on behalf of `UnixControlListener`.
pub type DispatchFn = Arc<dyn Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync>;
/// Callback returning the snapshot of active OwO Mux PTY root process IDs for peer ancestry enforcement.
///
/// Returns `None` if an internal lock is poisoned so callers fail closed (`ControlPeerOrigin::Unverified`).
pub type PtyPidProvider = Arc<dyn Fn() -> Option<HashSet<u32>> + Send + Sync>;
/// Live snapshot callback returning active local PTY root PIDs and owning `SessionId` mappings (`None` fails closed).
pub type PtySessionPidProvider = Arc<dyn Fn() -> Option<ActivePtyPidSnapshot> + Send + Sync>;
/// macOS `<sys/un.h>` `SOL_LOCAL` socket option level for Unix domain peer credentials.
#[cfg(target_os = "macos")]
const SOL_LOCAL: c_int = 0;
/// macOS `<sys/un.h>` `LOCAL_PEERPID` option retrieving the connecting peer's PID via `getsockopt(2)`.
#[cfg(target_os = "macos")]
const LOCAL_PEERPID: c_int = 2;
/// macOS `<sys/proc_info.h>` `PROC_PIDTBSDINFO` flavor returning `struct proc_bsdinfo` (`pbi_ppid` + `e_tdev`).
#[cfg(target_os = "macos")]
const PROC_PIDTBSDINFO: c_int = 3;
/// Exact macOS ABI size of `struct proc_bsdinfo` (`<sys/proc_info.h>`).
#[cfg(target_os = "macos")]
const EXPECTED_PROC_BSDINFO_BYTES: usize = 136;
/// macOS `<sys/param.h>` `MAXCOMLEN` (16 bytes) inside `struct proc_bsdinfo`.
#[cfg(target_os = "macos")]
const MACOS_MAXCOMLEN: usize = 16;

/// Optional callback invoked when a `prompt-user` Micro-Approval Card is staged over `control.sock`.
pub type ApprovalStagedCallback = Arc<dyn Fn(&StagedApprovalCard) + Send + Sync>;

/// Callback forwarding `Drive`-mode peer `stdin` bytes to the host Session's `write_input`.
pub type PtyStreamStdinWriter =
    Arc<dyn Fn(SessionId, Vec<u8>) -> Result<(), CoreError> + Send + Sync>;

/// Host-side bridge wiring `UnixControlListener` to `PtyStreamHub`, `write_input`, and Pillar 5 approvals.
#[derive(Clone)]
pub struct PtyStreamBridge {
    /// Non-blocking PTY output and host-resize fan-out hub owned by `CockpitRuntime`.
    pub hub: Arc<PtyStreamHub>,
    /// Callback forwarding `Drive`-mode `stdin` frames to the host Session's `write_input`.
    pub write_stdin: PtyStreamStdinWriter,
    /// Optional Pillar 5 on-disk approvals directory (`~/.owo/approvals` or test temp dir).
    pub approvals_dir: Option<PathBuf>,
}

/// Running `0o600` Unix domain socket server hosted by the GPUI desktop app (and integration tests).
///
/// Uses a blocking `UnixListener::accept` loop (zero idle battery wakeups), enforces server-side
/// fail-closed `McpPolicy` checks on `"tools/call"` (MCP proxy), validates the local `"ctl/call"`
/// allowlist on `"ctl/call"`, answers `"health"` without blocking on the UI thread, and cleanly
/// unlinks its own socket file on `Drop` only when its `(dev, ino)` still matches.
pub struct UnixControlListener {
    /// Filesystem path of the bound Unix domain socket, unlinked on `Drop` if still owned.
    socket_path: PathBuf,
    /// `(st_dev, st_ino)` captured immediately after `bind()` so `Drop` never unlinks another instance's socket.
    bound_identity: (u64, u64),
    /// Atomic stop flag observed by the blocking acceptor thread during graceful shutdown.
    shutdown: Arc<AtomicBool>,
    /// Optional zero-polling stage-rect pub/sub hub backing `ctl/watch_stage` streams.
    stage_hub: Option<Arc<StageRectHub>>,
    /// Optional bounded non-blocking PTY output/resize hub backing `ctl/pty_stream_attach` streams.
    pty_stream_hub: Option<Arc<PtyStreamHub>>,
    /// Shared queue of staged Pillar 5 `prompt-user` Micro-Approval Cards.
    approvals: Arc<Mutex<McpApprovalQueue>>,
    /// Optional background `QOS_CLASS_UTILITY` `owod.sock` client (Pillar 1 standalone-first).
    owod_client: Option<OwodClientHandle>,
    /// Background thread running the blocking `UnixListener::accept` loop until `Drop`.
    accept_thread: Option<JoinHandle<()>>,
}

impl UnixControlListener {
    /// Binds a user-only `0o600` Unix domain socket at `socket_path` (dedicated parent dir `0o700`),
    /// cleans up any stale socket left by a dead process without clobbering a live instance,
    /// and starts the background request acceptor with a freshly initialized `UiHeartbeat`.
    pub fn bind<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat(
            socket_path,
            policy,
            Arc::new(UiHeartbeat::new_now()),
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket at `socket_path` with a shared lock-free
    /// `UiHeartbeat` so `"health"` requests answer directly on the client thread without ever
    /// blocking on `dispatcher` (`PROG-013`).
    pub fn bind_with_heartbeat<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat_and_pty_pids(
            socket_path,
            policy,
            heartbeat,
            Arc::new(|| Some(HashSet::new())),
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket at `socket_path` with a shared `UiHeartbeat`
    /// and a live `pty_pids` provider enforcing macOS `LOCAL_PEERPID` PTY-ancestry isolation on `"ctl/call"`.
    pub fn bind_with_heartbeat_and_pty_pids<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_pids: PtyPidProvider,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat_pty_pids_and_stage_hub(
            socket_path,
            policy,
            heartbeat,
            pty_pids,
            None,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, `pty_pids` isolation, and
    /// an optional zero-polling `StageRectHub` for streaming `ctl/watch_stage` NDJSON subscribers.
    pub fn bind_with_heartbeat_pty_pids_and_stage_hub<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_pids: PtyPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        let pty_sessions: PtySessionPidProvider = Arc::new(move || {
            let root_pids = pty_pids()?;
            Some(ActivePtyPidSnapshot {
                root_pids,
                session_by_root_pid: HashMap::new(),
                helper_session_ids: HashSet::new(),
            })
        });
        Self::bind_with_heartbeat_pty_sessions_and_stage_hub(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, session-aware `pty_sessions`
    /// isolation (for fail-closed cross-session adoption/release/status checks), and an optional
    /// zero-polling `StageRectHub`.
    pub fn bind_with_heartbeat_pty_sessions_and_stage_hub<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_approvals(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            None,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, session-aware `pty_sessions`
    /// isolation, an optional `StageRectHub`, and an optional `on_card_staged` callback invoked when
    /// Pillar 5 `prompt-user` decisions stage a Micro-Approval Card.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_approvals<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        on_card_staged: Option<ApprovalStagedCallback>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_approvals_and_config(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            on_card_staged,
            Arc::new(Mutex::new(EchoSuppressor::new())),
            None,
            None,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket and wires shared `(file, blake3)` echo
    /// suppression, `config.changed` hot-reload, and `state.watch` ecosystem callbacks into the
    /// background `owod.sock` client.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_approvals_and_config<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        on_card_staged: Option<ApprovalStagedCallback>,
        echo_suppressor: Arc<Mutex<EchoSuppressor>>,
        on_config_changed: Option<ConfigChangedCallback>,
        on_ecosystem_state: Option<EcosystemStateCallback>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_shared_policy(
            socket_path,
            Arc::new(RwLock::new(policy)),
            heartbeat,
            pty_sessions,
            stage_hub,
            on_card_staged,
            echo_suppressor,
            on_config_changed,
            on_ecosystem_state,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket sharing a live hot-reloadable
    /// `Arc<RwLock<McpPolicy>>` across both `control.sock` and the background `owod.sock` client.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_shared_policy<F>(
        socket_path: PathBuf,
        policy: Arc<RwLock<McpPolicy>>,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        on_card_staged: Option<ApprovalStagedCallback>,
        echo_suppressor: Arc<Mutex<EchoSuppressor>>,
        on_config_changed: Option<ConfigChangedCallback>,
        on_ecosystem_state: Option<EcosystemStateCallback>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_shared_policy_and_pty_stream(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            None,
            on_card_staged,
            echo_suppressor,
            on_config_changed,
            on_ecosystem_state,
            None,
            false,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket sharing a live hot-reloadable
    /// `Arc<RwLock<McpPolicy>>` and an optional `PtyStreamBridge` backing direct `ctl/pty_stream_attach` streams.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_shared_policy_and_pty_stream<F>(
        socket_path: PathBuf,
        policy: Arc<RwLock<McpPolicy>>,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        pty_stream_bridge: Option<PtyStreamBridge>,
        on_card_staged: Option<ApprovalStagedCallback>,
        echo_suppressor: Arc<Mutex<EchoSuppressor>>,
        on_config_changed: Option<ConfigChangedCallback>,
        on_ecosystem_state: Option<EcosystemStateCallback>,
        on_speak_event: Option<SpeakEventCallback>,
        auto_start_owod_components: bool,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        validate_unix_socket_path(&socket_path)?;
        ensure_existing_path_not_unsafe(&socket_path)?;
        prepare_socket_directory(&socket_path)?;

        let listener = bind_with_stale_cleanup(&socket_path)?;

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
        let file_type = meta.file_type();
        let actual_mode = meta.permissions().mode() & 0o777;
        if file_type.is_symlink() || !file_type.is_socket() || actual_mode != CONTROL_SOCKET_MODE {
            if file_type.is_socket() && !file_type.is_symlink() {
                let _ = fs::remove_file(&socket_path);
            }
            return Err(ControlError::UnsafeSocketPath {
                path: socket_path,
                reason: format!(
                    "expected non-symlink socket with mode 0o{CONTROL_SOCKET_MODE:03o}, found 0o{actual_mode:03o}"
                ),
            });
        }
        let bound_identity = (meta.dev(), meta.ino());

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));
        let health_overflow_clients = Arc::new(AtomicUsize::new(0));
        let approvals = Arc::new(Mutex::new(McpApprovalQueue::new()));
        let consumed_approval_tokens = Arc::new(Mutex::new(HashSet::<String>::new()));
        let dispatch_arc: DispatchFn = Arc::new(dispatcher);
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_socket_path = Arc::new(socket_path.clone());
        let thread_stage_hub = stage_hub.clone();
        let listener_pty_stream_hub = pty_stream_bridge.as_ref().map(|bridge| Arc::clone(&bridge.hub));
        let thread_approvals = Arc::clone(&approvals);
        let thread_consumed_tokens = Arc::clone(&consumed_approval_tokens);

        let owod_client = if should_auto_connect_owod(&socket_path) {
            let owod_policy = Arc::clone(&policy);
            let owod_policy_provider = Arc::new(move || read_policy_or_fail_closed(&owod_policy));
            let mut owod_config = OwodClientConfig::with_defaults(
                owod_policy_provider,
                Arc::clone(&heartbeat),
                Arc::clone(&pty_sessions),
                Arc::clone(&approvals),
                on_card_staged.clone(),
                Arc::clone(&dispatch_arc),
            );
            owod_config.echo_suppressor = echo_suppressor;
            owod_config.on_config_changed = on_config_changed;
            owod_config.on_ecosystem_state = on_ecosystem_state;
            owod_config.on_speak_event = on_speak_event;
            owod_config.auto_start_installed_components = auto_start_owod_components;
            match OwodClientHandle::spawn(owod_config) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "control_socket", None, None, &format!("owo-mux: owod client disabled (standalone mode): {err}"));
                    None
                }
            }
        } else {
            None
        };

        let accept_policy = Arc::clone(&policy);
        let accept_thread = thread::Builder::new()
            .name("owo-mux-control-sock".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    accept_policy,
                    thread_socket_path,
                    heartbeat,
                    pty_sessions,
                    thread_stage_hub,
                    pty_stream_bridge,
                    thread_approvals,
                    thread_consumed_tokens,
                    on_card_staged,
                    dispatch_arc,
                    thread_shutdown,
                    active_clients,
                    health_overflow_clients,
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
            stage_hub,
            pty_stream_hub: listener_pty_stream_hub,
            approvals,
            owod_client,
            accept_thread: Some(accept_thread),
        })
    }

    /// Returns the live Unix domain socket path bound by this listener.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns a shared handle to the listener's Pillar 5 `McpApprovalQueue`.
    pub fn approvals(&self) -> Arc<Mutex<McpApprovalQueue>> {
        Arc::clone(&self.approvals)
    }

    /// Returns `true` when the optional background `owod.sock` client is active.
    pub fn has_owod_client(&self) -> bool {
        self.owod_client.is_some()
    }

    /// Publishes a live [`owo_mux_core::MuxLiveStateSnapshot`] to `owod` `StateTable` when connected
    /// (no-op in Pillar 1 standalone mode).
    pub fn publish_mux_state(&self, snapshot: &owo_mux_core::MuxLiveStateSnapshot) {
        if let Some(ref client) = self.owod_client
            && let Err(err) = client.publish_state(snapshot)
        {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "control_socket", None, None, &format!("owo-mux: skipped owod state.publish ({err})"));
        }
    }
}

impl Drop for UnixControlListener {
    fn drop(&mut self) {
        self.owod_client.take();
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(hub) = &self.stage_hub {
            hub.shutdown();
        }
        if let Some(hub) = &self.pty_stream_hub {
            hub.shutdown();
        }
        // Verify socket identity BEFORE connecting to wake the blocking `accept()` so we never poke another instance.
        let owns_socket = fs::symlink_metadata(&self.socket_path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.bound_identity);
        if owns_socket {
            let _ = UnixStream::connect(&self.socket_path);
        }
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

/// Verifies that any pre-existing filesystem entry at `socket_path` is a direct Unix domain socket (never a symlink or regular file).
fn ensure_existing_path_not_unsafe(socket_path: &Path) -> Result<(), ControlError> {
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
    Ok(())
}

/// Creates or validates the parent directory of `socket_path` as a non-symlink directory,
/// tightening `owo`, `owo/mux`, and dedicated parent directories to `0o700`.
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

    ensure_private_directory_strict(parent).map_err(|(context, err)| {
        if err.kind() == ErrorKind::InvalidInput {
            ControlError::UnsafeSocketPath {
                path: parent.to_path_buf(),
                reason: format!(
                    "control socket parent path must be a real directory, not a symlink ({context})"
                ),
            }
        } else {
            ControlError::Io {
                context,
                message: err.to_string(),
            }
        }
    })
}

/// Binds `socket_path`, removing a dead stale socket after probing while returning `ControlError::AlreadyListening` if a live listener responds.
fn bind_with_stale_cleanup(socket_path: &Path) -> Result<UnixListener, ControlError> {
    match UnixListener::bind(socket_path) {
        Ok(listener) => Ok(listener),
        Err(err) if err.kind() == ErrorKind::AddrInUse => {
            ensure_existing_path_not_unsafe(socket_path)?;
            match UnixStream::connect(socket_path) {
                Ok(_live_stream) => Err(ControlError::AlreadyListening {
                    path: socket_path.to_path_buf(),
                }),
                Err(probe_err)
                    if matches!(
                        probe_err.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    ) =>
                {
                    if let Err(remove_err) = fs::remove_file(socket_path)
                        && remove_err.kind() != ErrorKind::NotFound
                    {
                        return Err(ControlError::Io {
                            context: format!("remove stale socket {}", socket_path.display()),
                            message: remove_err.to_string(),
                        });
                    }
                    UnixListener::bind(socket_path).map_err(|retry_err| {
                        if retry_err.kind() == ErrorKind::AddrInUse {
                            ControlError::AlreadyListening {
                                path: socket_path.to_path_buf(),
                            }
                        } else {
                            ControlError::Io {
                                context: format!("bind control socket {}", socket_path.display()),
                                message: retry_err.to_string(),
                            }
                        }
                    })
                }
                Err(probe_err) => Err(ControlError::Io {
                    context: format!("probe existing socket {}", socket_path.display()),
                    message: probe_err.to_string(),
                }),
            }
        }
        Err(err) => Err(ControlError::Io {
            context: format!("bind control socket {}", socket_path.display()),
            message: err.to_string(),
        }),
    }
}

/// RAII guard that decrements a concurrent client slot counter on drop.
struct ActiveClientGuard {
    /// Shared active-client slot counter decremented when the handler thread exits.
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Atomically claims one client slot up to `limit`, returning `None` when the pool is saturated.
fn try_acquire_slot(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ActiveClientGuard> {
    let mut current = counter.load(Ordering::SeqCst);
    while current < limit {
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

/// Reads the live `McpPolicy` from `policy`, failing closed to `McpPolicyTier::Off` if poisoned.
fn read_policy_or_fail_closed(policy: &RwLock<McpPolicy>) -> McpPolicy {
    policy.read().map(|guard| *guard).unwrap_or(McpPolicy {
        tier: McpPolicyTier::Off,
        allow_orchestrate: false,
        deny_pty_descendants: true,
        verify_peer_token: true,
        prompt_user_staging: false,
    })
}

/// Accepts incoming Unix socket clients until `shutdown` is signaled, verifying peer UID and
/// process ancestry before routing requests across general and health-overflow pools.
#[allow(clippy::too_many_arguments)]
fn accept_loop(
    listener: UnixListener,
    policy: Arc<RwLock<McpPolicy>>,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
    pty_sessions: PtySessionPidProvider,
    stage_hub: Option<Arc<StageRectHub>>,
    pty_stream_bridge: Option<PtyStreamBridge>,
    approvals: Arc<Mutex<McpApprovalQueue>>,
    consumed_approval_tokens: Arc<Mutex<HashSet<String>>>,
    on_card_staged: Option<ApprovalStagedCallback>,
    dispatcher: DispatchFn,
    shutdown: Arc<AtomicBool>,
    active_clients: Arc<AtomicUsize>,
    health_overflow_clients: Arc<AtomicUsize>,
) {
    apply_thread_qos(ThreadQosClass::Utility);
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let current_policy = read_policy_or_fail_closed(&policy);
                if let Err(err) = verify_peer_for_policy(&stream, current_policy.verify_peer_token)
                {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control socket rejected peer: {err}"));
                    continue;
                }
                let (peer_origin, peer_session_id) =
                    classify_stream_peer_origin(&stream, &pty_sessions);
                if let Some(slot_guard) =
                    try_acquire_slot(&active_clients, MAX_CONCURRENT_CONTROL_CLIENTS)
                {
                    let client_policy = Arc::clone(&policy);
                    let client_dispatch = Arc::clone(&dispatcher);
                    let client_socket_path = Arc::clone(&socket_path);
                    let client_heartbeat = Arc::clone(&heartbeat);
                    let client_stage_hub = stage_hub.clone();
                    let client_pty_bridge = pty_stream_bridge.clone();
                    let client_approvals = Arc::clone(&approvals);
                    let client_consumed_tokens = Arc::clone(&consumed_approval_tokens);
                    let client_on_card_staged = on_card_staged.clone();
                    let client_shutdown = Arc::clone(&shutdown);
                    let peer_token_verified = current_policy.verify_peer_token;
                    let spawn_result = thread::Builder::new()
                        .name("owo-mux-control-client".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = slot_guard;
                            handle_client_stream(
                                stream,
                                client_policy,
                                peer_token_verified,
                                peer_origin,
                                peer_session_id,
                                client_socket_path,
                                client_heartbeat,
                                client_stage_hub,
                                client_pty_bridge,
                                client_approvals,
                                client_consumed_tokens,
                                client_on_card_staged,
                                client_shutdown,
                                client_dispatch,
                            );
                        });
                    if let Err(err) = spawn_result {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux failed to spawn control client thread: {err}"));
                    }
                    continue;
                }

                // When all general client slots are occupied (e.g. blocked `tools/call` requests during
                // a UI stall), use a dedicated overflow pool to serve one-shot `"health"`/`"ping"` probes
                // while rejecting `tools/call` as busy (`PROG-013`).
                if let Some(overflow_guard) =
                    try_acquire_slot(&health_overflow_clients, MAX_HEALTH_OVERFLOW_CLIENTS)
                {
                    let client_policy = Arc::clone(&policy);
                    let client_socket_path = Arc::clone(&socket_path);
                    let client_heartbeat = Arc::clone(&heartbeat);
                    let spawn_result = thread::Builder::new()
                        .name("owo-mux-health-overflow".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = overflow_guard;
                            handle_health_overflow_stream(
                                stream,
                                client_policy,
                                peer_origin,
                                client_socket_path,
                                client_heartbeat,
                            );
                        });
                    if let Err(err) = spawn_result {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux failed to spawn health overflow thread: {err}"));
                    }
                    continue;
                }

                let mut busy_stream = stream;
                let busy_line = jsonrpc_error_line(
                    JsonValue::Null,
                    JSONRPC_INTERNAL_ERROR,
                    "control socket busy: too many concurrent clients",
                );
                let _ = writeln!(busy_stream, "{busy_line}");
            }
            Err(err) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control socket accept error: {err}"));
            }
        }
    }
}

/// Checks that a connecting Unix socket peer's effective UID matches this process's effective UID (`CHARTER.md` Pillar 2).
pub fn check_peer_euid_match(peer_uid: u32, self_uid: u32) -> Result<(), String> {
    if peer_uid != self_uid {
        return Err(format!(
            "rejected control socket peer uid {peer_uid} (expected {self_uid})"
        ));
    }
    Ok(())
}

/// Verifies `getpeereid(3)` effective UID equality on `fd` (unconditionally enforced).
#[cfg(target_os = "macos")]
fn verify_peer_euid_raw_fd(fd: c_int) -> Result<(), String> {
    owo_mux_core::verify_peer_uid_raw_fd(fd).map(|_| ())
}

/// Verifies peer UID unconditionally and enforces `LOCAL_PEERTOKEN` + `Security.framework`
/// code-signing verification only when `verify_peer_token` is `true`.
#[cfg(target_os = "macos")]
fn verify_peer_for_policy(stream: &UnixStream, verify_peer_token: bool) -> Result<(), String> {
    let fd = stream.as_raw_fd();
    owo_mux_core::verify_peer_uid_raw_fd(fd)?;
    if verify_peer_token {
        owo_mux_core::verify_peer_code_signing_raw_fd(fd)?;
    }
    Ok(())
}

/// Non-macOS fail-closed stub for peer policy verification.
#[cfg(not(target_os = "macos"))]
fn verify_peer_for_policy(_stream: &UnixStream, _verify_peer_token: bool) -> Result<(), String> {
    Err("peer UID verification requires macOS".into())
}

/// Verifies that the Unix domain socket peer's effective UID matches this process (`CHARTER.md` Pillar 2).
#[cfg(target_os = "macos")]
pub fn verify_peer_euid(stream: &UnixStream) -> Result<(), String> {
    verify_peer_euid_raw_fd(stream.as_raw_fd())
}

/// Non-macOS stub failing closed on auxiliary platforms while Apple Silicon macOS enforces
/// `getpeereid` and `LOCAL_PEERTOKEN` verification.
#[cfg(not(target_os = "macos"))]
pub fn verify_peer_euid(_stream: &UnixStream) -> Result<(), String> {
    Err("peer UID and LOCAL_PEERTOKEN verification requires macOS".into())
}

/// macOS `<sys/proc_info.h>` `struct proc_bsdinfo` returned by `proc_pidinfo(PROC_PIDTBSDINFO)`.
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; MACOS_MAXCOMLEN],
    pbi_name: [u8; 2 * MACOS_MAXCOMLEN],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

#[cfg(target_os = "macos")]
const _: () = assert!(std::mem::size_of::<ProcBsdInfo>() == EXPECTED_PROC_BSDINFO_BYTES);

/// Queries the connecting Unix domain socket peer's PID via macOS `getsockopt(SOL_LOCAL, LOCAL_PEERPID)`.
///
/// Safety invariants: `stream.as_raw_fd()` is a live Unix socket descriptor owned by `stream`,
/// `peer_pid` is a valid writable `c_int`, and `len` is initialized to `size_of::<c_int>()`.
#[cfg(target_os = "macos")]
fn query_peer_pid(stream: &UnixStream) -> Option<u32> {
    unsafe extern "C" {
        fn getsockopt(
            socket: c_int,
            level: c_int,
            option_name: c_int,
            option_value: *mut c_void,
            option_len: *mut u32,
        ) -> c_int;
    }
    let mut peer_pid: c_int = 0;
    let mut len = u32::try_from(std::mem::size_of::<c_int>()).ok()?;
    let rc = unsafe {
        getsockopt(
            stream.as_raw_fd(),
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut peer_pid as *mut c_int).cast::<c_void>(),
            &mut len,
        )
    };
    if rc != 0 || usize::try_from(len).ok() != Some(std::mem::size_of::<c_int>()) || peer_pid <= 0 {
        return None;
    }
    u32::try_from(peer_pid).ok()
}

/// Queries `(ppid, Option<controlling_tty_dev>)` for `pid` via macOS `proc_pidinfo(PROC_PIDTBSDINFO)`.
///
/// Safety invariants: `ProcBsdInfo` is a `#[repr(C)]` POD struct matching `<sys/proc_info.h>`
/// whose compile-time size equals `EXPECTED_PROC_BSDINFO_BYTES` (136 bytes).
#[cfg(target_os = "macos")]
fn query_process_bsd_info(pid: u32) -> Option<(u32, Option<u32>)> {
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
    }
    let pid_i32 = c_int::try_from(pid).ok()?;
    if pid_i32 <= 0 {
        return None;
    }
    let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
    let buf_size = c_int::try_from(std::mem::size_of::<ProcBsdInfo>()).ok()?;
    let written = unsafe {
        proc_pidinfo(
            pid_i32,
            PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
            buf_size,
        )
    };
    if written != buf_size {
        return None;
    }
    let tdev = (info.e_tdev != 0 && info.e_tdev != u32::MAX).then_some(info.e_tdev);
    Some((info.pbi_ppid, tdev))
}

/// Fallback parent-PID lookup via macOS `sysctl([CTL_KERN, KERN_PROC, KERN_PROC_PID, pid])`.
///
/// `proc_pidinfo(PROC_PIDTBSDINFO)` returns `EPERM` when walking across a cross-UID ancestor
/// such as a root-owned `sshd-session [priv]` process; `KERN_PROC_PID` reads the kernel-owned
/// `kinfo_proc.kp_eproc.e_ppid` across UID boundaries while still failing closed on missing PIDs.
#[cfg(target_os = "macos")]
fn query_parent_pid_via_sysctl(pid: u32) -> Option<u32> {
    const CTL_KERN: c_int = 1;
    const KERN_PROC: c_int = 14;
    const KERN_PROC_PID: c_int = 1;
    const KINFO_PROC_BYTES: usize = 648;
    const KINFO_PROC_PPID_OFFSET: usize = 560;

    unsafe extern "C" {
        fn sysctl(
            name: *mut c_int,
            namelen: u32,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    let pid_i32 = c_int::try_from(pid).ok()?;
    if pid_i32 <= 0 {
        return None;
    }
    let mut mib = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid_i32];
    let mut buf = [0u8; KINFO_PROC_BYTES];
    let mut len = buf.len();
    let rc = unsafe {
        sysctl(
            mib.as_mut_ptr(),
            4,
            buf.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len != KINFO_PROC_BYTES {
        return None;
    }
    let ppid_bytes: [u8; 4] = buf[KINFO_PROC_PPID_OFFSET..KINFO_PROC_PPID_OFFSET + 4]
        .try_into()
        .ok()?;
    let ppid = i32::from_ne_bytes(ppid_bytes);
    u32::try_from(ppid).ok()
}

/// Classifies whether an accepted `UnixStream` originates from inside an active OwO Mux PTY and
/// resolves its owning `SessionId`, failing closed (`ControlPeerOrigin::Unverified`) on errors.
#[cfg(target_os = "macos")]
fn classify_stream_peer_origin(
    stream: &UnixStream,
    pty_sessions: &PtySessionPidProvider,
) -> (ControlPeerOrigin, Option<SessionId>) {
    let Some(peer_pid) = query_peer_pid(stream) else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let Some(snapshot) = pty_sessions() else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let Some((_, peer_tdev)) = query_process_bsd_info(peer_pid) else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let mut tdev_to_root_pid: HashMap<u32, u32> = HashMap::new();
    for &root_pid in snapshot.session_by_root_pid.keys() {
        if let Some((_, Some(tdev))) = query_process_bsd_info(root_pid) {
            tdev_to_root_pid.entry(tdev).or_insert(root_pid);
        }
    }
    for &root_pid in &snapshot.root_pids {
        if let Some((_, Some(tdev))) = query_process_bsd_info(root_pid) {
            tdev_to_root_pid.entry(tdev).or_insert(root_pid);
        }
    }
    classify_peer_origin_with_session(peer_pid, peer_tdev, &snapshot, &tdev_to_root_pid, |pid| {
        query_process_bsd_info(pid)
            .map(|(ppid, _)| ppid)
            .or_else(|| query_parent_pid_via_sysctl(pid))
    })
}

/// Non-macOS stub failing closed (`ControlPeerOrigin::Unverified`) on auxiliary platforms while macOS enforces `LOCAL_PEERPID`.
#[cfg(not(target_os = "macos"))]
fn classify_stream_peer_origin(
    _stream: &UnixStream,
    _pty_sessions: &PtySessionPidProvider,
) -> (ControlPeerOrigin, Option<SessionId>) {
    (ControlPeerOrigin::Unverified, None)
}

/// Serves a single bounded `"health"` or `"ping"` request on the overflow pool while rejecting tool dispatches as busy.
fn handle_health_overflow_stream(
    stream: UnixStream,
    policy: Arc<RwLock<McpPolicy>>,
    peer_origin: ControlPeerOrigin,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
) {
    if stream.set_read_timeout(Some(HEALTH_PROBE_TIMEOUT)).is_err()
        || stream
            .set_write_timeout(Some(HEALTH_PROBE_TIMEOUT))
            .is_err()
    {
        return;
    }
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    match read_bounded_line_raw(&mut reader, MAX_CONTROL_MESSAGE_BYTES, false) {
        Ok(Some(line)) if !line.trim().is_empty() => {
            let current_policy = read_policy_or_fail_closed(&policy);
            let response = handle_control_socket_line_with_health_origin_and_session(
                &line,
                current_policy,
                peer_origin,
                None,
                || {
                    heartbeat
                        .snapshot_now(
                            std::process::id(),
                            &socket_path,
                            current_policy.allow_orchestrate,
                        )
                        .to_json()
                },
                |_cmd| {
                    Err(ControlError::Io {
                        context: "control socket busy".into(),
                        message: "too many concurrent clients".into(),
                    })
                },
            );
            let _ = writeln!(writer, "{response}");
            let _ = writer.flush();
        }
        Err(ReadLineError::Parse(msg)) => {
            let err_line = jsonrpc_error_line(JsonValue::Null, JSONRPC_PARSE_ERROR, &msg);
            let _ = writeln!(writer, "{err_line}");
            let _ = writer.flush();
        }
        _ => {}
    }
}

/// RAII non-blocking self-pipe waking `poll(2)` immediately when `StageRectHub` pushes a snapshot.
#[cfg(target_os = "macos")]
struct StageWakePipe {
    /// Non-blocking read descriptor watched by `poll(2)`.
    read_fd: c_int,
    /// Non-blocking write descriptor poked by `StageRectHub` on state change.
    write_fd: c_int,
}

#[cfg(target_os = "macos")]
impl StageWakePipe {
    /// Creates a non-blocking Unix pipe pair for zero-polling event wakeups.
    fn new() -> io::Result<Self> {
        const F_GETFL: c_int = 3;
        const F_SETFL: c_int = 4;
        const O_NONBLOCK: c_int = 0x0004;
        unsafe extern "C" {
            fn pipe(fildes: *mut c_int) -> c_int;
            fn fcntl(fildes: c_int, cmd: c_int, ...) -> c_int;
            fn close(fildes: c_int) -> c_int;
        }
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for &fd in &fds {
            let flags = unsafe { fcntl(fd, F_GETFL) };
            if flags < 0 || unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
                let err = io::Error::last_os_error();
                let _ = unsafe { close(fds[0]) };
                let _ = unsafe { close(fds[1]) };
                return Err(err);
            }
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    /// Drains all queued wake bytes from `read_fd` without blocking.
    fn drain(&self) {
        unsafe extern "C" {
            fn read(fildes: c_int, buf: *mut c_void, nbyte: usize) -> isize;
        }
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    /// Writes a single non-blocking wake byte to `write_fd` to interrupt `poll(2)`.
    fn poke(&self) {
        unsafe extern "C" {
            fn write(fildes: c_int, buf: *const c_void, nbyte: usize) -> isize;
        }
        let byte: u8 = 1;
        let _ = unsafe { write(self.write_fd, (&byte as *const u8).cast::<c_void>(), 1) };
    }
}

#[cfg(target_os = "macos")]
impl Drop for StageWakePipe {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn close(fildes: c_int) -> c_int;
        }
        let _ = unsafe { close(self.read_fd) };
        let _ = unsafe { close(self.write_fd) };
    }
}

/// Streams initial + change-only `StageRectSnapshot` NDJSON lines at 0% idle CPU using `poll(2)` + self-pipe.
#[cfg(target_os = "macos")]
fn handle_watch_stage_stream(
    writer: &mut UnixStream,
    response_id: JsonValue,
    session_id: SessionId,
    stage_hub: Option<Arc<StageRectHub>>,
    shutdown: Arc<AtomicBool>,
) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;
    const MSG_PEEK: c_int = 0x2;
    const MSG_DONTWAIT: c_int = 0x80;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: c_uint, timeout: c_int) -> c_int;
        fn recv(socket: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize;
    }

    let Some(hub) = stage_hub else {
        let err = ControlError::ExecutionFailed("stage watcher is unavailable".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    let Ok(wake_pipe) = StageWakePipe::new() else {
        let err = ControlError::ExecutionFailed("failed to allocate stage watcher pipe".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    let Some((subscription, initial)) = hub.subscribe(session_id, Some(wake_pipe.write_fd)) else {
        let err = ControlError::Core(CoreError::UnknownSession(session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    if writeln!(writer, "{}", initial.to_json().to_json_string()).is_err()
        || writer.flush().is_err()
    {
        return;
    }

    let sock_fd = writer.as_raw_fd();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let mut fds = [
            PollFd {
                fd: sock_fd,
                events: POLLIN | POLLHUP,
                revents: 0,
            },
            PollFd {
                fd: wake_pipe.read_fd,
                events: POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        if (fds[1].revents & POLLIN) != 0 {
            wake_pipe.drain();
            loop {
                match subscription.try_recv() {
                    Ok(Some(snapshot)) => {
                        if writeln!(writer, "{}", snapshot.to_json().to_json_string()).is_err()
                            || writer.flush().is_err()
                        {
                            return;
                        }
                    }
                    Ok(None) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => break,
                }
            }
        }

        if (fds[0].revents & (POLLHUP | POLLERR | POLLNVAL)) != 0 {
            break;
        }
        if (fds[0].revents & POLLIN) != 0 {
            let mut peek_byte: u8 = 0;
            let peeked = unsafe {
                recv(
                    sock_fd,
                    (&mut peek_byte as *mut u8).cast::<c_void>(),
                    1,
                    MSG_PEEK | MSG_DONTWAIT,
                )
            };
            if peeked == 0 {
                break;
            }
            if peeked < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != ErrorKind::WouldBlock && err.kind() != ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

/// Non-macOS fallback `watch-stage` handler blocking directly on the subscription channel.
#[cfg(not(target_os = "macos"))]
fn handle_watch_stage_stream(
    writer: &mut UnixStream,
    response_id: JsonValue,
    session_id: SessionId,
    stage_hub: Option<Arc<StageRectHub>>,
    shutdown: Arc<AtomicBool>,
) {
    let Some(hub) = stage_hub else {
        let err = ControlError::ExecutionFailed("stage watcher is unavailable".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    let Some((subscription, initial)) = hub.subscribe(session_id, None) else {
        let err = ControlError::Core(CoreError::UnknownSession(session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    if writeln!(writer, "{}", initial.to_json().to_json_string()).is_err()
        || writer.flush().is_err()
    {
        return;
    }
    while !shutdown.load(Ordering::SeqCst) {
        let Some(snapshot) = subscription.recv() else {
            break;
        };
        if writeln!(writer, "{}", snapshot.to_json().to_json_string()).is_err()
            || writer.flush().is_err()
        {
            break;
        }
    }
}

/// Writes one NDJSON `PtyStreamFrame` line and flushes `writer`, returning `false` on I/O failure.
fn write_pty_stream_frame(writer: &mut UnixStream, frame: &PtyStreamFrame) -> bool {
    writeln!(writer, "{}", frame.to_ndjson_line()).is_ok() && writer.flush().is_ok()
}

/// Emits PTY output bytes in bounded `<= MAX_PTY_STREAM_FRAME_BYTES` NDJSON `output` frames.
fn write_chunked_pty_output(writer: &mut UnixStream, bytes: &[u8]) -> bool {
    for chunk in bytes.chunks(MAX_PTY_STREAM_FRAME_BYTES) {
        if !write_pty_stream_frame(
            writer,
            &PtyStreamFrame::Output {
                bytes: chunk.to_vec(),
            },
        ) {
            return false;
        }
    }
    true
}

/// Handles one incoming peer NDJSON line on an upgraded `ctl/pty_stream_attach` stream.
#[allow(clippy::too_many_arguments)]
fn process_pty_stream_peer_line(
    line: &str,
    session_id: SessionId,
    current_mode: &mut PtyStreamMode,
    subscription: &owo_mux_core::PtyStreamSubscription,
    policy: &Arc<RwLock<McpPolicy>>,
    approvals: &Arc<Mutex<McpApprovalQueue>>,
    consumed_approval_tokens: &Arc<Mutex<HashSet<String>>>,
    bridge: &PtyStreamBridge,
    writer: &mut UnixStream,
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    if let Some(upgrade_result) = parse_control_pty_stream_attach_request(trimmed) {
        match upgrade_result {
            Ok((_id, upgrade_req)) => {
                if upgrade_req.session_id != session_id {
                    return write_pty_stream_frame(
                        writer,
                        &PtyStreamFrame::Error {
                            code: "invalid_upgrade".into(),
                            message: "in-band elevation must target the attached session_id".into(),
                        },
                    );
                }
                let current_policy = read_policy_or_fail_closed(policy);
                if !current_policy.allow_orchestrate {
                    return write_pty_stream_frame(
                        writer,
                        &PtyStreamFrame::Error {
                            code: "unauthorized".into(),
                            message: "allow_orchestrate is required for pty_stream_attach".into(),
                        },
                    );
                }
                if let Err(reason) = verify_and_consume_pty_stream_approval(
                    &upgrade_req.approval_id,
                    upgrade_req.session_id,
                    upgrade_req.mode,
                    approvals,
                    bridge.approvals_dir.as_deref(),
                    consumed_approval_tokens,
                ) {
                    return write_pty_stream_frame(
                        writer,
                        &PtyStreamFrame::Error {
                            code: "unauthorized".into(),
                            message: reason,
                        },
                    );
                }
                if subscription.update_mode(upgrade_req.mode, upgrade_req.peer_label) {
                    *current_mode = upgrade_req.mode;
                }
                return true;
            }
            Err((_id, err)) => {
                return write_pty_stream_frame(
                    writer,
                    &PtyStreamFrame::Error {
                        code: "invalid_frame".into(),
                        message: err.to_string(),
                    },
                );
            }
        }
    }

    match parse_pty_stream_frame(trimmed) {
        Ok(PtyStreamFrame::Stdin { bytes }) => {
            if *current_mode != PtyStreamMode::Drive {
                return write_pty_stream_frame(
                    writer,
                    &PtyStreamFrame::Error {
                        code: "stdin_forbidden".into(),
                        message: "stdin frames are hard-rejected in watch mode".into(),
                    },
                );
            }
            if !read_policy_or_fail_closed(policy).allow_orchestrate {
                return write_pty_stream_frame(
                    writer,
                    &PtyStreamFrame::Error {
                        code: "unauthorized".into(),
                        message: "allow_orchestrate was revoked".into(),
                    },
                );
            }
            if let Err(err) = (bridge.write_stdin)(session_id, bytes) {
                return write_pty_stream_frame(
                    writer,
                    &PtyStreamFrame::Error {
                        code: "write_failed".into(),
                        message: err.to_string(),
                    },
                );
            }
            true
        }
        Ok(PtyStreamFrame::Resize { .. }) => write_pty_stream_frame(
            writer,
            &PtyStreamFrame::Error {
                code: "resize_forbidden".into(),
                message: "peer resize frames are hard-rejected; host owns terminal dimensions"
                    .into(),
            },
        ),
        Ok(PtyStreamFrame::Output { .. }) | Ok(PtyStreamFrame::Error { .. }) => {
            write_pty_stream_frame(
                writer,
                &PtyStreamFrame::Error {
                    code: "invalid_frame".into(),
                    message: "peers may only send stdin frames or in-band elevation requests"
                        .into(),
                },
            )
        }
        Err(err) => write_pty_stream_frame(
            writer,
            &PtyStreamFrame::Error {
                code: "invalid_frame".into(),
                message: err.to_string(),
            },
        ),
    }
}

/// Upgrades a validated `ctl/pty_stream_attach` socket to bidirectional NDJSON framing at 0% idle CPU using `poll(2)`.
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn handle_pty_stream_attach(
    writer: &mut UnixStream,
    buffered_peer_bytes: Vec<u8>,
    response_id: JsonValue,
    request: PtyStreamAttachRequest,
    policy: Arc<RwLock<McpPolicy>>,
    approvals: Arc<Mutex<McpApprovalQueue>>,
    consumed_approval_tokens: Arc<Mutex<HashSet<String>>>,
    bridge: PtyStreamBridge,
    shutdown: Arc<AtomicBool>,
) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;
    const MSG_DONTWAIT: c_int = 0x80;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: c_uint, timeout: c_int) -> c_int;
        fn recv(socket: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize;
    }

    let Ok(wake_pipe) = StageWakePipe::new().map(Arc::new) else {
        let err = ControlError::ExecutionFailed("failed to allocate pty stream wake pipe".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    let wake_pipe_cb = Arc::clone(&wake_pipe);
    let wake_cb: owo_mux_core::PtyStreamWakeCallback = Arc::new(move || wake_pipe_cb.poke());

    let Some((subscription, initial_size)) = bridge.hub.subscribe(
        request.session_id,
        request.mode,
        request.peer_label.clone(),
        Some(wake_cb),
    ) else {
        let err = ControlError::Core(CoreError::UnknownSession(request.session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    if !write_pty_stream_frame(
        writer,
        &PtyStreamFrame::Resize {
            cols: initial_size.cols(),
            rows: initial_size.rows(),
        },
    ) {
        return;
    }

    let mut current_mode = request.mode;
    let mut incoming_buf = buffered_peer_bytes;
    let process_complete_lines = |buf: &mut Vec<u8>,
                                      mode: &mut PtyStreamMode,
                                      writer: &mut UnixStream|
     -> bool {
        while let Some(newline_idx) = buf.iter().position(|&b| b == b'\n') {
            let raw_line: Vec<u8> = buf.drain(..=newline_idx).collect();
            let line = match String::from_utf8(raw_line) {
                Ok(text) => text,
                Err(_) => {
                    if !write_pty_stream_frame(
                        writer,
                        &PtyStreamFrame::Error {
                            code: "invalid_frame".into(),
                            message: "stream frame must be valid UTF-8".into(),
                        },
                    ) {
                        return false;
                    }
                    continue;
                }
            };
            if !process_pty_stream_peer_line(
                &line,
                request.session_id,
                mode,
                &subscription,
                &policy,
                &approvals,
                &consumed_approval_tokens,
                &bridge,
                writer,
            ) {
                return false;
            }
        }
        true
    };

    if !process_complete_lines(&mut incoming_buf, &mut current_mode, writer) {
        return;
    }

    let sock_fd = writer.as_raw_fd();
    let mut read_chunk = [0u8; 4096];
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let mut fds = [
            PollFd {
                fd: sock_fd,
                events: POLLIN | POLLHUP,
                revents: 0,
            },
            PollFd {
                fd: wake_pipe.read_fd,
                events: POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        if (fds[1].revents & POLLIN) != 0 {
            wake_pipe.drain();
            loop {
                match subscription.try_recv() {
                    Ok(PtyStreamEvent::Output(bytes)) => {
                        if !write_chunked_pty_output(writer, &bytes) {
                            return;
                        }
                    }
                    Ok(PtyStreamEvent::Resize { cols, rows }) => {
                        if !write_pty_stream_frame(writer, &PtyStreamFrame::Resize { cols, rows }) {
                            return;
                        }
                    }
                    Ok(PtyStreamEvent::Closed) => {
                        let _ = write_pty_stream_frame(
                            writer,
                            &PtyStreamFrame::Error {
                                code: "session_closed".into(),
                                message: "target session closed".into(),
                            },
                        );
                        return;
                    }
                    Err(TryRecvError::Disconnected) => {
                        if subscription.was_dropped_for_backpressure() {
                            let _ = write_pty_stream_frame(
                                writer,
                                &PtyStreamFrame::Error {
                                    code: "backpressure".into(),
                                    message: "subscriber dropped due to slow consumption".into(),
                                },
                            );
                        }
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
        }

        if (fds[0].revents & POLLIN) != 0 {
            let mut peer_closed = false;
            loop {
                let n = unsafe {
                    recv(
                        sock_fd,
                        read_chunk.as_mut_ptr().cast::<c_void>(),
                        read_chunk.len(),
                        MSG_DONTWAIT,
                    )
                };
                if n > 0 {
                    let count = n as usize;
                    if incoming_buf.len().saturating_add(count) > MAX_CONTROL_MESSAGE_BYTES {
                        let _ = write_pty_stream_frame(
                            writer,
                            &PtyStreamFrame::Error {
                                code: "frame_too_large".into(),
                                message: "incoming stream frame exceeded maximum size".into(),
                            },
                        );
                        return;
                    }
                    incoming_buf.extend_from_slice(&read_chunk[..count]);
                    if !process_complete_lines(&mut incoming_buf, &mut current_mode, writer) {
                        return;
                    }
                } else if n == 0 {
                    peer_closed = true;
                    break;
                } else {
                    let err = io::Error::last_os_error();
                    if err.kind() == ErrorKind::WouldBlock {
                        break;
                    }
                    if err.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    peer_closed = true;
                    break;
                }
            }
            if peer_closed {
                break;
            }
        }

        if (fds[0].revents & (POLLHUP | POLLERR | POLLNVAL)) != 0 {
            break;
        }
    }
}

/// Non-macOS fallback `ctl/pty_stream_attach` handler streaming host events until disconnect or shutdown.
#[cfg(not(target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn handle_pty_stream_attach(
    writer: &mut UnixStream,
    _buffered_peer_bytes: Vec<u8>,
    response_id: JsonValue,
    request: PtyStreamAttachRequest,
    _policy: Arc<RwLock<McpPolicy>>,
    _approvals: Arc<Mutex<McpApprovalQueue>>,
    _consumed_approval_tokens: Arc<Mutex<HashSet<String>>>,
    bridge: PtyStreamBridge,
    shutdown: Arc<AtomicBool>,
) {
    let Some((subscription, initial_size)) = bridge.hub.subscribe(
        request.session_id,
        request.mode,
        request.peer_label.clone(),
        None,
    ) else {
        let err = ControlError::Core(CoreError::UnknownSession(request.session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    if !write_pty_stream_frame(
        writer,
        &PtyStreamFrame::Resize {
            cols: initial_size.cols(),
            rows: initial_size.rows(),
        },
    ) {
        return;
    }
    while !shutdown.load(Ordering::SeqCst) {
        match subscription.recv() {
            Some(PtyStreamEvent::Output(bytes)) => {
                if !write_chunked_pty_output(writer, &bytes) {
                    break;
                }
            }
            Some(PtyStreamEvent::Resize { cols, rows }) => {
                if !write_pty_stream_frame(writer, &PtyStreamFrame::Resize { cols, rows }) {
                    break;
                }
            }
            Some(PtyStreamEvent::Closed) | None => break,
        }
    }
}

/// Looks up the parent PID of `pid` for PTY ancestry authorization on macOS.
#[cfg(target_os = "macos")]
fn lookup_parent_pid(pid: u32) -> Option<u32> {
    query_process_bsd_info(pid)
        .map(|(ppid, _)| ppid)
        .or_else(|| query_parent_pid_via_sysctl(pid))
}

/// Non-macOS fail-closed parent-PID stub.
#[cfg(not(target_os = "macos"))]
fn lookup_parent_pid(_pid: u32) -> Option<u32> {
    None
}

/// Serves line-delimited JSON-RPC control, health, and streaming `watch-stage` requests on a general-pool client socket until EOF, error, or I/O timeout.
#[allow(clippy::too_many_arguments)]
fn handle_client_stream(
    stream: UnixStream,
    policy: Arc<RwLock<McpPolicy>>,
    mut peer_token_verified: bool,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
    stage_hub: Option<Arc<StageRectHub>>,
    pty_stream_bridge: Option<PtyStreamBridge>,
    approvals: Arc<Mutex<McpApprovalQueue>>,
    consumed_approval_tokens: Arc<Mutex<HashSet<String>>>,
    on_card_staged: Option<ApprovalStagedCallback>,
    shutdown: Arc<AtomicBool>,
    dispatcher: DispatchFn,
) {
    if let Err(err) = stream.set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control client set_read_timeout failed: {err}"));
        return;
    }
    if let Err(err) = stream.set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control client set_write_timeout failed: {err}"));
        return;
    }

    let mut writer = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(err) => {
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control client try_clone failed: {err}"));
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    loop {
        match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Some(watch_result) = parse_control_watch_stage_request(&line) {
                    match watch_result {
                        Ok((response_id, session_id)) => {
                            handle_watch_stage_stream(
                                &mut writer,
                                response_id,
                                session_id,
                                stage_hub,
                                shutdown,
                            );
                        }
                        Err((error_id, err)) => {
                            let err_line =
                                jsonrpc_error_line(error_id, err.jsonrpc_code(), &err.to_string());
                            let _ = writeln!(writer, "{err_line}");
                            let _ = writer.flush();
                        }
                    }
                    break;
                }
                if let Some(attach_result) = parse_control_pty_stream_attach_request(&line) {
                    let current_policy = read_policy_or_fail_closed(&policy);
                    if current_policy.verify_peer_token
                        && !peer_token_verified
                        && let Err(err) = verify_peer_for_policy(reader.get_ref(), true)
                    {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control socket rejected peer on pty_stream_attach: {err}"));
                        break;
                    }
                    match attach_result {
                        Ok((response_id, request)) => {
                            if peer_origin != ControlPeerOrigin::External {
                                let err = ControlError::CapabilityDenied {
                                    tool: "pty_stream_attach".into(),
                                    tier: CapabilityTier::Orchestrate,
                                    reason: "ctl/pty_stream_attach requires ControlPeerOrigin::External"
                                        .into(),
                                };
                                let err_line = jsonrpc_error_line(
                                    response_id,
                                    err.jsonrpc_code(),
                                    &err.to_string(),
                                );
                                let _ = writeln!(writer, "{err_line}");
                                let _ = writer.flush();
                                break;
                            }
                            if !current_policy.allow_orchestrate {
                                let err = ControlError::CapabilityDenied {
                                    tool: "pty_stream_attach".into(),
                                    tier: CapabilityTier::Orchestrate,
                                    reason: "ctl/pty_stream_attach requires allow_orchestrate == true"
                                        .into(),
                                };
                                let err_line = jsonrpc_error_line(
                                    response_id,
                                    err.jsonrpc_code(),
                                    &err.to_string(),
                                );
                                let _ = writeln!(writer, "{err_line}");
                                let _ = writer.flush();
                                break;
                            }
                            let Some(bridge) = pty_stream_bridge else {
                                let err = ControlError::ExecutionFailed(
                                    "pty stream bridge is unavailable".into(),
                                );
                                let err_line = jsonrpc_error_line(
                                    response_id,
                                    err.jsonrpc_code(),
                                    &err.to_string(),
                                );
                                let _ = writeln!(writer, "{err_line}");
                                let _ = writer.flush();
                                break;
                            };
                            if let Err(reason) = verify_and_consume_pty_stream_approval(
                                &request.approval_id,
                                request.session_id,
                                request.mode,
                                &approvals,
                                bridge.approvals_dir.as_deref(),
                                &consumed_approval_tokens,
                            ) {
                                let err = ControlError::CapabilityDenied {
                                    tool: "pty_stream_attach".into(),
                                    tier: CapabilityTier::Orchestrate,
                                    reason,
                                };
                                let err_line = jsonrpc_error_line(
                                    response_id,
                                    err.jsonrpc_code(),
                                    &err.to_string(),
                                );
                                let _ = writeln!(writer, "{err_line}");
                                let _ = writer.flush();
                                break;
                            }
                            let buffered_peer_bytes = reader.buffer().to_vec();
                            handle_pty_stream_attach(
                                &mut writer,
                                buffered_peer_bytes,
                                response_id,
                                request,
                                policy,
                                approvals,
                                consumed_approval_tokens,
                                bridge,
                                shutdown,
                            );
                        }
                        Err((error_id, err)) => {
                            let err_line =
                                jsonrpc_error_line(error_id, err.jsonrpc_code(), &err.to_string());
                            let _ = writeln!(writer, "{err_line}");
                            let _ = writer.flush();
                        }
                    }
                    break;
                }
                let current_policy = read_policy_or_fail_closed(&policy);
                if current_policy.verify_peer_token && !peer_token_verified {
                    if let Err(err) = verify_peer_for_policy(reader.get_ref(), true) {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "control_socket", None, None, &format!("owo-mux control socket rejected peer on policy reload: {err}"));
                        break;
                    }
                    peer_token_verified = true;
                }
                let response = handle_control_socket_line_with_approvals_and_targets(
                    &line,
                    current_policy,
                    peer_origin,
                    peer_session_id,
                    |session_id| {
                        stage_hub
                            .as_ref()
                            .and_then(|hub| hub.external_app_target(session_id))
                    },
                    lookup_parent_pid,
                    &approvals,
                    |card| {
                        if let Some(callback) = &on_card_staged {
                            callback(card);
                        }
                    },
                    || {
                        heartbeat
                            .snapshot_now(
                                std::process::id(),
                                &socket_path,
                                current_policy.allow_orchestrate,
                            )
                            .to_json()
                    },
                    |cmd| dispatcher(cmd),
                );
                if writeln!(writer, "{response}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err @ ControlError::ParseError(_)) => {
                let err_line =
                    jsonrpc_error_line(JsonValue::Null, err.jsonrpc_code(), &err.to_string());
                if writeln!(writer, "{err_line}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Real `ControlServer` adapter proxying validated commands to the running GPUI app over `control.sock`.
#[derive(Debug, Clone)]
pub struct UnixControlClient {
    /// Filesystem path of the target `control.sock` Unix domain socket.
    socket_path: PathBuf,
}

impl UnixControlClient {
    /// Creates a `UnixControlClient` targeting `socket_path`.
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    /// Connects to `self.socket_path` after verifying socket safety and peer EUID.
    fn connect_stream(&self) -> Result<(UnixStream, &Path), ControlError> {
        let path = self.socket_path.as_path();
        verify_client_socket_safety(path)?;
        let stream = UnixStream::connect(path).map_err(|err| ControlError::ServerUnavailable {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        verify_peer_euid(&stream).map_err(|reason| ControlError::UnsafeSocketPath {
            path: path.to_path_buf(),
            reason,
        })?;
        Ok((stream, path))
    }

    /// Probes the live `control.sock` listener's `tools/list` to check whether this peer (verified via
    /// kernel `LOCAL_PEERPID`, such as an OwO Helper PTY) is authorized to stage orchestrate tools.
    /// Fails closed (`false`) if the socket is unavailable or does not advertise `owo_mux_create_session`.
    pub fn probe_server_stages_orchestrate(&self) -> bool {
        let Ok((mut stream, _)) = self.connect_stream() else {
            return false;
        };
        if stream.set_read_timeout(Some(HEALTH_PROBE_TIMEOUT)).is_err()
            || stream
                .set_write_timeout(Some(HEALTH_PROBE_TIMEOUT))
                .is_err()
        {
            return false;
        }
        let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        if writeln!(stream, "{request}").is_err() || stream.flush().is_err() {
            return false;
        }
        let mut reader = BufReader::new(stream);
        let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) else {
            return false;
        };
        let Ok(parsed) = parse_json(line.trim()) else {
            return false;
        };
        parsed
            .get("result")
            .and_then(|res| res.get("tools"))
            .and_then(JsonValue::as_array)
            .is_some_and(|tools| {
                tools.iter().any(|tool| {
                    tool.get("name").and_then(JsonValue::as_str) == Some("owo_mux_create_session")
                })
            })
    }

    /// Executes a validated `ControlCommand` over the native `ctl/call` CLI channel on `control.sock`.
    pub fn execute_ctl(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        if let ControlCommand::CaptureScreenshot {
            window,
            open,
            output,
        } = command
        {
            return self.execute_client_screenshot(window, open, output, true);
        }
        self.send_command_with(command, encode_control_ctl_request)
    }

    /// Captures a target OwO Mux window PNG, preferring in-process macOS Metal capture over `control.sock`
    /// when `OWO_MUX_SCREENCAPTURE_BIN` is unset and falling back to `screencapture` only when overridden
    /// or when in-process capture is unavailable (`RULE-027`).
    fn execute_client_screenshot(
        &mut self,
        window: ScreenshotWindow,
        open: bool,
        output: Option<String>,
        use_ctl_channel: bool,
    ) -> Result<JsonValue, ControlError> {
        let encode: fn(i64, &ControlCommand) -> String = if use_ctl_channel {
            encode_control_ctl_request
        } else {
            encode_control_socket_request
        };

        let screencapture_override =
            std::env::var_os(SCREENCAPTURE_BIN_ENV).filter(|val| !val.is_empty());

        if screencapture_override.is_none() {
            let server_output = match output.as_deref() {
                Some(raw) => Some(resolve_client_screenshot_output_for_server(window, raw)?),
                None => None,
            };
            match self.send_command_with(
                ControlCommand::CaptureScreenshot {
                    window,
                    open,
                    output: server_output,
                },
                encode,
            ) {
                Ok(payload) => return Ok(payload),
                Err(err) if !should_fallback_to_screencapture(&err) => return Err(err),
                Err(_) => {}
            }
        }

        let initial_state = self.send_command_with(ControlCommand::GetState, encode)?;
        let mut window_id = extract_window_id_from_payload(&initial_state, window);

        if window_id.is_none() && window == ScreenshotWindow::Settings {
            if !open {
                return Err(ControlError::ExecutionFailed(
                    "Settings is not open; pass `--open` (or `open: true`) or open Settings via `owo mux navigate-ui` first".into(),
                ));
            }
            let nav_payload = self.send_command_with(
                ControlCommand::NavigateUi {
                    target: UiNavigationTarget::Settings {
                        open: true,
                        tab: None,
                    },
                },
                encode,
            )?;
            window_id = extract_window_id_from_payload(&nav_payload, window);
            for _ in 0..SETTINGS_WINDOW_ID_POLL_ATTEMPTS {
                if window_id.is_some() {
                    break;
                }
                thread::sleep(SETTINGS_WINDOW_ID_POLL_DELAY);
                let polled = self.send_command_with(ControlCommand::GetState, encode)?;
                window_id = extract_window_id_from_payload(&polled, window);
            }
        }

        let target_window_id = window_id.ok_or_else(|| {
            ControlError::ExecutionFailed(format!(
                "macOS CGWindowID for `{}` window is unavailable",
                window.as_str()
            ))
        })?;

        let resolved = plan_screenshot_output_path(window, output.as_deref())?;
        prepare_screenshot_parent_dir(&resolved)?;
        let output_path = resolved.path;
        let screencapture_bin = screencapture_override
            .map_or_else(|| PathBuf::from(DEFAULT_SCREENCAPTURE_BIN), PathBuf::from);

        let command_output = Command::new(&screencapture_bin)
            .arg("-l")
            .arg(target_window_id.to_string())
            .arg("-x")
            .arg("-o")
            .arg(&output_path)
            .output()
            .map_err(|err| ControlError::Io {
                context: format!("run {}", screencapture_bin.display()),
                message: err.to_string(),
            })?;

        if !command_output.status.success() {
            let stderr_text = String::from_utf8_lossy(&command_output.stderr)
                .trim()
                .to_string();
            let detail = if stderr_text.is_empty() {
                format!("screencapture exited with status {}", command_output.status)
            } else {
                format!("screencapture failed: {stderr_text}")
            };
            return Err(ControlError::ExecutionFailed(format!(
                "{detail}. {SCREEN_RECORDING_TCC_HINT}"
            )));
        }

        let bytes = validate_captured_png(&output_path)?;
        let mut out = BTreeMap::new();
        out.insert("window".into(), JsonValue::String(window.as_str().into()));
        out.insert(
            "window_id".into(),
            JsonValue::Integer(i64::from(target_window_id)),
        );
        out.insert(
            "path".into(),
            JsonValue::String(output_path.display().to_string()),
        );
        out.insert(
            "bytes".into(),
            JsonValue::Integer(i64::try_from(bytes).unwrap_or(i64::MAX)),
        );
        Ok(JsonValue::Object(out))
    }

    /// Sends one encoded JSON-RPC 2.0 request over `control.sock` and decodes its typed result (`RULE-027`).
    fn send_command_with(
        &mut self,
        command: ControlCommand,
        encode: fn(i64, &ControlCommand) -> String,
    ) -> Result<JsonValue, ControlError> {
        let tool_name = command.tool_name();
        let tier = command.tier();
        let request_line = encode(SOCKET_CLIENT_REQUEST_ID, &command);

        let (mut stream, connected_path) = self.connect_stream()?;
        stream
            .set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set control client read timeout".into(),
                message: err.to_string(),
            })?;
        stream
            .set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set control client write timeout".into(),
                message: err.to_string(),
            })?;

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
                path: connected_path.to_path_buf(),
                message: "control socket closed before replying".into(),
            });
        };

        decode_control_socket_response(SOCKET_CLIENT_REQUEST_ID, tool_name, tier, &response_line)
    }

    /// Subscribes to `ctl/watch_stage` over `control.sock` and writes each NDJSON `StageRectSnapshot`
    /// line immediately to `writer` until the session closes or the stream terminates.
    pub fn watch_stage_to_writer<W: Write>(
        &self,
        session_id: SessionId,
        writer: &mut W,
    ) -> Result<(), ControlError> {
        let request_line = encode_control_watch_stage_request(SOCKET_CLIENT_REQUEST_ID, session_id);

        let (mut stream, connected_path) = self.connect_stream()?;
        stream
            .set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set watch-stage initial read timeout".into(),
                message: err.to_string(),
            })?;
        stream
            .set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set watch-stage write timeout".into(),
                message: err.to_string(),
            })?;

        writeln!(stream, "{request_line}").map_err(|err| ControlError::Io {
            context: "write watch-stage request".into(),
            message: err.to_string(),
        })?;
        stream.flush().map_err(|err| ControlError::Io {
            context: "flush watch-stage request".into(),
            message: err.to_string(),
        })?;

        let mut reader = BufReader::new(stream);
        let Some(first_line) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? else {
            return Err(ControlError::ServerUnavailable {
                path: connected_path.to_path_buf(),
                message: "control socket closed before emitting initial stage snapshot".into(),
            });
        };
        let parsed_first = parse_json(&first_line)?;
        if parsed_first.get("error").is_some()
            && parsed_first.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0")
        {
            let _ = decode_control_socket_response(
                SOCKET_CLIENT_REQUEST_ID,
                "watch_stage",
                owo_mux_core::CapabilityTier::Read,
                &first_line,
            )?;
        }
        if let Err(err) = writeln!(writer, "{first_line}").and_then(|()| writer.flush()) {
            if err.kind() == ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(ControlError::Io {
                context: "write initial watch-stage snapshot".into(),
                message: err.to_string(),
            });
        }

        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(|err| ControlError::Io {
                context: "clear watch-stage stream read timeout".into(),
                message: err.to_string(),
            })?;

        loop {
            match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? {
                Some(line) if !line.trim().is_empty() => {
                    if let Err(err) = writeln!(writer, "{line}").and_then(|()| writer.flush()) {
                        if err.kind() == ErrorKind::BrokenPipe {
                            return Ok(());
                        }
                        return Err(ControlError::Io {
                            context: "write watch-stage snapshot".into(),
                            message: err.to_string(),
                        });
                    }
                }
                Some(_) => continue,
                None => return Ok(()),
            }
        }
    }
}

/// Validates that `meta` describes a direct, non-symlink Unix socket with no group/other permission bits set.
fn validate_socket_metadata(socket_path: &Path, meta: &fs::Metadata) -> Result<(), ControlError> {
    let file_type = meta.file_type();
    if file_type.is_symlink() || !file_type.is_socket() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "target control path is not a direct Unix domain socket".into(),
        });
    }
    let mode = meta.permissions().mode();
    if (mode & GROUP_AND_OTHER_BITS) != 0 {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: format!(
                "refusing to connect to socket with non-user permissions 0o{:03o} (expected 0o{CONTROL_SOCKET_MODE:03o})",
                mode & 0o777
            ),
        });
    }
    Ok(())
}

/// Stats `socket_path` without following symlinks and verifies user-only socket permissions before a client connects.
fn verify_client_socket_safety(socket_path: &Path) -> Result<(), ControlError> {
    let meta =
        fs::symlink_metadata(socket_path).map_err(|err| ControlError::ServerUnavailable {
            path: socket_path.to_path_buf(),
            message: err.to_string(),
        })?;
    validate_socket_metadata(socket_path, &meta)
}

/// Probes the OwO Mux desktop app's non-blocking `"health"` endpoint over `socket_path`
/// using the default tight timeout (`HEALTH_PROBE_TIMEOUT`) (`PROG-012`, `PROG-013`).
pub fn probe_control_socket_health(socket_path: &Path) -> HealthReport {
    probe_control_socket_health_with_timeout(socket_path, HEALTH_PROBE_TIMEOUT)
}

/// Probes the OwO Mux desktop app's non-blocking `"health"` endpoint over `socket_path`
/// with an explicit read/write `timeout`, never panicking or hanging (`PROG-012`, `PROG-013`).
pub fn probe_control_socket_health_with_timeout(
    socket_path: &Path,
    timeout: Duration,
) -> HealthReport {
    let path_display = socket_path.display().to_string();
    if let Err(err) = validate_unix_socket_path(socket_path) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string());
    }

    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return HealthReport::with_detail(
                HealthStatus::NotRunning,
                path_display,
                format!("control socket not found ({err})"),
            );
        }
        Err(err) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to inspect control socket: {err}"),
            );
        }
    };
    if let Err(err) = validate_socket_metadata(socket_path, &meta) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string());
    }

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            return HealthReport::with_detail(
                HealthStatus::NotRunning,
                path_display,
                format!("control socket is not accepting connections ({err})"),
            );
        }
        Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out connecting to control socket ({err})"),
            );
        }
        Err(err) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to connect to control socket: {err}"),
            );
        }
    };
    if let Err(err) = verify_peer_euid(&stream) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err);
    }

    if let Err(err) = stream.set_read_timeout(Some(timeout)) {
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to configure health probe read timeout: {err}"),
        );
    }
    if let Err(err) = stream.set_write_timeout(Some(timeout)) {
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to configure health probe write timeout: {err}"),
        );
    }

    let request_line = encode_control_health_request(SOCKET_CLIENT_REQUEST_ID);
    if let Err(err) = writeln!(stream, "{request_line}").and_then(|()| stream.flush()) {
        if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out sending health probe ({err})"),
            );
        }
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to write health probe request: {err}"),
        );
    }

    let mut reader = BufReader::new(stream);
    let response_line = match read_bounded_line_raw(&mut reader, MAX_CONTROL_MESSAGE_BYTES, false) {
        Ok(Some(line)) => line,
        Ok(None) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                "control socket closed before replying to health probe".into(),
            );
        }
        Err(ReadLineError::Io(err))
            if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
        {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out waiting for health probe response ({err})"),
            );
        }
        Err(ReadLineError::Io(err)) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to read health probe response: {err}"),
            );
        }
        Err(ReadLineError::Parse(msg)) => {
            return HealthReport::with_detail(HealthStatus::Error, path_display, msg);
        }
    };

    match decode_control_health_response(SOCKET_CLIENT_REQUEST_ID, &response_line) {
        Ok(report) => report,
        Err(ControlError::MethodNotFound(msg)) => {
            HealthReport::with_detail(HealthStatus::Disabled, path_display, msg)
        }
        Err(err) => HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string()),
    }
}

impl ControlServer for UnixControlClient {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        if let ControlCommand::CaptureScreenshot {
            window,
            open,
            output,
        } = command
        {
            return self.execute_client_screenshot(window, open, output, false);
        }
        self.send_command_with(command, encode_control_socket_request)
    }
}

/// Extracts `windows.main_window_id` or `windows.settings_window_id` as a positive `u32` from a `get_state` or `navigate_ui` JSON object.
fn extract_window_id_from_payload(payload: &JsonValue, window: ScreenshotWindow) -> Option<u32> {
    let field = match window {
        ScreenshotWindow::Main => "main_window_id",
        ScreenshotWindow::Settings => "settings_window_id",
    };
    let raw = payload
        .get("windows")
        .and_then(|windows| windows.get(field))
        .and_then(JsonValue::as_u64)?;
    u32::try_from(raw).ok().filter(|&id| id > 0)
}

/// Validated screenshot destination path and whether it targets the default `0o700` cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedScreenshotPath {
    /// Destination PNG file path.
    pub(crate) path: PathBuf,
    /// `true` when resolved under `~/Library/Caches/owo-mux/screenshots/`.
    pub(crate) is_default_dir: bool,
}

/// Returns `true` only when a server screenshot failure indicates in-process Metal capture is unavailable
/// and falling back to `/usr/sbin/screencapture` is appropriate.
fn should_fallback_to_screencapture(err: &ControlError) -> bool {
    match err {
        ControlError::Core(CoreError::BackendFailure { context, .. }) => context == "macos_capture",
        ControlError::ExecutionFailed(message) => {
            message.contains("capture_screenshot must be executed client-side")
                || message.contains("macos_capture")
        }
        _ => false,
    }
}

/// Validates an explicit client `--output` path without creating directories (`PROG-064`) and absolutizes
/// relative paths against the client's working directory before sending to the desktop server.
fn resolve_client_screenshot_output_for_server(
    window: ScreenshotWindow,
    raw_output: &str,
) -> Result<String, ControlError> {
    let planned = plan_screenshot_output_path(window, Some(raw_output))?;
    let absolute = if planned.path.is_relative() {
        std::env::current_dir()
            .map_err(|err| ControlError::Io {
                context: "resolve current directory for screenshot output".into(),
                message: err.to_string(),
            })?
            .join(&planned.path)
    } else {
        planned.path
    };
    absolute
        .into_os_string()
        .into_string()
        .map_err(|_| ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: "screenshot output path must be valid UTF-8".into(),
        })
}

/// Validates and resolves the destination PNG path for `capture_screenshot` without touching the filesystem (`PROG-064`).
pub(crate) fn plan_screenshot_output_path(
    window: ScreenshotWindow,
    explicit_output: Option<&str>,
) -> Result<ResolvedScreenshotPath, ControlError> {
    let mut is_default_dir = false;
    let target_path = if let Some(raw_output) = explicit_output {
        let expanded =
            expand_tilde_path(raw_output).map_err(|err| ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: err.to_string(),
            })?;
        if expanded.as_os_str().is_empty() {
            return Err(ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "screenshot output path cannot be empty".into(),
            });
        }
        if expanded.to_string_lossy().starts_with('-') {
            return Err(ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "screenshot output path cannot start with '-'".into(),
            });
        }
        expanded
    } else {
        is_default_dir = true;
        let filename = format!("owo-mux-{}-{}.png", window.as_str(), current_epoch_ms());
        let home = std::env::var("HOME").map_err(|_| {
            ControlError::ExecutionFailed("HOME is unset; pass `--output <path>`".into())
        })?;
        if home.trim().is_empty() {
            return Err(ControlError::ExecutionFailed(
                "HOME is empty; pass `--output <path>`".into(),
            ));
        }
        PathBuf::from(home)
            .join(DEFAULT_SCREENSHOT_RELATIVE_DIR)
            .join(filename)
    };

    if target_path.is_dir() {
        return Err(ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: format!(
                "screenshot output path {} is a directory, expected a PNG file path",
                target_path.display()
            ),
        });
    }

    Ok(ResolvedScreenshotPath {
        path: target_path,
        is_default_dir,
    })
}

/// Ensures the parent directory of `resolved` exists and enforces `0o700` on the default screenshot cache directory.
pub(crate) fn prepare_screenshot_parent_dir(
    resolved: &ResolvedScreenshotPath,
) -> Result<(), ControlError> {
    if let Some(parent) = resolved.path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| ControlError::Io {
            context: format!("create screenshot directory {}", parent.display()),
            message: err.to_string(),
        })?;
        #[cfg(unix)]
        if resolved.is_default_dir {
            fs::set_permissions(
                parent,
                fs::Permissions::from_mode(DEFAULT_SCREENSHOT_DIR_MODE),
            )
            .map_err(|err| ControlError::Io {
                context: format!(
                    "set 0700 permissions on screenshot directory {}",
                    parent.display()
                ),
                message: err.to_string(),
            })?;
        }
    }
    Ok(())
}

/// Atomically writes validated PNG bytes to `resolved.path` via a `0o600` sibling temp file and rename (`PROG-064`).
pub(crate) fn write_captured_png_atomically(
    resolved: &ResolvedScreenshotPath,
    png_bytes: &[u8],
) -> Result<u64, ControlError> {
    if png_bytes.len() < PNG_MAGIC_HEADER.len() || !png_bytes.starts_with(&PNG_MAGIC_HEADER) {
        return Err(ControlError::ExecutionFailed(
            "captured screenshot bytes are not a valid PNG image (missing PNG header)".into(),
        ));
    }
    prepare_screenshot_parent_dir(resolved)?;
    let parent = resolved
        .path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = resolved
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: format!(
                "screenshot output path {} has no valid filename",
                resolved.path.display()
            ),
        })?;
    let seq = SCREENSHOT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_opts = OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    open_opts.mode(SCREENSHOT_FILE_MODE);
    let mut file = open_opts.open(&tmp_path).map_err(|err| ControlError::Io {
        context: format!("create temporary screenshot {}", tmp_path.display()),
        message: err.to_string(),
    })?;

    let write_result = file.write_all(png_bytes).and_then(|()| file.flush());
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ControlError::Io {
            context: format!("write temporary screenshot {}", tmp_path.display()),
            message: err.to_string(),
        });
    }
    if let Err(err) = fs::rename(&tmp_path, &resolved.path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ControlError::Io {
            context: format!(
                "rename temporary screenshot {} to {}",
                tmp_path.display(),
                resolved.path.display()
            ),
            message: err.to_string(),
        });
    }
    u64::try_from(png_bytes.len()).map_err(|_| {
        ControlError::ExecutionFailed("captured PNG byte length overflowed u64".into())
    })
}

/// Verifies that `output_path` exists, is non-empty, and starts with the 8-byte PNG magic header, returning its byte length.
fn validate_captured_png(output_path: &Path) -> Result<u64, ControlError> {
    let meta = match fs::metadata(output_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(ControlError::ExecutionFailed(format!(
                "screencapture did not create {}. {SCREEN_RECORDING_TCC_HINT}",
                output_path.display()
            )));
        }
        Err(err) => {
            return Err(ControlError::Io {
                context: format!("stat captured screenshot {}", output_path.display()),
                message: err.to_string(),
            });
        }
    };

    let file_len = meta.len();
    if file_len == 0 {
        return Err(ControlError::ExecutionFailed(format!(
            "captured screenshot {} is empty (0 bytes). {SCREEN_RECORDING_TCC_HINT}",
            output_path.display()
        )));
    }

    let mut file = fs::File::open(output_path).map_err(|err| ControlError::Io {
        context: format!("open captured screenshot {}", output_path.display()),
        message: err.to_string(),
    })?;
    let mut header = [0u8; 8];
    if file_len < 8 || file.read_exact(&mut header).is_err() || header != PNG_MAGIC_HEADER {
        return Err(ControlError::ExecutionFailed(format!(
            "captured file {} is not a valid PNG image (missing PNG header)",
            output_path.display()
        )));
    }
    Ok(file_len)
}

/// Internal error classification distinguishing transport I/O errors from framing/UTF-8 parse errors.
enum ReadLineError {
    /// Underlying buffered reader I/O failure or timeout.
    Io(io::Error),
    /// Line exceeded `max_bytes` or contained invalid UTF-8.
    Parse(String),
}

/// Reads a single UTF-8 line capped at `max_bytes` payload bytes (excluding trailing `\r\n` / `\n`).
///
/// When an oversized line is encountered, drains the remaining bytes up to the next `\n` so
/// subsequent lines on the stream remain frame-aligned.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ControlError> {
    read_bounded_line_raw(reader, max_bytes, true).map_err(|err| match err {
        ReadLineError::Io(io_err) => ControlError::Io {
            context: "read JSON-RPC line".into(),
            message: io_err.to_string(),
        },
        ReadLineError::Parse(msg) => ControlError::ParseError(msg),
    })
}

/// Reads one UTF-8 line up to `max_bytes` payload bytes, optionally draining the remainder of an oversized line.
fn read_bounded_line_raw<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    drain_on_overflow: bool,
) -> Result<Option<String>, ReadLineError> {
    // Allow `max_bytes` payload + `\r\n` + 1 sentinel byte to detect overflow cleanly (`PROG-072`).
    let read_cap = max_bytes.saturating_add(MAX_EOL_BYTES).saturating_add(1);
    let limit = u64::try_from(read_cap).unwrap_or(u64::MAX);
    let mut buffer = Vec::new();
    let bytes_read = reader
        .by_ref()
        .take(limit)
        .read_until(b'\n', &mut buffer)
        .map_err(ReadLineError::Io)?;
    if bytes_read == 0 {
        return Ok(None);
    }

    let ended_with_newline = buffer.last() == Some(&b'\n');
    if ended_with_newline {
        buffer.pop();
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
    }

    if buffer.len() > max_bytes {
        if drain_on_overflow && !ended_with_newline {
            drain_until_newline(reader).map_err(ReadLineError::Io)?;
        }
        return Err(ReadLineError::Parse(format!(
            "message line exceeded maximum {max_bytes} bytes"
        )));
    }

    String::from_utf8(buffer)
        .map(Some)
        .map_err(|_| ReadLineError::Parse("message line was not valid UTF-8".into()))
}

/// Discards buffered bytes until the next `\n` or EOF so framing recovers after an oversized line.
fn drain_until_newline<R: BufRead>(reader: &mut R) -> Result<(), io::Error> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::verify_peer_euid_raw_fd;

    #[test]
    fn verify_peer_euid_raw_fd_fails_closed_on_invalid_fd() {
        assert!(verify_peer_euid_raw_fd(-1).is_err());
    }
}

#[cfg(test)]
mod screenshot_tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use owo_mux_core::{CapabilityTier, ControlError, CoreError};

    use super::{
        PNG_MAGIC_HEADER, ResolvedScreenshotPath, should_fallback_to_screencapture,
        write_captured_png_atomically,
    };

    #[test]
    fn should_fallback_to_screencapture_matches_only_unavailable_in_process_errors() {
        assert!(should_fallback_to_screencapture(&ControlError::Core(
            CoreError::backend("macos_capture", "headless Metal capture unavailable")
        )));
        assert!(should_fallback_to_screencapture(
            &ControlError::ExecutionFailed("macos_capture: CAMetalLayer missing".into())
        ));
        assert!(should_fallback_to_screencapture(
            &ControlError::ExecutionFailed(
                "capture_screenshot must be executed client-side via `owo-mux ctl screenshot`"
                    .into()
            )
        ));

        assert!(!should_fallback_to_screencapture(
            &ControlError::CapabilityDenied {
                tool: "capture_screenshot".into(),
                tier: CapabilityTier::Orchestrate,
                reason: "orchestrate disabled".into(),
            }
        ));
        assert!(!should_fallback_to_screencapture(
            &ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "path starts with '-'".into(),
            }
        ));
        assert!(!should_fallback_to_screencapture(
            &ControlError::ExecutionFailed("Settings is not open; pass `--open` first".into())
        ));
    }

    #[test]
    fn write_captured_png_atomically_enforces_png_header_and_0600_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let base =
            std::env::temp_dir().join(format!("owo-mux-atomic-png-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let rejected_dir = base.join("never-created");
        let rejected = ResolvedScreenshotPath {
            path: rejected_dir.join("bad.png"),
            is_default_dir: false,
        };
        let bad_err = match write_captured_png_atomically(&rejected, b"NOT_PNG") {
            Ok(_) => return Err("expected invalid PNG header rejection".into()),
            Err(err) => err,
        };
        assert!(bad_err.to_string().contains("PNG"), "{bad_err}");
        assert!(!rejected_dir.exists());

        let valid_dir = base.join("shots");
        let valid_path = valid_dir.join("main.png");
        let resolved = ResolvedScreenshotPath {
            path: valid_path.clone(),
            is_default_dir: false,
        };
        let mut payload = PNG_MAGIC_HEADER.to_vec();
        payload.extend_from_slice(b"PAYLOAD");
        let written = write_captured_png_atomically(&resolved, &payload)?;
        assert_eq!(written, payload.len() as u64);
        let on_disk = fs::read(&valid_path)?;
        assert_eq!(on_disk, payload);
        #[cfg(unix)]
        {
            let mode = fs::metadata(&valid_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries: Vec<_> = fs::read_dir(&valid_dir)?.filter_map(Result::ok).collect();
        assert_eq!(entries.len(), 1);
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }
}
