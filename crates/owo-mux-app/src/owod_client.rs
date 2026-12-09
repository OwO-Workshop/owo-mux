//! Background `QOS_CLASS_UTILITY` `owo-ctl/v1` client connecting optionally to `owod.sock`
//! (Pillar 1 Standalone-First: never auto-spawns `owod`, 0% idle CPU via `DirWatcher`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_ctl::{
    AbilitiesGetResult, AbilityManifest, BackoffConfig, ClientIdentity, CommandInvokeParams,
    CommandInvokeResult, ConfigChangedParams, ConfigFile, CtlClient, CtlError, DirWatcher,
    Envelope, ErrorCode, ErrorObject, HANDSHAKE_TIMEOUT_MS, HealthReportParams, HelloParams,
    HubDrainingParams, MAX_FRAME_BYTES, PING_INTERVAL_MS, PROTOCOL_NAME, PROTOCOL_VERSION,
    PeerRole, PollInterest, ProductAbilitiesRecord, ReadinessState, ReconnectMachine,
    RegisterParams, ServiceHealthStatus, SubsystemHealth, ThemePreset as CtlThemePreset,
    ThemeSetParams, UpdateDrainParams, UpdateDrainResult, UpdatePrepareParams, UpdatePrepareResult,
    UpdateReadinessParams, is_valid_approval_id, read_frame, resolve_socket_path, wait_ready,
    write_frame,
};
use owo_mux_core::{
    ApprovalStatus, CapabilityTier, ControlCommand, ControlError, ControlPeerOrigin,
    DEFAULT_CONTROL_SOCKET_RELATIVE_PATH, DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS, HealthReport,
    HealthStatus, JsonValue, McpApprovalQueue, McpPolicy, McpPolicyDecision, StagedApprovalCard,
    ThemeOverrides, ThemePreset, UiHeartbeat, build_ability_manifest_json,
    classify_peer_origin_with_session, current_epoch_ms, evaluate_ui_heartbeat, parse_json,
};
use serde_json::{Map, Value};

use crate::control_socket::{ApprovalStagedCallback, DispatchFn, PtySessionPidProvider};
use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// Canonical direct standalone `control.sock` display path registered in `AbilityManifest`.
pub const CANONICAL_DIRECT_SOCKET_DISPLAY: &str =
    "~/Library/Application Support/owo/mux/control.sock";

/// Environment variable disabling automatic `owod.sock` background dial in `UnixControlListener`.
pub const DISABLE_OWOD_CLIENT_ENV: &str = "OWO_MUX_DISABLE_OWOD_CLIENT";

/// Relative directory under `$HOME` holding Pillar 5 standalone on-disk `apr_*.json` approvals.
const APPROVALS_RELATIVE_DIR: &str = "Library/Application Support/owo/approvals";

/// Maximum file size accepted when reading an on-disk `apr_*.json` approval record (`16 KiB`).
const MAX_ON_DISK_APPROVAL_BYTES: u64 = 16 * 1024;

/// Capabilities advertised by OwO Mux during `hello` and `register`.
const MUX_CAPABILITIES: &[&str] = &[
    "abilities",
    "commands",
    "health",
    "theme",
    "config",
    "updates",
    "events",
];

/// Poll tick slice used while connected so `Drop`/shutdown wakes promptly without busy-waiting.
const CONNECTED_POLL_SLICE: Duration = Duration::from_millis(200);

/// Maximum `DirWatcher` wait slice so `Drop`/shutdown joins promptly when `owod.sock` is absent.
const WATCHER_WAIT_SLICE: Duration = Duration::from_millis(250);

/// Live lifecycle state of the background `owod.sock` client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwodClientState {
    /// Operating 100% standalone (`owod.sock` absent, stopped, or reconnecting).
    Standalone,
    /// Connected, handshaken, and registered with `owod.sock`.
    Connected,
    /// Draining gracefully after `update.drain` or `hub.draining`.
    Draining,
    /// Fail-closed halt triggered by a peer-auth, UID, symlink, or permission violation (no retry).
    SecurityHalted(String),
}

/// Callback invoked when a non-echo `config.changed` notification arrives from `owod`.
pub type ConfigChangedCallback = Arc<dyn Fn(&ConfigChangedParams) + Send + Sync>;

/// Callback returning current `update.prepare` readiness.
pub type UpdateReadinessProvider = Arc<dyn Fn() -> UpdatePrepareResult + Send + Sync>;

/// Callback invoked on `update.drain` to flush `sessions.json` cleanly within `deadline_ms`.
pub type UpdateDrainCallback = Arc<dyn Fn(u64) -> bool + Send + Sync>;

/// Callback returning the effective `McpPolicy` (reloaded or configured).
pub type PolicyProvider = Arc<dyn Fn() -> McpPolicy + Send + Sync>;

/// Tracks last-applied `(ConfigFile, blake3)` hashes so local `kqueue` reloads and inbound
/// `owod` `theme.set` / `config.changed` notifications suppress duplicate echo reloads.
#[derive(Debug, Default)]
pub struct EchoSuppressor {
    last_hashes: HashMap<ConfigFile, String>,
}

impl EchoSuppressor {
    /// Creates an empty `EchoSuppressor`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the latest hash observed by the local `kqueue` watcher or written locally.
    pub fn record_local_hash(&mut self, file: ConfigFile, blake3: impl Into<String>) {
        self.last_hashes.insert(file, blake3.into());
    }

    /// Returns `true` if `(file, blake3)` differs from the last known hash and records it;
    /// returns `false` when the notification is an echo of already-applied state.
    pub fn should_apply(&mut self, file: ConfigFile, blake3: &str) -> bool {
        if self.last_hashes.get(&file).map(String::as_str) == Some(blake3) {
            return false;
        }
        self.last_hashes.insert(file, blake3.to_owned());
        true
    }
}

/// Configuration for spawning a background `QOS_CLASS_UTILITY` `owod.sock` client.
pub struct OwodClientConfig {
    /// Explicit `owod.sock` path override; `None` resolves via `owo_ctl::resolve_socket_path()` (`SPEC.md` §2.1).
    pub socket_path: Option<PathBuf>,
    /// Standalone direct socket path advertised in `register` (`direct_socket_path`).
    pub direct_socket_path: String,
    /// Fail-closed policy provider evaluated on every `command.invoke`.
    pub policy_provider: PolicyProvider,
    /// Shared lock-free UI heartbeat used to build `health.report` and `mux.health`.
    pub heartbeat: Arc<UiHeartbeat>,
    /// Live active Mux PTY root PID snapshot used to enforce `PTY_ANCESTRY_DENIED`.
    pub pty_sessions: PtySessionPidProvider,
    /// Shared in-memory Pillar 5 Micro-Approval Card queue.
    pub approvals: Arc<Mutex<McpApprovalQueue>>,
    /// Optional override for the on-disk `approvals/apr_*.json` directory.
    pub approvals_dir: Option<PathBuf>,
    /// Optional callback invoked whenever a `prompt-user` command stages a Micro-Approval Card.
    pub on_card_staged: Option<ApprovalStagedCallback>,
    /// Live `ControlCommand` dispatcher shared with `UnixControlListener`.
    pub dispatcher: DispatchFn,
    /// Shared `(file, blake3)` echo suppressor coordinated with local `kqueue` config watchers.
    pub echo_suppressor: Arc<Mutex<EchoSuppressor>>,
    /// Optional callback notified on non-echo `config.changed` notifications.
    pub on_config_changed: Option<ConfigChangedCallback>,
    /// Provider answering `update.prepare` readiness probes.
    pub readiness_provider: UpdateReadinessProvider,
    /// Callback flushing `sessions.json` cleanly within `deadline_ms` on `update.drain`.
    pub on_drain: UpdateDrainCallback,
    /// Periodic `health.report` push interval (defaults to `15 s` per `SPEC.md` §6.4).
    pub heartbeat_interval: Duration,
    /// Per-connect / handshake timeout (defaults to `2 s` per `SPEC.md` §8).
    pub connect_timeout: Duration,
    /// Exponential reconnect backoff parameters (defaults to `250 ms..10 s` per `SPEC.md` §1).
    pub backoff_config: BackoffConfig,
    /// Inclusive jitter range in ms after `hub.draining` / `ctl.evicted` (defaults to `100..=250 ms`).
    pub drain_reconnect_ms: (u64, u64),
    /// Deterministic PRNG seed for reconnect jitter.
    pub rng_seed: u64,
}

impl OwodClientConfig {
    /// Creates a production-default configuration backed by `UnixControlListener`'s shared primitives.
    pub fn with_defaults(
        policy_provider: PolicyProvider,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        approvals: Arc<Mutex<McpApprovalQueue>>,
        on_card_staged: Option<ApprovalStagedCallback>,
        dispatcher: DispatchFn,
    ) -> Self {
        Self {
            socket_path: None,
            direct_socket_path: CANONICAL_DIRECT_SOCKET_DISPLAY.into(),
            policy_provider,
            heartbeat,
            pty_sessions,
            approvals,
            approvals_dir: default_approvals_dir(),
            on_card_staged,
            dispatcher,
            echo_suppressor: Arc::new(Mutex::new(EchoSuppressor::new())),
            on_config_changed: None,
            readiness_provider: Arc::new(|| UpdatePrepareResult {
                ready: true,
                busy_reason: None,
                retry_after_ms: None,
            }),
            on_drain: Arc::new(|_deadline_ms| true),
            heartbeat_interval: Duration::from_millis(PING_INTERVAL_MS),
            connect_timeout: Duration::from_millis(HANDSHAKE_TIMEOUT_MS),
            backoff_config: BackoffConfig::default(),
            drain_reconnect_ms: (100, 250),
            rng_seed: u64::from(std::process::id()) ^ 0x517C_C1B7_2722_0A95,
        }
    }
}

/// Handle owning the background `QOS_CLASS_UTILITY` `owod.sock` client thread.
pub struct OwodClientHandle {
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<OwodClientState>>,
    echo_suppressor: Arc<Mutex<EchoSuppressor>>,
    worker: Option<JoinHandle<()>>,
}

impl OwodClientHandle {
    /// Spawns the background `QOS_CLASS_UTILITY` `owod.sock` client thread.
    pub fn spawn(config: OwodClientConfig) -> Result<Self, ControlError> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(OwodClientState::Standalone));
        let echo_suppressor = Arc::clone(&config.echo_suppressor);

        let thread_shutdown = Arc::clone(&shutdown);
        let thread_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("owo-mux-owod-ctl".into())
            .spawn(move || {
                apply_thread_qos(ThreadQosClass::Utility);
                run_client_loop(config, thread_shutdown, thread_state);
            })
            .map_err(|err| ControlError::Io {
                context: "spawn owod.sock client thread".into(),
                message: err.to_string(),
            })?;

        Ok(Self {
            shutdown,
            state,
            echo_suppressor,
            worker: Some(worker),
        })
    }

    /// Returns a snapshot of the client's current [`OwodClientState`].
    #[must_use]
    pub fn state(&self) -> OwodClientState {
        self.state
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(OwodClientState::Standalone)
    }

    /// Returns the shared [`EchoSuppressor`] so local `kqueue` watchers can register hashes.
    #[must_use]
    pub fn echo_suppressor(&self) -> Arc<Mutex<EchoSuppressor>> {
        Arc::clone(&self.echo_suppressor)
    }

    /// Requests graceful shutdown of the background `owod.sock` client thread.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

impl Drop for OwodClientHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Returns `true` when `UnixControlListener` should auto-spawn the background `owod.sock` client
/// for `control_socket_path` (enabled for the canonical `owo/mux/control.sock` or when `$OWO_CTL_SOCK`
/// is explicitly set, unless `OWO_MUX_DISABLE_OWOD_CLIENT=1`).
#[must_use]
pub fn should_auto_connect_owod(control_socket_path: &Path) -> bool {
    if std::env::var(DISABLE_OWOD_CLIENT_ENV).ok().as_deref() == Some("1") {
        return false;
    }
    if std::env::var("OWO_CTL_SOCK")
        .ok()
        .is_some_and(|val| !val.trim().is_empty())
    {
        return true;
    }
    control_socket_path.ends_with(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH)
}

/// Builds and validates OwO Mux's typed `owo-ctl/v1` [`AbilityManifest`] directly from
/// `owo_mux_core::build_ability_manifest_json()` so `service/describe` and `register` stay 100% identical.
pub fn mux_ability_manifest() -> Result<AbilityManifest, Box<CtlError>> {
    let raw = build_ability_manifest_json().to_json_string();
    let manifest: AbilityManifest = serde_json::from_str(&raw).map_err(|err| {
        Box::new(CtlError::InvalidFrame(format!(
            "deserialize mux AbilityManifest: {err}"
        )))
    })?;
    manifest.validate().map_err(Box::new)?;
    Ok(manifest)
}

/// Returns `true` for fail-closed security errors that must halt reconnection immediately (`SecurityHalted`).
#[must_use]
pub const fn is_security_halt_error(err: &CtlError) -> bool {
    matches!(
        err,
        CtlError::PeerUidMismatch { .. }
            | CtlError::SymlinkRefused(_)
            | CtlError::InsecurePermissions { .. }
            | CtlError::PeerAuth(_)
    )
}

/// Scans a JSON value recursively for `RULE-036` secret patterns or sensitive key names without
/// echoing any secret material.
#[must_use]
pub fn contains_secret_in_json(value: &Value) -> bool {
    const SECRET_VALUE_PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "AKIA",
        "ASIA",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "AIza",
        "glpat-",
        "npm_",
        "-----BEGIN ",
    ];
    const SENSITIVE_KEYS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "private_key",
        "access_token",
        "refresh_token",
        "auth_token",
        "bearer_token",
        "ssh_key",
    ];

    match value {
        Value::String(s) => {
            SECRET_VALUE_PREFIXES
                .iter()
                .any(|prefix| s.contains(prefix))
                || s.starts_with("Bearer ")
        }
        Value::Array(items) => items.iter().any(contains_secret_in_json),
        Value::Object(map) => map.iter().any(|(key, val)| {
            let lowered = key.to_ascii_lowercase();
            let sensitive_key = SENSITIVE_KEYS.iter().any(|needle| lowered == *needle);
            if sensitive_key {
                match val {
                    Value::String(s) if !s.trim().is_empty() => return true,
                    _ => {}
                }
            }
            contains_secret_in_json(val)
        }),
        _ => false,
    }
}

/// Returns `true` when `action` (unprefixed Mux action name) violates `SPEC.md` §7 by returning
/// raw PTY scrollback/streams that must never traverse `owod.sock`.
#[must_use]
pub fn is_data_plane_forbidden_action(action: &str) -> bool {
    matches!(action, "read_terminal")
}

/// Maps a canonical `owo-ctl/v1` [`CtlThemePreset`] into OwO Mux's [`ThemePreset`].
#[must_use]
pub fn map_ctl_theme_preset(preset: CtlThemePreset) -> Option<ThemePreset> {
    match preset {
        CtlThemePreset::OwoBrass => Some(ThemePreset::OwoBrass),
        CtlThemePreset::Midnight => Some(ThemePreset::Midnight),
        CtlThemePreset::Nord => Some(ThemePreset::Nord),
        CtlThemePreset::Gruvbox => Some(ThemePreset::Gruvbox),
        CtlThemePreset::Catppuccin => Some(ThemePreset::Catppuccin),
        CtlThemePreset::TokyoNight => Some(ThemePreset::TokyoNight),
        CtlThemePreset::MonochromeDark => Some(ThemePreset::MonochromeDark),
        CtlThemePreset::SlateLight => Some(ThemePreset::SlateLight),
        CtlThemePreset::MonochromeLight => Some(ThemePreset::MonochromeLight),
        _ => None,
    }
}

fn default_approvals_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(APPROVALS_RELATIVE_DIR))
}

fn set_state(state: &Arc<Mutex<OwodClientState>>, next: OwodClientState) {
    if let Ok(mut guard) = state.lock() {
        *guard = next;
    }
}

/// Deterministic jitter in `[min_ms, max_ms]` for `hub.draining` / `ctl.evicted` reconnects.
fn compute_drain_reconnect_delay(
    range_ms: (u64, u64),
    hint_ms: Option<u64>,
    rng_state: &mut u64,
) -> Duration {
    let (low, high) = if range_ms.0 <= range_ms.1 {
        range_ms
    } else {
        (range_ms.1, range_ms.0)
    };
    let mut x = if *rng_state == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        *rng_state
    };
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *rng_state = x;
    let mixed = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
    let span = high.saturating_sub(low).saturating_add(1);
    let jittered = low.saturating_add(mixed % span);
    let effective = match hint_ms {
        Some(hint) => hint.clamp(low, high).min(jittered.max(low)),
        None => jittered,
    };
    Duration::from_millis(effective.max(1))
}

/// Reason a single connected `owod.sock` session ended.
enum SessionExit {
    Shutdown,
    DrainedForUpdate,
    HubDraining { reconnect_after_ms: Option<u64> },
    Disconnected,
    SecurityHalt(String),
}

fn run_client_loop(
    config: OwodClientConfig,
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<OwodClientState>>,
) {
    let started_at = Instant::now();
    let mut reconnect = ReconnectMachine::new(config.backoff_config, config.rng_seed);
    let mut drain_rng = config.rng_seed ^ 0xA24B_AED4_963E_E407;
    let mut consumed_tokens: HashSet<String> = HashSet::new();

    let socket_path = match &config.socket_path {
        Some(path) => path.clone(),
        None => match resolve_socket_path() {
            Ok(path) => path,
            Err(err) => {
                if is_security_halt_error(&err) {
                    let msg = format!("owod.sock path rejected: {err}");
                    eprintln!("owo-mux: owod client halted (fail-closed): {msg}");
                    set_state(&state, OwodClientState::SecurityHalted(msg));
                }
                return;
            }
        },
    };

    let mut dir_watcher = socket_path
        .parent()
        .and_then(|parent| DirWatcher::new(parent).ok());

    while !shutdown.load(Ordering::SeqCst) {
        reconnect.on_connect_start();
        match CtlClient::connect(&socket_path, config.connect_timeout) {
            Ok(client) => {
                reconnect.on_transport_connected();
                let outcome = run_connected_session(
                    client,
                    &config,
                    &shutdown,
                    &state,
                    started_at,
                    &mut consumed_tokens,
                    &mut reconnect,
                );
                match outcome {
                    SessionExit::Shutdown | SessionExit::DrainedForUpdate => {
                        return;
                    }
                    SessionExit::SecurityHalt(msg) => {
                        eprintln!("owo-mux: owod client halted (fail-closed): {msg}");
                        set_state(&state, OwodClientState::SecurityHalted(msg));
                        return;
                    }
                    SessionExit::HubDraining { reconnect_after_ms } => {
                        set_state(&state, OwodClientState::Standalone);
                        let delay = compute_drain_reconnect_delay(
                            config.drain_reconnect_ms,
                            reconnect_after_ms,
                            &mut drain_rng,
                        );
                        sleep_interruptible(delay, &shutdown, None);
                    }
                    SessionExit::Disconnected => {
                        set_state(&state, OwodClientState::Standalone);
                        let delay = reconnect.on_failure();
                        wait_backoff_interruptible(
                            delay,
                            &shutdown,
                            &mut dir_watcher,
                            &mut reconnect,
                        );
                    }
                }
            }
            Err(err) => {
                if is_security_halt_error(&err) {
                    let msg = format!("owod.sock security violation: {err}");
                    eprintln!("owo-mux: owod client halted (fail-closed): {msg}");
                    set_state(&state, OwodClientState::SecurityHalted(msg));
                    return;
                }
                set_state(&state, OwodClientState::Standalone);
                if dir_watcher.is_none() {
                    dir_watcher = socket_path
                        .parent()
                        .and_then(|parent| DirWatcher::new(parent).ok());
                }
                let delay = reconnect.on_failure();
                wait_backoff_interruptible(delay, &shutdown, &mut dir_watcher, &mut reconnect);
            }
        }
    }
}

fn sleep_interruptible(
    total: Duration,
    shutdown: &AtomicBool,
    mut watcher: Option<&mut DirWatcher>,
) {
    let deadline = Instant::now() + total;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(WATCHER_WAIT_SLICE);
        if let Some(dir_watcher) = watcher.as_deref_mut() {
            if matches!(dir_watcher.wait_change(slice), Ok(true)) {
                break;
            }
        } else {
            thread::sleep(slice);
        }
    }
}

fn wait_backoff_interruptible(
    delay: Duration,
    shutdown: &AtomicBool,
    dir_watcher: &mut Option<DirWatcher>,
    reconnect: &mut ReconnectMachine,
) {
    let deadline = Instant::now() + delay;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(WATCHER_WAIT_SLICE);
        if let Some(watcher) = dir_watcher.as_mut() {
            if matches!(watcher.wait_change(slice), Ok(true)) {
                reconnect.on_dir_event();
                return;
            }
        } else {
            thread::sleep(slice);
        }
    }
    reconnect.on_dir_event();
}

fn run_connected_session(
    mut client: CtlClient<UnixStream>,
    config: &OwodClientConfig,
    shutdown: &AtomicBool,
    state: &Arc<Mutex<OwodClientState>>,
    started_at: Instant,
    consumed_tokens: &mut HashSet<String>,
    reconnect: &mut ReconnectMachine,
) -> SessionExit {
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let pid = std::process::id();
    let hello = HelloParams {
        protocol: PROTOCOL_NAME.into(),
        protocol_version: PROTOCOL_VERSION,
        min_version: 1,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap_or(262_144),
        role: PeerRole::Product,
        client: ClientIdentity {
            service_id: Some("mux".into()),
            version: version.clone(),
            pid,
            instance_id: format!("mux-{pid}"),
        },
        capabilities: MUX_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect(),
    };

    let hello_res = match client.handshake(&hello) {
        Ok(res) => res,
        Err(err) => {
            return if is_security_halt_error(&err) {
                SessionExit::SecurityHalt(err.to_string())
            } else {
                SessionExit::Disconnected
            };
        }
    };

    let abilities = match mux_ability_manifest() {
        Ok(manifest) => manifest,
        Err(_) => return SessionExit::Disconnected,
    };
    let register = RegisterParams {
        service_id: "mux".into(),
        version: version.clone(),
        pid,
        direct_socket_path: Some(config.direct_socket_path.clone()),
        capabilities: MUX_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect(),
        abilities: abilities.clone(),
    };
    if register.validate().is_err() {
        return SessionExit::Disconnected;
    }
    let Ok(Value::Object(reg_params)) = serde_json::to_value(&register) else {
        return SessionExit::Disconnected;
    };
    if client.call("register", reg_params).is_err() {
        return SessionExit::Disconnected;
    }

    reconnect.on_handshake_complete();
    set_state(state, OwodClientState::Connected);

    if let Some(preset) = map_ctl_theme_preset(hello_res.snapshot.theme_preset) {
        let _ = (config.dispatcher)(ControlCommand::SetTheme {
            preset: Some(preset),
            custom_palette_id: None,
            overrides: ThemeOverrides::default(),
        });
    }

    let peer_pid = client.peer().pid;
    let max_frame_bytes = client.max_frame_bytes();
    let mut stream = client.into_inner();

    let mut last_health_status = current_service_health_status(&config.heartbeat);
    if send_health_report(
        &mut stream,
        max_frame_bytes,
        &config.heartbeat,
        &version,
        started_at,
    )
    .is_err()
    {
        return SessionExit::Disconnected;
    }
    let mut last_health_push = Instant::now();

    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        let current_status = current_service_health_status(&config.heartbeat);
        if current_status != last_health_status
            || now.duration_since(last_health_push) >= config.heartbeat_interval
        {
            if send_health_report(
                &mut stream,
                max_frame_bytes,
                &config.heartbeat,
                &version,
                started_at,
            )
            .is_err()
            {
                return SessionExit::Disconnected;
            }
            last_health_status = current_status;
            last_health_push = now;
        }

        let until_next_health = config
            .heartbeat_interval
            .saturating_sub(now.duration_since(last_health_push));
        let wait_timeout = until_next_health.min(CONNECTED_POLL_SLICE);

        let ready = match wait_ready(stream.as_raw_fd(), PollInterest::Readable, wait_timeout) {
            Ok(ready) => ready,
            Err(_) => return SessionExit::Disconnected,
        };
        if !ready.readable && !ready.hangup {
            continue;
        }

        let envelope = match read_frame(&mut stream, max_frame_bytes) {
            Ok(env) => env,
            Err(CtlError::Io { ref source, .. })
                if matches!(
                    source.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return SessionExit::Disconnected,
        };

        match handle_inbound_envelope(
            &mut stream,
            envelope,
            config,
            &abilities,
            &version,
            pid,
            peer_pid,
            max_frame_bytes,
            consumed_tokens,
            state,
        ) {
            InboundAction::Continue => {}
            InboundAction::Exit(exit) => return exit,
        }
    }

    SessionExit::Shutdown
}

/// Action returned by inbound frame processing.
enum InboundAction {
    Continue,
    Exit(SessionExit),
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_envelope(
    stream: &mut UnixStream,
    envelope: Envelope,
    config: &OwodClientConfig,
    abilities: &AbilityManifest,
    version: &str,
    pid: u32,
    peer_pid: i32,
    max_frame_bytes: usize,
    consumed_tokens: &mut HashSet<String>,
    state: &Arc<Mutex<OwodClientState>>,
) -> InboundAction {
    match envelope {
        Envelope::Ping { ts_ms } => {
            if write_frame(stream, &Envelope::Pong { ts_ms }, max_frame_bytes).is_err() {
                return InboundAction::Exit(SessionExit::Disconnected);
            }
            InboundAction::Continue
        }
        Envelope::Pong { .. } | Envelope::ResOk { .. } | Envelope::ResErr { .. } => {
            InboundAction::Continue
        }
        Envelope::Notify { method, params, .. } => {
            handle_inbound_notify(&method, params, config, state)
        }
        Envelope::Req { id, method, params } => handle_inbound_request(
            stream,
            id,
            &method,
            params,
            config,
            abilities,
            version,
            pid,
            peer_pid,
            max_frame_bytes,
            consumed_tokens,
            state,
        ),
        _ => InboundAction::Continue,
    }
}

fn handle_inbound_notify(
    method: &str,
    params: Map<String, Value>,
    config: &OwodClientConfig,
    state: &Arc<Mutex<OwodClientState>>,
) -> InboundAction {
    match method {
        "theme.set" => {
            if let Ok(parsed) = serde_json::from_value::<ThemeSetParams>(Value::Object(params))
                && parsed.validate().is_ok()
            {
                apply_theme_set(&parsed, config);
            }
            InboundAction::Continue
        }
        "config.changed" => {
            if let Ok(parsed) = serde_json::from_value::<ConfigChangedParams>(Value::Object(params))
                && parsed.validate().is_ok()
            {
                let should_reload = config
                    .echo_suppressor
                    .lock()
                    .map(|mut sup| sup.should_apply(parsed.file, &parsed.blake3))
                    .unwrap_or(true);
                if should_reload && let Some(ref callback) = config.on_config_changed {
                    callback(&parsed);
                }
            }
            InboundAction::Continue
        }
        "hub.draining" => {
            let reconnect_after_ms =
                serde_json::from_value::<HubDrainingParams>(Value::Object(params))
                    .ok()
                    .map(|p| p.reconnect_after_ms);
            set_state(state, OwodClientState::Draining);
            InboundAction::Exit(SessionExit::HubDraining { reconnect_after_ms })
        }
        "ctl.evicted" => {
            set_state(state, OwodClientState::Draining);
            InboundAction::Exit(SessionExit::HubDraining {
                reconnect_after_ms: None,
            })
        }
        _ => InboundAction::Continue,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_request(
    stream: &mut UnixStream,
    id: u64,
    method: &str,
    params: Map<String, Value>,
    config: &OwodClientConfig,
    abilities: &AbilityManifest,
    version: &str,
    pid: u32,
    peer_pid: i32,
    max_frame_bytes: usize,
    consumed_tokens: &mut HashSet<String>,
    state: &Arc<Mutex<OwodClientState>>,
) -> InboundAction {
    let response = match method {
        "command.invoke" => {
            handle_command_invoke(id, params, config, version, pid, peer_pid, consumed_tokens)
        }
        "abilities.get" => {
            let result = AbilitiesGetResult {
                products: vec![ProductAbilitiesRecord {
                    service_id: "mux".into(),
                    version: version.to_owned(),
                    online: true,
                    pid: Some(pid),
                    capabilities: MUX_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect(),
                    abilities: abilities.clone(),
                }],
            };
            value_to_res_ok(id, serde_json::to_value(&result))
        }
        "theme.set" => match serde_json::from_value::<ThemeSetParams>(Value::Object(params)) {
            Ok(parsed) => match parsed.validate() {
                Ok(()) => {
                    apply_theme_set(&parsed, config);
                    let mut out = Map::new();
                    out.insert("applied".into(), Value::Bool(true));
                    Envelope::ResOk { id, result: out }
                }
                Err(err) => Envelope::ResErr {
                    id,
                    error: ErrorObject::new(ErrorCode::InvalidParams, err.to_string()),
                },
            },
            Err(err) => Envelope::ResErr {
                id,
                error: ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("invalid theme.set: {err}"),
                ),
            },
        },
        "update.prepare" => {
            match serde_json::from_value::<UpdatePrepareParams>(Value::Object(params)) {
                Ok(parsed) => match parsed.validate() {
                    Ok(()) => {
                        let result = (config.readiness_provider)();
                        value_to_res_ok(id, serde_json::to_value(&result))
                    }
                    Err(err) => Envelope::ResErr {
                        id,
                        error: ErrorObject::new(ErrorCode::InvalidParams, err.to_string()),
                    },
                },
                Err(err) => Envelope::ResErr {
                    id,
                    error: ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("invalid update.prepare: {err}"),
                    ),
                },
            }
        }
        "update.drain" => {
            match serde_json::from_value::<UpdateDrainParams>(Value::Object(params)) {
                Ok(parsed) => match parsed.validate() {
                    Ok(()) => {
                        let deadline_ms = parsed.effective_deadline_ms().unwrap_or(5_000);
                        set_state(state, OwodClientState::Draining);
                        let _ = send_update_readiness(
                            stream,
                            max_frame_bytes,
                            ReadinessState::Draining,
                        );
                        let flushed = (config.on_drain)(deadline_ms);
                        let result = UpdateDrainResult {
                            ready: true,
                            flushed: Some(flushed),
                            exiting: Some(true),
                            busy_reason: None,
                        };
                        let env = value_to_res_ok(id, serde_json::to_value(&result));
                        let _ = write_frame(stream, &env, max_frame_bytes);
                        return InboundAction::Exit(SessionExit::DrainedForUpdate);
                    }
                    Err(err) => Envelope::ResErr {
                        id,
                        error: ErrorObject::new(ErrorCode::InvalidParams, err.to_string()),
                    },
                },
                Err(err) => Envelope::ResErr {
                    id,
                    error: ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("invalid update.drain: {err}"),
                    ),
                },
            }
        }
        other => Envelope::ResErr {
            id,
            error: ErrorObject::new(
                ErrorCode::MethodNotFound,
                format!("unsupported method `{other}`"),
            ),
        },
    };

    if write_frame(stream, &response, max_frame_bytes).is_err() {
        return InboundAction::Exit(SessionExit::Disconnected);
    }
    InboundAction::Continue
}

fn apply_theme_set(params: &ThemeSetParams, config: &OwodClientConfig) {
    if let Some(ref blake3) = params.blake3 {
        let should_apply = config
            .echo_suppressor
            .lock()
            .map(|mut sup| sup.should_apply(ConfigFile::OwoToml, blake3))
            .unwrap_or(true);
        if !should_apply {
            return;
        }
    }
    if let Some(preset) = map_ctl_theme_preset(params.preset) {
        let _ = (config.dispatcher)(ControlCommand::SetTheme {
            preset: Some(preset),
            custom_palette_id: None,
            overrides: ThemeOverrides::default(),
        });
    }
}

fn handle_command_invoke(
    id: u64,
    params: Map<String, Value>,
    config: &OwodClientConfig,
    version: &str,
    pid: u32,
    peer_pid: i32,
    consumed_tokens: &mut HashSet<String>,
) -> Envelope {
    let started = Instant::now();
    let parsed: CommandInvokeParams = match serde_json::from_value(Value::Object(params)) {
        Ok(p) => p,
        Err(err) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("invalid command.invoke params: {err}"),
                ),
            };
        }
    };
    if let Err(err) = parsed.validate() {
        return Envelope::ResErr {
            id,
            error: ErrorObject::new(ErrorCode::InvalidParams, err.to_string()),
        };
    }

    let Some(action) = parsed.command.strip_prefix("mux.") else {
        return Envelope::ResErr {
            id,
            error: ErrorObject::new(
                ErrorCode::MethodNotFound,
                format!(
                    "command `{}` does not belong to service `mux`",
                    parsed.command
                ),
            ),
        };
    };

    if contains_secret_in_json(&Value::Object(parsed.arguments.clone())) {
        return Envelope::ResErr {
            id,
            error: ErrorObject::new(
                ErrorCode::SecretRejected,
                "command arguments rejected by RULE-036 secret scanner",
            ),
        };
    }

    if is_data_plane_forbidden_action(action) {
        return Envelope::ResErr {
            id,
            error: ErrorObject::new(
                ErrorCode::PolicyDenied,
                format!(
                    "command `{}` is forbidden over owod.sock per SPEC.md §7 (data plane)",
                    parsed.command
                ),
            ),
        };
    }

    if action == "health" {
        let (status, heartbeat_age_ms) = evaluate_ui_heartbeat(
            config.heartbeat.last_beat_epoch_ms(),
            current_epoch_ms(),
            DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
        );
        let policy = (config.policy_provider)();
        let report = HealthReport {
            status,
            pid: Some(pid),
            socket_path: config.direct_socket_path.clone(),
            heartbeat_age_ms,
            allow_orchestrate: Some(policy.allow_orchestrate),
            version: version.to_owned(),
            detail: None,
            ui_hang_count: None,
        };
        let output = json_value_to_map(&report.to_json()).unwrap_or_default();
        return serialize_command_result(id, &parsed.command, started, output);
    }
    if action == "version" {
        let mut output = Map::new();
        output.insert("service_id".into(), Value::String("mux".into()));
        output.insert("version".into(), Value::String(version.to_owned()));
        output.insert(
            "protocol_version".into(),
            Value::Number(PROTOCOL_VERSION.into()),
        );
        output.insert("pid".into(), Value::Number(pid.into()));
        return serialize_command_result(id, &parsed.command, started, output);
    }

    let args_json = match serde_value_to_core_json(&Value::Object(parsed.arguments.clone())) {
        Ok(val) => val,
        Err(msg) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::InvalidParams, msg),
            };
        }
    };
    let command = match ControlCommand::from_tool_call(action, &args_json) {
        Ok(cmd) => cmd,
        Err(ControlError::UnknownTool(name)) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(
                    ErrorCode::MethodNotFound,
                    format!("unknown mux command `{name}`"),
                ),
            };
        }
        Err(err) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::InvalidParams, err.to_string()),
            };
        }
    };

    let policy = (config.policy_provider)();
    let pty_snapshot = (config.pty_sessions)();
    let peer_origin = classify_peer_origin_for_owod(peer_pid, pty_snapshot.as_ref());
    if policy.deny_pty_descendants
        && peer_origin.enforces_orchestrate_policy()
        && command.tier() == CapabilityTier::Orchestrate
    {
        return Envelope::ResErr {
            id,
            error: ErrorObject::new(
                ErrorCode::PtyAncestryDenied,
                format!(
                    "command `{}` denied for PTY descendant caller (fail-closed)",
                    parsed.command
                ),
            ),
        };
    }

    let decision = match policy.evaluate_command(&command) {
        Ok(d) => d,
        Err(err) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::PolicyDenied, err.to_string()),
            };
        }
    };

    if decision == McpPolicyDecision::PromptUser {
        match parsed.approval_token.as_deref() {
            Some(token) => {
                if let Err(err_obj) = verify_and_consume_approval_token(
                    token,
                    &parsed.command,
                    action,
                    &config.approvals,
                    config.approvals_dir.as_deref(),
                    consumed_tokens,
                ) {
                    return Envelope::ResErr {
                        id,
                        error: *err_obj,
                    };
                }
            }
            None => {
                return stage_approval_required_error(
                    id,
                    command,
                    &config.approvals,
                    config.on_card_staged.as_ref(),
                );
            }
        }
    }

    match (config.dispatcher)(command) {
        Ok(payload) => {
            let output = json_value_to_map(&payload).unwrap_or_default();
            if action == "capture_screenshot"
                && (output.contains_key("png_base64")
                    || output.contains_key("image_bytes")
                    || output.contains_key("image_data"))
            {
                return Envelope::ResErr {
                    id,
                    error: ErrorObject::new(
                        ErrorCode::PolicyDenied,
                        "screenshot binary bytes must never traverse owod.sock per SPEC.md §7",
                    ),
                };
            }
            serialize_command_result(id, &parsed.command, started, output)
        }
        Err(err) => Envelope::ResErr {
            id,
            error: ErrorObject::new(ErrorCode::InternalError, err.to_string()),
        },
    }
}

fn classify_peer_origin_for_owod(
    peer_pid: i32,
    pty_snapshot: Option<&owo_mux_core::ActivePtyPidSnapshot>,
) -> ControlPeerOrigin {
    let Some(snapshot) = pty_snapshot else {
        return ControlPeerOrigin::Unverified;
    };
    let Ok(pid_u32) = u32::try_from(peer_pid) else {
        return ControlPeerOrigin::Unverified;
    };
    if pid_u32 == 0 {
        return ControlPeerOrigin::Unverified;
    }
    let empty_tdev = HashMap::new();
    let (origin, _) =
        classify_peer_origin_with_session(pid_u32, None, snapshot, &empty_tdev, |pid| {
            match owo_ctl::parent_pid(i32::try_from(pid).unwrap_or(-1)) {
                Ok(Some(ppid)) => u32::try_from(ppid).ok(),
                Ok(None) => Some(1),
                Err(_) => None,
            }
        });
    origin
}

fn stage_approval_required_error(
    id: u64,
    command: ControlCommand,
    approvals: &Arc<Mutex<McpApprovalQueue>>,
    on_card_staged: Option<&ApprovalStagedCallback>,
) -> Envelope {
    let high_risk = command.tier() == CapabilityTier::Orchestrate;
    let staged: Result<StagedApprovalCard, ControlError> = match approvals.lock() {
        Ok(mut queue) => queue.stage_command(command),
        Err(_) => {
            return Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::InternalError, "approval queue lock poisoned"),
            };
        }
    };
    match staged {
        Ok(card) => {
            if let Some(cb) = on_card_staged {
                cb(&card);
            }
            let mut data = Map::new();
            data.insert("ui_surface".into(), Value::String("approve".into()));
            data.insert("expires_at_secs".into(), Value::Number(600u64.into()));
            data.insert("high_risk".into(), Value::Bool(high_risk));
            Envelope::ResErr {
                id,
                error: ErrorObject {
                    code: ErrorCode::ApprovalRequired,
                    message: "Action requires human confirmation via Micro-Approval Card.".into(),
                    retryable: false,
                    approval_id: Some(card.id),
                    data: Some(data),
                },
            }
        }
        Err(err) => Envelope::ResErr {
            id,
            error: ErrorObject::new(ErrorCode::InternalError, err.to_string()),
        },
    }
}

fn verify_and_consume_approval_token(
    token: &str,
    full_command: &str,
    action: &str,
    approvals: &Arc<Mutex<McpApprovalQueue>>,
    approvals_dir: Option<&Path>,
    consumed_tokens: &mut HashSet<String>,
) -> Result<(), Box<ErrorObject>> {
    if !is_valid_approval_id(token) {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::InvalidParams,
            "invalid approval_token format",
        )));
    }
    if consumed_tokens.contains(token) {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "approval_token already consumed (single-use)",
        )));
    }

    let now_ms = current_epoch_ms();
    if let Ok(mut queue) = approvals.lock()
        && let Some(card) = queue.get_at(token, now_ms)
        && card.status == ApprovalStatus::Approved
        && approval_matches_command(&card.tool, full_command, action)
    {
        consumed_tokens.insert(token.to_owned());
        return Ok(());
    }

    if let Some(dir) = approvals_dir
        && verify_on_disk_approval(dir, token, full_command, action, now_ms)?
    {
        consumed_tokens.insert(token.to_owned());
        return Ok(());
    }

    Err(Box::new(ErrorObject::new(
        ErrorCode::Unauthorized,
        "approval_token is missing, unapproved, expired, or mismatched",
    )))
}

fn approval_matches_command(recorded_tool: &str, full_command: &str, action: &str) -> bool {
    recorded_tool == full_command
        || recorded_tool == action
        || recorded_tool.strip_prefix("owo_mux_") == Some(action)
}

fn verify_on_disk_approval(
    approvals_dir: &Path,
    token: &str,
    full_command: &str,
    action: &str,
    now_ms: u64,
) -> Result<bool, Box<ErrorObject>> {
    let path = approvals_dir.join(format!("{token}.json"));
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(Box::new(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("cannot inspect approval record: {err}"),
            )));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record must be a regular non-symlink file",
        )));
    }
    if (meta.permissions().mode() & 0o077) != 0 {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record has insecure permissions (must be 0600)",
        )));
    }
    if meta.len() > MAX_ON_DISK_APPROVAL_BYTES {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record exceeds maximum allowed size",
        )));
    }
    let content = fs::read_to_string(&path).map_err(|err| {
        Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("failed reading approval record: {err}"),
        ))
    })?;
    let parsed: Value = serde_json::from_str(&content).map_err(|err| {
        Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("malformed approval record JSON: {err}"),
        ))
    })?;
    let Some(obj) = parsed.as_object() else {
        return Ok(false);
    };
    let status = obj.get("status").and_then(Value::as_str);
    if status != Some("approved") {
        return Ok(false);
    }
    if let Some(exp) = obj.get("expires_at_epoch_ms").and_then(Value::as_u64)
        && exp <= now_ms
    {
        return Ok(false);
    }
    let recorded_cmd = obj
        .get("command")
        .or_else(|| obj.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !approval_matches_command(recorded_cmd, full_command, action) {
        return Ok(false);
    }
    let _ = fs::remove_file(&path);
    Ok(true)
}

fn serialize_command_result(
    id: u64,
    command: &str,
    started: Instant,
    output: Map<String, Value>,
) -> Envelope {
    let result = CommandInvokeResult {
        command: command.to_owned(),
        service_id: "mux".into(),
        duration_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
        output,
    };
    value_to_res_ok(id, serde_json::to_value(&result))
}

fn value_to_res_ok(id: u64, value: Result<Value, serde_json::Error>) -> Envelope {
    match value {
        Ok(Value::Object(result)) => Envelope::ResOk { id, result },
        _ => Envelope::ResErr {
            id,
            error: ErrorObject::new(ErrorCode::InternalError, "failed to serialize response"),
        },
    }
}

fn current_service_health_status(heartbeat: &UiHeartbeat) -> ServiceHealthStatus {
    let (status, _) = evaluate_ui_heartbeat(
        heartbeat.last_beat_epoch_ms(),
        current_epoch_ms(),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    );
    match status {
        HealthStatus::Ok => ServiceHealthStatus::Healthy,
        HealthStatus::UiStalled => ServiceHealthStatus::Degraded,
        HealthStatus::NotRunning | HealthStatus::Disabled | HealthStatus::Error => {
            ServiceHealthStatus::Error
        }
    }
}

fn send_health_report(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    heartbeat: &UiHeartbeat,
    version: &str,
    started_at: Instant,
) -> Result<(), Box<CtlError>> {
    let (raw_status, heartbeat_age_ms) = evaluate_ui_heartbeat(
        heartbeat.last_beat_epoch_ms(),
        current_epoch_ms(),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    );
    let status = match raw_status {
        HealthStatus::Ok => ServiceHealthStatus::Healthy,
        HealthStatus::UiStalled => ServiceHealthStatus::Degraded,
        HealthStatus::NotRunning | HealthStatus::Disabled | HealthStatus::Error => {
            ServiceHealthStatus::Error
        }
    };
    let params = HealthReportParams {
        service_id: "mux".into(),
        status,
        version: version.to_owned(),
        uptime_secs: started_at.elapsed().as_secs(),
        heartbeat_age_ms,
        ui_hang_count: None,
        subsystems: vec![SubsystemHealth {
            name: "ui_heartbeat".into(),
            status,
            detail: None,
        }],
        last_error: None,
    };
    params.validate().map_err(Box::new)?;
    let Value::Object(map) = serde_json::to_value(&params).map_err(|err| {
        Box::new(CtlError::InvalidFrame(format!(
            "serialize health.report: {err}"
        )))
    })?
    else {
        return Err(Box::new(CtlError::InvalidFrame(
            "health.report did not serialize to object".into(),
        )));
    };
    write_frame(
        stream,
        &Envelope::Notify {
            method: "health.report".into(),
            seq: None,
            ts_ms: Some(current_epoch_ms()),
            params: map,
        },
        max_frame_bytes,
    )
    .map_err(Box::new)
}

fn send_update_readiness(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    readiness: ReadinessState,
) -> Result<(), Box<CtlError>> {
    let params = UpdateReadinessParams {
        service_id: "mux".into(),
        readiness,
        busy_reason: None,
    };
    let Value::Object(map) = serde_json::to_value(&params).map_err(|err| {
        Box::new(CtlError::InvalidFrame(format!(
            "serialize update.readiness: {err}"
        )))
    })?
    else {
        return Err(Box::new(CtlError::InvalidFrame(
            "update.readiness did not serialize to object".into(),
        )));
    };
    write_frame(
        stream,
        &Envelope::Notify {
            method: "update.readiness".into(),
            seq: None,
            ts_ms: Some(current_epoch_ms()),
            params: map,
        },
        max_frame_bytes,
    )
    .map_err(Box::new)
}

fn json_value_to_map(value: &JsonValue) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(&value.to_json_string()) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn serde_value_to_core_json(value: &Value) -> Result<JsonValue, String> {
    let raw = serde_json::to_string(value).map_err(|err| err.to_string())?;
    parse_json(&raw).map_err(|err| err.to_string())
}
