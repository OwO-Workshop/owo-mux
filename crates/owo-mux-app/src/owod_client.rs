//! Background `QOS_CLASS_UTILITY` `owo-ctl/v1` client connecting optionally to `owod.sock`
//! (Pillar 1 Standalone-First: never auto-spawns `owod`, 0% idle CPU via `DirWatcher`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub use owo_ctl::is_launchd_socket_activation_peer;
use owo_ctl::{
    AbilitiesGetResult, AbilityManifest, BackoffConfig, ClientIdentity, CommandInvokeParams,
    CommandInvokeResult, ComponentInfo, ComponentListParams, ComponentListResult,
    ComponentStartParams, ComponentState, ConfigChangedParams, CtlClient, CtlError, DirWatcher,
    Envelope, ErrorCode, ErrorObject, EventEmitParams, EventLaggedParams, EventSubscribeParams,
    EventSubscribeResult, HANDSHAKE_TIMEOUT_MS, HealthReportParams, HelloParams, HubDrainingParams,
    MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, PING_INTERVAL_MS, PROTOCOL_NAME, PROTOCOL_VERSION,
    PROTOCOL_VERSION_STR, PeerRole, PollInterest, ProductAbilitiesRecord, ProtocolCompat,
    ProtocolTransport, ProtocolVersion, ReadinessState, ReconnectMachine, RegisterParams,
    ServiceHealthStatus, StateDeltaParams, StateEntry, StatePublishParams, StateWatchParams,
    StateWatchResult, SubsystemHealth, SummaryState, ThemePreset as CtlThemePreset, ThemeSetParams,
    UpdateDrainParams, UpdateDrainResult, UpdatePrepareParams, UpdatePrepareResult,
    UpdateReadinessParams, is_valid_approval_id, is_valid_surface_id, read_frame,
    resolve_socket_path, wait_ready, write_frame,
};
use owo_mux_core::{
    ApprovalStatus, CANONICAL_DIRECT_SOCKET_DISPLAY, CapabilityTier, ControlCommand, ControlError,
    ControlPeerOrigin, DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS, EcosystemStateCache,
    EcosystemStateDelta, EcosystemStateEntry, HealthReport, HealthStatus, JsonValue,
    MUX_ABILITY_CAPABILITIES, MUX_STATE_TABLE_KEY, McpApprovalQueue, McpPolicy, McpPolicyDecision,
    MuxLiveStateSnapshot, OwOAvatarState, SpeakEventKind, SpeakEventUpdate, StagedApprovalCard,
    ThemeOverrides, ThemePreset, UiHeartbeat, build_ability_manifest_json,
    classify_peer_origin_with_session, current_epoch_ms, default_app_control_socket_path,
    evaluate_ui_heartbeat, parse_json, validate_speak_transcript_id,
};
use serde_json::{Map, Value};

use crate::control_socket::{ApprovalStagedCallback, DispatchFn, PtySessionPidProvider};
use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// Environment variable disabling automatic `owod.sock` background dial in `UnixControlListener`.
pub const DISABLE_OWOD_CLIENT_ENV: &str = "OWO_MUX_DISABLE_OWOD_CLIENT";

/// Relative directory under `$HOME` holding Pillar 5 standalone on-disk `apr_*.json` approvals.
const APPROVALS_RELATIVE_DIR: &str = "Library/Application Support/owo/approvals";

/// Maximum file size accepted when reading an on-disk `apr_*.json` approval record (`16 KiB`).
const MAX_ON_DISK_APPROVAL_BYTES: u64 = 16 * 1024;

/// macOS `<sys/fcntl.h>` `O_NOFOLLOW` refusing symlinks atomically on `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;

/// macOS `<sys/fcntl.h>` `O_NONBLOCK` preventing FIFO open stalls.
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;

/// Poll tick slice used while connected so `Drop`/shutdown and outbound events wake promptly.
const CONNECTED_POLL_SLICE: Duration = Duration::from_millis(50);

/// Maximum queued outbound `event.emit` notifications retained while connected (`SPEC.md` §8).
const MAX_OUTBOUND_EVENTS: usize = 64;

/// Default topic pattern subscribed on `owod.sock` for event-driven Dictation tab updates.
pub const SPEAK_EVENT_SUBSCRIPTION_TOPIC: &str = "speak.*";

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

/// Callback invoked when a metadata-only `speak.*` `event.emit` or `event.lagged` arrives from `owod`.
pub type SpeakEventCallback = Arc<dyn Fn(&SpeakEventUpdate) + Send + Sync>;

/// Callback invoked whenever `owod` `state.watch` / `state.delta` updates or clears [`EcosystemStateCache`].
pub type EcosystemStateCallback = Arc<dyn Fn(&EcosystemStateCache) + Send + Sync>;

/// Maps `owo-mux-core`'s 6-state [`OwOAvatarState`] onto `owo-ctl`'s [`SummaryState`].
const fn map_avatar_to_summary_state(state: OwOAvatarState) -> SummaryState {
    match state {
        OwOAvatarState::Idle => SummaryState::Idle,
        OwOAvatarState::Thinking => SummaryState::Thinking,
        OwOAvatarState::Working => SummaryState::Working,
        OwOAvatarState::Happy => SummaryState::Happy,
        OwOAvatarState::Alert => SummaryState::Alert,
        OwOAvatarState::Sleeping => SummaryState::Sleeping,
    }
}

/// Maps `owo-ctl`'s [`SummaryState`] onto `owo-mux-core`'s [`OwOAvatarState`].
const fn map_summary_to_avatar_state(state: SummaryState) -> Option<OwOAvatarState> {
    match state {
        SummaryState::Idle => Some(OwOAvatarState::Idle),
        SummaryState::Thinking => Some(OwOAvatarState::Thinking),
        SummaryState::Working => Some(OwOAvatarState::Working),
        SummaryState::Happy => Some(OwOAvatarState::Happy),
        SummaryState::Alert => Some(OwOAvatarState::Alert),
        SummaryState::Sleeping => Some(OwOAvatarState::Sleeping),
        _ => None,
    }
}

/// Builds and fail-closed validates a `state.publish` payload from [`MuxLiveStateSnapshot`]
/// (`<= 4_096` B, zero PTY content, zero `RULE-036` secrets).
pub fn build_mux_state_publish_params(
    snapshot: &MuxLiveStateSnapshot,
) -> Result<StatePublishParams, Box<CtlError>> {
    let payload = json_value_to_map(&snapshot.to_bounded_json()).ok_or_else(|| {
        Box::new(CtlError::InvalidParams(
            "mux state.publish snapshot did not serialize to JSON object".into(),
        ))
    })?;
    if contains_secret_in_json(&Value::Object(payload.clone())) {
        return Err(Box::new(CtlError::InvalidParams(
            "mux state.publish payload rejected by RULE-036 secret scanner".into(),
        )));
    }
    let params = StatePublishParams {
        service_id: "mux".into(),
        key: MUX_STATE_TABLE_KEY.into(),
        summary_state: Some(map_avatar_to_summary_state(snapshot.summary_state)),
        payload,
    };
    params.validate().map_err(Box::new)?;
    Ok(params)
}

/// Metadata-only `mux.session.attention` event input (`SPEC.md` §6.7 & §7: `<= 4_096` B, zero PTY text/secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxSessionAttentionEvent {
    /// OwO Mux Session identifier whose attention state transitioned.
    pub session_id: u64,
    /// `true` when the Session entered `needs_attention`; `false` when cleared.
    pub needs_attention: bool,
    /// Owning host identifier (e.g. `"local"` or SSH host alias).
    pub host_id: String,
    /// Coarse lifecycle state slug (e.g. `"needs_attention"`, `"running"`, `"idle"`).
    pub state: String,
    /// Optional detected agent kind slug (e.g. `"claude"`, `"codex"`).
    pub agent: Option<String>,
    /// Unix epoch milliseconds when the transition occurred.
    pub ts_ms: u64,
}

/// Builds and fail-closed validates a metadata-only `mux.session.attention` `event.emit` payload
/// (`<= 4_096` bytes, zero PTY content, zero `RULE-036` secrets).
pub fn build_mux_session_attention_event(
    event: &MuxSessionAttentionEvent,
) -> Result<EventEmitParams, Box<CtlError>> {
    if event.session_id == 0 {
        return Err(Box::new(CtlError::InvalidParams(
            "mux.session.attention requires a positive session_id".into(),
        )));
    }
    let mut payload = Map::new();
    payload.insert("session_id".into(), Value::Number(event.session_id.into()));
    payload.insert("needs_attention".into(), Value::Bool(event.needs_attention));
    payload.insert("host_id".into(), Value::String(event.host_id.clone()));
    payload.insert("state".into(), Value::String(event.state.clone()));
    if let Some(ref agent) = event.agent {
        payload.insert("agent".into(), Value::String(agent.clone()));
    }
    payload.insert("ts_ms".into(), Value::Number(event.ts_ms.into()));

    if contains_secret_in_json(&Value::Object(payload.clone())) {
        return Err(Box::new(CtlError::InvalidParams(
            "mux.session.attention payload rejected by RULE-036 secret scanner".into(),
        )));
    }

    let params = EventEmitParams {
        topic: "mux.session.attention".into(),
        source_service: "mux".into(),
        payload,
    };
    params.validate().map_err(Box::new)?;
    Ok(params)
}

/// Callback returning current `update.prepare` readiness.
pub type UpdateReadinessProvider = Arc<dyn Fn() -> UpdatePrepareResult + Send + Sync>;

/// Callback invoked on `update.drain` to flush `sessions.json` cleanly within `deadline_ms`.
pub type UpdateDrainCallback = Arc<dyn Fn(u64) -> bool + Send + Sync>;

/// Callback returning the effective `McpPolicy` (reloaded or configured).
pub type PolicyProvider = Arc<dyn Fn() -> McpPolicy + Send + Sync>;

/// Fail-closed parent-PID lookup seam used for `LOCAL_PEERPID` PTY-ancestry verification.
pub type ParentPidLookup = Arc<dyn Fn(u32) -> Option<u32> + Send + Sync>;

/// Tracks last-applied `(config_file, blake3)` hashes so local `kqueue` reloads and inbound
/// `owod` `theme.set` / `config.changed` notifications suppress duplicate echo reloads.
#[derive(Debug, Default)]
pub struct EchoSuppressor {
    last_hashes: HashMap<String, String>,
}

impl EchoSuppressor {
    /// Creates an empty `EchoSuppressor`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the latest hash observed by the local `kqueue` watcher or written locally.
    pub fn record_local_hash(&mut self, file: impl Into<String>, blake3: impl Into<String>) {
        self.last_hashes.insert(file.into(), blake3.into());
    }

    /// Returns `true` if `(file, blake3)` differs from the last known hash and records it;
    /// returns `false` when the notification is an echo of already-applied state.
    pub fn should_apply(&mut self, file: &str, blake3: &str) -> bool {
        if self.last_hashes.get(file).map(String::as_str) == Some(blake3) {
            return false;
        }
        self.last_hashes.insert(file.to_owned(), blake3.to_owned());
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
    /// Optional callback notified on live `speak.*` `event.emit` and `event.lagged` notifications.
    pub on_speak_event: Option<SpeakEventCallback>,
    /// Optional callback notified when `state.watch` / `state.delta` updates or clears [`EcosystemStateCache`].
    pub on_ecosystem_state: Option<EcosystemStateCallback>,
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
    /// Fail-closed parent-PID lookup used by PTY-ancestry verification (defaults to `owo_ctl::parent_pid`).
    pub parent_pid_lookup: ParentPidLookup,
    /// When `true`, once per `OwodClientHandle` lifetime right after `hello` + `register`, asks
    /// `owod` (`component.list` + `component.start`) to cold-start stopped installed products.
    /// Defaults to `true` for normal GUI startup and `false` in `--headless` / test harnesses.
    pub auto_start_installed_components: bool,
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
        let drain_dispatcher = Arc::clone(&dispatcher);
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
            on_speak_event: None,
            on_ecosystem_state: None,
            readiness_provider: Arc::new(|| UpdatePrepareResult {
                ready: true,
                busy_reason: None,
                retry_after_ms: None,
            }),
            on_drain: Arc::new(move |_deadline_ms| drain_dispatcher(ControlCommand::Quit).is_ok()),
            heartbeat_interval: Duration::from_millis(PING_INTERVAL_MS),
            connect_timeout: Duration::from_millis(HANDSHAKE_TIMEOUT_MS),
            backoff_config: BackoffConfig::default(),
            drain_reconnect_ms: (100, 250),
            rng_seed: u64::from(std::process::id()) ^ 0x517C_C1B7_2722_0A95,
            parent_pid_lookup: Arc::new(default_parent_pid_lookup),
            auto_start_installed_components: true,
        }
    }
}

fn default_parent_pid_lookup(pid: u32) -> Option<u32> {
    let pid_i32 = i32::try_from(pid).ok()?;
    let ppid = owo_ctl::parent_pid(pid_i32).ok()??;
    u32::try_from(ppid).ok()
}

#[derive(Default)]
struct StatePublishSlot {
    latest: Option<StatePublishParams>,
    last_sent: Option<StatePublishParams>,
}

/// Handle owning the background `QOS_CLASS_UTILITY` `owod.sock` client thread.
pub struct OwodClientHandle {
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<OwodClientState>>,
    speak_events_subscribed: Arc<AtomicBool>,
    state_watch_subscribed: Arc<AtomicBool>,
    outbound_events: Arc<Mutex<VecDeque<EventEmitParams>>>,
    state_publish: Arc<Mutex<StatePublishSlot>>,
    ecosystem_state: Arc<Mutex<EcosystemStateCache>>,
    worker: Option<JoinHandle<()>>,
}

impl OwodClientHandle {
    /// Spawns the background `QOS_CLASS_UTILITY` `owod.sock` client thread.
    pub fn spawn(config: OwodClientConfig) -> Result<Self, ControlError> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(OwodClientState::Standalone));
        let speak_events_subscribed = Arc::new(AtomicBool::new(false));
        let state_watch_subscribed = Arc::new(AtomicBool::new(false));
        let outbound_events = Arc::new(Mutex::new(VecDeque::new()));
        let state_publish = Arc::new(Mutex::new(StatePublishSlot::default()));
        let ecosystem_state = Arc::new(Mutex::new(EcosystemStateCache::new()));

        let thread_shutdown = Arc::clone(&shutdown);
        let thread_state = Arc::clone(&state);
        let thread_speak_sub = Arc::clone(&speak_events_subscribed);
        let thread_state_watch_sub = Arc::clone(&state_watch_subscribed);
        let thread_outbound = Arc::clone(&outbound_events);
        let thread_state_publish = Arc::clone(&state_publish);
        let thread_ecosystem_state = Arc::clone(&ecosystem_state);
        let worker = thread::Builder::new()
            .name("owo-mux-owod-ctl".into())
            .spawn(move || {
                apply_thread_qos(ThreadQosClass::Utility);
                run_client_loop(
                    config,
                    thread_shutdown,
                    thread_state,
                    thread_speak_sub,
                    thread_state_watch_sub,
                    thread_outbound,
                    thread_state_publish,
                    thread_ecosystem_state,
                );
            })
            .map_err(|err| ControlError::Io {
                context: "spawn owod.sock client thread".into(),
                message: err.to_string(),
            })?;

        Ok(Self {
            shutdown,
            state,
            speak_events_subscribed,
            state_watch_subscribed,
            outbound_events,
            state_publish,
            ecosystem_state,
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

    /// Returns `true` when connected to `owod.sock` with an active `speak.*` subscription.
    #[must_use]
    pub fn is_speak_events_subscribed(&self) -> bool {
        self.speak_events_subscribed.load(Ordering::Acquire)
    }

    /// Returns `true` when connected to `owod.sock` with an active `state.watch` subscription.
    #[must_use]
    pub fn is_state_watch_subscribed(&self) -> bool {
        self.state_watch_subscribed.load(Ordering::Acquire)
    }

    /// Returns a cloned snapshot of the live open-world [`EcosystemStateCache`].
    #[must_use]
    pub fn ecosystem_state_snapshot(&self) -> EcosystemStateCache {
        lock_unpoisoned(&self.ecosystem_state).clone()
    }

    /// Validates, deduplicates, and stages a live [`MuxLiveStateSnapshot`] for `state.publish`.
    ///
    /// Always enforces `<= 4_096` B and `RULE-036` secret scanning. Retains the latest snapshot
    /// so initial connect and every reconnect automatically re-publish it. Returns `Ok(true)`
    /// when a changed snapshot is queued while connected, or `Ok(false)` when suppressed as a
    /// duplicate or while in Pillar 1 standalone mode.
    pub fn publish_state(&self, snapshot: &MuxLiveStateSnapshot) -> Result<bool, Box<CtlError>> {
        let params = build_mux_state_publish_params(snapshot)?;
        let changed = {
            let mut slot = lock_unpoisoned(&self.state_publish);
            if slot.latest.as_ref() == Some(&params) {
                false
            } else {
                slot.latest = Some(params);
                true
            }
        };
        Ok(changed && self.state() == OwodClientState::Connected)
    }

    /// Validates and enqueues a metadata-only `mux.session.attention` event for `owod.sock`.
    ///
    /// Always enforces `<= 4_096` B and `RULE-036` secret checks. Returns `Ok(true)` when queued
    /// for a live `owod` connection, or `Ok(false)` in Pillar 1 standalone mode.
    pub fn emit_session_attention(
        &self,
        event: &MuxSessionAttentionEvent,
    ) -> Result<bool, Box<CtlError>> {
        let params = build_mux_session_attention_event(event)?;
        if self.state() != OwodClientState::Connected {
            return Ok(false);
        }
        let mut queue = match self.outbound_events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if queue.len() >= MAX_OUTBOUND_EVENTS {
            queue.pop_front();
        }
        queue.push_back(params);
        Ok(true)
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
/// for `control_socket_path` (enabled only for the exact `$HOME`-rooted canonical
/// `~/Library/Application Support/owo/mux/control.sock`, unless `OWO_MUX_DISABLE_OWOD_CLIENT=1`).
#[must_use]
pub fn should_auto_connect_owod(control_socket_path: &Path) -> bool {
    if std::env::var(DISABLE_OWOD_CLIENT_ENV).ok().as_deref() == Some("1") {
        return false;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    control_socket_path == default_app_control_socket_path(Path::new(&home))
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

/// Returns `true` when `raw` is a strict SemVer 2.0.0 string compatible with OwO Mux's
/// `owo-ctl` major version (`2.x.y`, `>= MIN_PROTOCOL_VERSION`).
#[must_use]
pub fn is_compatible_protocol_semver(raw: &str) -> bool {
    ProtocolVersion::parse(raw)
        .is_ok_and(|ver| ver.major == PROTOCOL_VERSION.major && ver >= MIN_PROTOCOL_VERSION)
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

/// Selects the ordered `service_id`s eligible for one-shot startup auto-start:
/// `state == ComponentState::Stopped`, `cold_start_supported == true`, and `service_id != "mux"`.
#[must_use]
pub fn select_auto_start_components(components: &[ComponentInfo]) -> Vec<String> {
    components
        .iter()
        .filter(|comp| {
            comp.state == ComponentState::Stopped
                && comp.cold_start_supported
                && comp.service_id != "mux"
        })
        .map(|comp| comp.service_id.clone())
        .collect()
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
            SECRET_VALUE_PREFIXES.iter().any(|prefix| {
                if *prefix == "sk-" {
                    contains_token_prefixed_by(s, prefix)
                } else {
                    s.contains(prefix)
                }
            }) || s.starts_with("Bearer ")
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

/// Returns `true` when `action` (unprefixed Mux action name) is forbidden over `owod.sock`.
///
/// `mux.read_terminal` is permitted over `owod.sock` (gated by `McpPolicy` orchestrate tier)
/// so `owo mcp --service mux` can read terminal output when `owod` is active.
#[must_use]
pub fn is_data_plane_forbidden_action(_action: &str) -> bool {
    false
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

/// Resolves the default Pillar 5 on-disk approvals directory (`~/.owo/approvals`), respecting `OWO_APPROVALS_DIR` when set.
pub(crate) fn default_approvals_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os("OWO_APPROVALS_DIR")
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir));
    }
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
        Some(hint) => hint.clamp(low, high).max(jittered.min(high)),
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

#[allow(clippy::too_many_arguments)]
fn run_client_loop(
    config: OwodClientConfig,
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<OwodClientState>>,
    speak_events_subscribed: Arc<AtomicBool>,
    state_watch_subscribed: Arc<AtomicBool>,
    outbound_events: Arc<Mutex<VecDeque<EventEmitParams>>>,
    state_publish: Arc<Mutex<StatePublishSlot>>,
    ecosystem_state: Arc<Mutex<EcosystemStateCache>>,
) {
    let started_at = Instant::now();
    let mut reconnect = ReconnectMachine::new(config.backoff_config, config.rng_seed);
    let mut drain_rng = config.rng_seed ^ 0xA24B_AED4_963E_E407;
    let mut consumed_tokens: HashSet<String> = HashSet::new();
    let mut attempted_auto_start = false;

    let socket_path = match &config.socket_path {
        Some(path) => path.clone(),
        None => match resolve_socket_path() {
            Ok(path) => path,
            Err(err) => {
                if is_security_halt_error(&err) {
                    let msg = format!("owod.sock path rejected: {err}");
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod client halted (fail-closed): {msg}"));
                    set_state(&state, OwodClientState::SecurityHalted(msg));
                } else {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: owod client disabled (cannot resolve socket path): {err}"));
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
                    &speak_events_subscribed,
                    &state_watch_subscribed,
                    &outbound_events,
                    &state_publish,
                    &ecosystem_state,
                    started_at,
                    &mut consumed_tokens,
                    &mut reconnect,
                    &mut attempted_auto_start,
                );
                speak_events_subscribed.store(false, Ordering::Release);
                state_watch_subscribed.store(false, Ordering::Release);
                clear_outbound_events(&outbound_events);
                let cleared_ecosystem = {
                    let mut cache = lock_unpoisoned(&ecosystem_state);
                    cache.clear()
                };
                if cleared_ecosystem && let Some(ref callback) = config.on_ecosystem_state {
                    callback(&EcosystemStateCache::new());
                }
                match outcome {
                    SessionExit::Shutdown | SessionExit::DrainedForUpdate => {
                        return;
                    }
                    SessionExit::SecurityHalt(msg) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod client halted (fail-closed): {msg}"));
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
                        let mut no_watcher = None;
                        sleep_interruptible(delay, &shutdown, &mut no_watcher);
                    }
                    SessionExit::Disconnected => {
                        set_state(&state, OwodClientState::Standalone);
                        let delay = reconnect.on_failure();
                        sleep_interruptible(delay, &shutdown, &mut dir_watcher);
                        reconnect.on_dir_event();
                    }
                }
            }
            Err(err) => {
                if is_security_halt_error(&err) {
                    let msg = format!("owod.sock security violation: {err}");
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod client halted (fail-closed): {msg}"));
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
                sleep_interruptible(delay, &shutdown, &mut dir_watcher);
                reconnect.on_dir_event();
            }
        }
    }
}

fn sleep_interruptible(
    total: Duration,
    shutdown: &AtomicBool,
    dir_watcher: &mut Option<DirWatcher>,
) {
    let deadline = Instant::now() + total;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(WATCHER_WAIT_SLICE);
        if let Some(watcher) = dir_watcher.as_mut() {
            match watcher.wait_change(slice) {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => {
                    *dir_watcher = None;
                    thread::sleep(slice);
                }
            }
        } else {
            thread::sleep(slice);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_connected_session(
    mut client: CtlClient<UnixStream>,
    config: &OwodClientConfig,
    shutdown: &AtomicBool,
    state: &Arc<Mutex<OwodClientState>>,
    speak_events_subscribed: &AtomicBool,
    state_watch_subscribed: &AtomicBool,
    outbound_events: &Arc<Mutex<VecDeque<EventEmitParams>>>,
    state_publish: &Arc<Mutex<StatePublishSlot>>,
    ecosystem_state: &Arc<Mutex<EcosystemStateCache>>,
    started_at: Instant,
    consumed_tokens: &mut HashSet<String>,
    reconnect: &mut ReconnectMachine,
    attempted_auto_start: &mut bool,
) -> SessionExit {
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let pid = std::process::id();
    let hello = HelloParams {
        protocol: PROTOCOL_NAME.into(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap_or(262_144),
        role: PeerRole::Product,
        client: ClientIdentity {
            service_id: Some("mux".into()),
            version: version.clone(),
            pid,
            instance_id: format!("mux-{pid}"),
        },
        capabilities: MUX_ABILITY_CAPABILITIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };

    let hello_res = match client.handshake(&hello) {
        Ok(res) => res,
        Err(err) => {
            if is_security_halt_error(&err) {
                return SessionExit::SecurityHalt(err.to_string());
            }
            if matches!(err, CtlError::UnsupportedVersion(_))
                || matches!(err, CtlError::Remote(ref error) if error.code == ErrorCode::UnsupportedVersion)
            {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod protocol mismatch (client {PROTOCOL_VERSION_STR}, min {MIN_PROTOCOL_VERSION}): {err}; degrading to standalone"));
            }
            return SessionExit::Disconnected;
        }
    };
    let negotiated_semver = hello_res.negotiated_protocol_version.to_string();
    if !is_compatible_protocol_semver(&negotiated_semver) {
        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod protocol mismatch (negotiated {negotiated_semver}, expected {PROTOCOL_VERSION_STR}); degrading to standalone"));
        return SessionExit::Disconnected;
    }

    let abilities = match mux_ability_manifest() {
        Ok(manifest) => manifest,
        Err(_) => return SessionExit::Disconnected,
    };
    let register = RegisterParams {
        service_id: "mux".into(),
        version: version.clone(),
        pid,
        direct_socket_path: Some(config.direct_socket_path.clone()),
        capabilities: MUX_ABILITY_CAPABILITIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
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

    if config.auto_start_installed_components && !*attempted_auto_start {
        *attempted_auto_start = true;
        if let Err(exit) = auto_start_installed_components(&mut client) {
            return exit;
        }
    }

    let subscribe = EventSubscribeParams {
        topics: vec![SPEAK_EVENT_SUBSCRIPTION_TOPIC.into()],
    };
    if subscribe.validate().is_ok()
        && let Ok(Value::Object(sub_params)) = serde_json::to_value(&subscribe)
    {
        match client.call("event.subscribe", sub_params) {
            Ok(res_map) => {
                match serde_json::from_value::<EventSubscribeResult>(Value::Object(res_map)) {
                    Ok(parsed)
                        if parsed
                            .subscribed
                            .iter()
                            .any(|t| t == SPEAK_EVENT_SUBSCRIPTION_TOPIC) =>
                    {
                        speak_events_subscribed.store(true, Ordering::Release);
                    }
                    Ok(_) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod event.subscribe response omitted {SPEAK_EVENT_SUBSCRIPTION_TOPIC}; keeping Pillar 1 fallback"));
                    }
                    Err(err) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod event.subscribe response malformed ({err}); keeping Pillar 1 fallback"));
                    }
                }
            }
            Err(CtlError::Io { .. } | CtlError::Timeout(_)) => {
                return SessionExit::Disconnected;
            }
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod event.subscribe failed ({err}); keeping Pillar 1 fallback"));
            }
        }
    }

    let watch_params = StateWatchParams::default();
    if watch_params.validate().is_ok()
        && let Ok(Value::Object(watch_map)) = serde_json::to_value(&watch_params)
    {
        match client.call("state.watch", watch_map) {
            Ok(res_map) => {
                match serde_json::from_value::<StateWatchResult>(Value::Object(res_map)) {
                    Ok(parsed) if parsed.subscribed && parsed.validate().is_ok() => {
                        let entries = project_state_watch_entries(&parsed.snapshot);
                        let snapshot_clone = {
                            let mut cache = lock_unpoisoned(ecosystem_state);
                            cache.apply_snapshot(entries);
                            cache.clone()
                        };
                        state_watch_subscribed.store(true, Ordering::Release);
                        if let Some(ref callback) = config.on_ecosystem_state {
                            callback(&snapshot_clone);
                        }
                    }
                    Ok(_) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, "owo-mux: owod state.watch response unsubscribed or invalid; continuing standalone");
                    }
                    Err(err) => {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod state.watch response malformed ({err})"));
                    }
                }
            }
            Err(CtlError::Io { .. } | CtlError::Timeout(_) | CtlError::InvalidFrame(_)) => {
                return SessionExit::Disconnected;
            }
            Err(err) => {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod state.watch failed ({err}); continuing without ecosystem state"));
            }
        }
    }

    {
        let mut slot = lock_unpoisoned(state_publish);
        slot.last_sent = None;
    }

    clear_outbound_events(outbound_events);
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

    let (mut last_health_status, _) = evaluate_service_health(&config.heartbeat);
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
    let mut outbound_seq: u64 = 1;

    if flush_state_publish(
        &mut stream,
        max_frame_bytes,
        state_publish,
        &mut outbound_seq,
    )
    .is_err()
    {
        return SessionExit::Disconnected;
    }

    while !shutdown.load(Ordering::SeqCst) {
        if flush_outbound_events(
            &mut stream,
            max_frame_bytes,
            outbound_events,
            &mut outbound_seq,
        )
        .is_err()
        {
            return SessionExit::Disconnected;
        }
        if flush_state_publish(
            &mut stream,
            max_frame_bytes,
            state_publish,
            &mut outbound_seq,
        )
        .is_err()
        {
            return SessionExit::Disconnected;
        }

        let now = Instant::now();
        let (current_status, _) = evaluate_service_health(&config.heartbeat);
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
            &negotiated_semver,
            hello_res.protocol_compat,
            pid,
            peer_pid,
            max_frame_bytes,
            consumed_tokens,
            state,
            ecosystem_state,
        ) {
            InboundAction::Continue => {}
            InboundAction::Exit(exit) => return exit,
        }
    }

    SessionExit::Shutdown
}

fn auto_start_installed_components(client: &mut CtlClient<UnixStream>) -> Result<(), SessionExit> {
    let list_params = ComponentListParams {
        include_stopped: true,
    };
    let Ok(Value::Object(list_map)) = serde_json::to_value(&list_params) else {
        return Ok(());
    };
    let list_res_map = match client.call("component.list", list_map) {
        Ok(map) => map,
        Err(CtlError::Io { .. } | CtlError::Timeout(_) | CtlError::InvalidFrame(_)) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "owod_client",
                None,
                None,
                "owo-mux: owod component.list transport error; reconnecting",
            );
            return Err(SessionExit::Disconnected);
        }
        Err(err) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "owod_client",
                None,
                None,
                &format!("owo-mux: owod component.list failed ({err}); skipping auto-start"),
            );
            return Ok(());
        }
    };
    let parsed_list = match serde_json::from_value::<ComponentListResult>(Value::Object(list_res_map))
    {
        Ok(list) if list.validate().is_ok() => list,
        Ok(_) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "owod_client",
                None,
                None,
                "owo-mux: owod component.list response failed validation; skipping auto-start",
            );
            return Ok(());
        }
        Err(err) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "owod_client",
                None,
                None,
                &format!("owo-mux: owod component.list response malformed ({err}); skipping auto-start"),
            );
            return Ok(());
        }
    };

    for service_id in select_auto_start_components(&parsed_list.components) {
        let start_params = ComponentStartParams {
            service_id: service_id.clone(),
            timeout_ms: None,
            force: false,
            approval_token: None,
        };
        if let Err(err) = start_params.validate() {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "owod_client",
                None,
                None,
                &format!("owo-mux: skipping invalid component.start target '{service_id}': {err}"),
            );
            continue;
        }
        let mut start_map = Map::new();
        start_map.insert("service_id".into(), Value::String(service_id.clone()));
        match client.call("component.start", start_map) {
            Ok(_) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Info,
                    "owod_client",
                    None,
                    None,
                    &format!("owo-mux: owod auto-started installed component '{service_id}'"),
                );
            }
            Err(CtlError::Io { .. } | CtlError::Timeout(_) | CtlError::InvalidFrame(_)) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "owod_client",
                    None,
                    None,
                    &format!(
                        "owo-mux: owod component.start transport error for '{service_id}'; reconnecting"
                    ),
                );
                return Err(SessionExit::Disconnected);
            }
            Err(err) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "owod_client",
                    None,
                    None,
                    &format!(
                        "owo-mux: owod component.start failed for '{service_id}' ({err}); continuing"
                    ),
                );
            }
        }
    }
    Ok(())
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
    negotiated_protocol_version: &str,
    protocol_compat: Option<ProtocolCompat>,
    pid: u32,
    peer_pid: i32,
    max_frame_bytes: usize,
    consumed_tokens: &mut HashSet<String>,
    state: &Arc<Mutex<OwodClientState>>,
    ecosystem_state: &Arc<Mutex<EcosystemStateCache>>,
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
            handle_inbound_notify(&method, params, config, state, ecosystem_state)
        }
        Envelope::Req { id, method, params } => handle_inbound_request(
            stream,
            id,
            &method,
            params,
            config,
            abilities,
            version,
            negotiated_protocol_version,
            protocol_compat,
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
    ecosystem_state: &Arc<Mutex<EcosystemStateCache>>,
) -> InboundAction {
    match method {
        "theme.set" => {
            if let Ok(parsed) = serde_json::from_value::<ThemeSetParams>(Value::Object(params))
                && parsed.validate().is_ok()
                && let Err(err) = apply_theme_set(&parsed, config)
            {
                owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod theme.set notify dispatch failed: {err}"));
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
                    .map(|mut sup| sup.should_apply(&parsed.file, &parsed.blake3))
                    .unwrap_or(true);
                if should_reload && let Some(ref callback) = config.on_config_changed {
                    callback(&parsed);
                }
            }
            InboundAction::Continue
        }
        "event.emit" => {
            match serde_json::from_value::<EventEmitParams>(Value::Object(params)) {
                Ok(parsed) => {
                    if let Err(err) = parsed.validate() {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: dropped invalid owod event.emit ({err})"));
                    } else if contains_secret_in_json(&Value::Object(parsed.payload.clone())) {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, "owo-mux: dropped owod event.emit rejected by RULE-036 secret scanner");
                    } else if let Some(update) = project_speak_event_update(&parsed)
                        && let Some(ref callback) = config.on_speak_event
                    {
                        callback(&update);
                    }
                }
                Err(err) => {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: dropped malformed owod event.emit ({err})"));
                }
            }
            InboundAction::Continue
        }
        "event.lagged" => {
            match serde_json::from_value::<EventLaggedParams>(Value::Object(params)) {
                Ok(_) => {
                    if let Some(ref callback) = config.on_speak_event {
                        callback(&SpeakEventUpdate {
                            kind: SpeakEventKind::Lagged,
                            dictating: None,
                            meeting_active: None,
                            record_id: None,
                            needs_refresh: true,
                        });
                    }
                }
                Err(err) => {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: dropped malformed owod event.lagged ({err})"));
                }
            }
            InboundAction::Continue
        }
        "state.delta" => {
            match serde_json::from_value::<StateDeltaParams>(Value::Object(params)) {
                Ok(parsed) => {
                    if let Err(err) = parsed.validate() {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: dropped invalid owod state.delta ({err})"));
                    } else if parsed
                        .payload
                        .as_ref()
                        .is_some_and(|p| contains_secret_in_json(&Value::Object(p.clone())))
                    {
                        owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, "owo-mux: dropped owod state.delta rejected by RULE-036 secret scanner");
                    } else {
                        let delta = project_state_delta(&parsed);
                        let updated_snapshot = {
                            let mut cache = lock_unpoisoned(ecosystem_state);
                            cache.apply_delta(delta).then(|| cache.clone())
                        };
                        if let Some(snapshot) = updated_snapshot
                            && let Some(ref callback) = config.on_ecosystem_state
                        {
                            callback(&snapshot);
                        }
                    }
                }
                Err(err) => {
                    owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "owod_client", None, None, &format!("owo-mux: dropped malformed owod state.delta ({err})"));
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
    negotiated_protocol_version: &str,
    protocol_compat: Option<ProtocolCompat>,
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
                    protocol_version: Some(PROTOCOL_VERSION_STR.to_owned()),
                    negotiated_protocol_version: Some(negotiated_protocol_version.to_owned()),
                    transport: Some(ProtocolTransport::Owod),
                    protocol_compat,
                    capabilities: MUX_ABILITY_CAPABILITIES
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect(),
                    abilities: abilities.clone(),
                }],
            };
            value_to_res_ok(id, serde_json::to_value(&result))
        }
        "theme.set" => match serde_json::from_value::<ThemeSetParams>(Value::Object(params)) {
            Ok(parsed) => match parsed.validate() {
                Ok(()) => match apply_theme_set(&parsed, config) {
                    Ok(applied) => {
                        let mut out = Map::new();
                        out.insert("applied".into(), Value::Bool(applied));
                        Envelope::ResOk { id, result: out }
                    }
                    Err(err) => Envelope::ResErr {
                        id,
                        error: ErrorObject::new(ErrorCode::InternalError, err.to_string()),
                    },
                },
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
                        if let Err(err) =
                            send_update_readiness(stream, max_frame_bytes, ReadinessState::Draining)
                        {
                            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod update.readiness notify failed: {err}"));
                        }
                        let flushed = (config.on_drain)(deadline_ms);
                        let result = UpdateDrainResult {
                            ready: flushed,
                            flushed: Some(flushed),
                            exiting: Some(flushed),
                            busy_reason: (!flushed).then(|| "sessions_flush_failed".into()),
                        };
                        let env = value_to_res_ok(id, serde_json::to_value(&result));
                        if let Err(err) = write_frame(stream, &env, max_frame_bytes) {
                            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "owod_client", None, None, &format!("owo-mux: owod update.drain reply failed: {err}"));
                        }
                        if flushed {
                            return InboundAction::Exit(SessionExit::DrainedForUpdate);
                        }
                        set_state(state, OwodClientState::Connected);
                        return InboundAction::Continue;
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
        "lifecycle.close_windows" => match parse_lifecycle_close_windows_params(&params) {
            Ok((surface, all)) => match (config.dispatcher)(ControlCommand::CloseUiSurface {
                surface,
                all,
            }) {
                Ok(val) => {
                    let closed_count = val
                        .get("closed_count")
                        .and_then(JsonValue::as_u64)
                        .unwrap_or(0);
                    let mut out = Map::new();
                    out.insert("closed_count".into(), Value::Number(closed_count.into()));
                    if let Some(hidden) = val.get("hidden").and_then(JsonValue::as_bool) {
                        out.insert("hidden".into(), Value::Bool(hidden));
                    }
                    Envelope::ResOk { id, result: out }
                }
                Err(err) => Envelope::ResErr {
                    id,
                    error: ErrorObject::new(ErrorCode::InternalError, err.to_string()),
                },
            },
            Err(msg) => Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::InvalidParams, msg),
            },
        },
        "lifecycle.quit" => match parse_lifecycle_quit_params(&params) {
            Ok((_reason, _deadline_ms)) => match (config.dispatcher)(ControlCommand::Quit) {
                Ok(_) => {
                    set_state(state, OwodClientState::Draining);
                    let mut out = Map::new();
                    out.insert("accepted".into(), Value::Bool(true));
                    out.insert("exiting".into(), Value::Bool(true));
                    let env = Envelope::ResOk { id, result: out };
                    if let Err(err) = write_frame(stream, &env, max_frame_bytes) {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "owod_client",
                            None,
                            None,
                            &format!("owo-mux: owod lifecycle.quit reply failed: {err}"),
                        );
                    }
                    let _ = stream.flush();
                    return InboundAction::Exit(SessionExit::DrainedForUpdate);
                }
                Err(err) => Envelope::ResErr {
                    id,
                    error: ErrorObject::new(ErrorCode::InternalError, err.to_string()),
                },
            },
            Err(msg) => Envelope::ResErr {
                id,
                error: ErrorObject::new(ErrorCode::InvalidParams, msg),
            },
        },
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

fn parse_lifecycle_close_windows_params(
    params: &Map<String, Value>,
) -> Result<(Option<String>, bool), String> {
    for key in params.keys() {
        if key != "surface" && key != "all" {
            return Err(format!("lifecycle.close_windows: unknown field `{key}`"));
        }
    }
    let surface = match params.get("surface") {
        None => None,
        Some(Value::String(s)) => {
            if !is_valid_surface_id(s) {
                return Err(format!("lifecycle.close_windows: invalid surface id `{s}`"));
            }
            Some(s.clone())
        }
        Some(_) => return Err("lifecycle.close_windows: `surface` must be a string".into()),
    };
    let all = match params.get("all") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("lifecycle.close_windows: `all` must be a boolean".into()),
    };
    match (surface, all) {
        (Some(surface), None | Some(false)) => Ok((Some(surface), false)),
        (None, Some(true)) => Ok((None, true)),
        (Some(_), Some(true)) => {
            Err("lifecycle.close_windows: cannot specify both `surface` and `all: true`".into())
        }
        (None, None | Some(false)) => {
            Err("lifecycle.close_windows: must specify either `surface` or `all: true`".into())
        }
    }
}

fn parse_lifecycle_quit_params(
    params: &Map<String, Value>,
) -> Result<(Option<String>, Option<u64>), String> {
    for key in params.keys() {
        if key != "reason" && key != "deadline_ms" {
            return Err(format!("lifecycle.quit: unknown field `{key}`"));
        }
    }
    let reason = match params.get("reason") {
        None => None,
        Some(Value::String(s)) => {
            let len = s.chars().count();
            if len == 0 || len > 128 {
                return Err(format!("lifecycle.quit: reason length {len} outside 1..=128"));
            }
            Some(s.clone())
        }
        Some(_) => return Err("lifecycle.quit: `reason` must be a string".into()),
    };
    let deadline_ms = match params.get("deadline_ms") {
        None => None,
        Some(Value::Number(n)) => {
            let Some(val) = n.as_u64() else {
                return Err("lifecycle.quit: `deadline_ms` must be an integer".into());
            };
            if !(500..=60_000).contains(&val) {
                return Err(format!(
                    "lifecycle.quit: deadline_ms {val} outside 500..=60000"
                ));
            }
            Some(val)
        }
        Some(_) => return Err("lifecycle.quit: `deadline_ms` must be an integer".into()),
    };
    Ok((reason, deadline_ms))
}

fn apply_theme_set(
    params: &ThemeSetParams,
    config: &OwodClientConfig,
) -> Result<bool, ControlError> {
    if let Some(ref blake3) = params.blake3 {
        let already_applied = config.echo_suppressor.lock().is_ok_and(|sup| {
            sup.last_hashes.get("owo.toml").map(String::as_str) == Some(blake3.as_str())
        });
        if already_applied {
            return Ok(false);
        }
    }
    let Some(preset) = map_ctl_theme_preset(params.preset) else {
        return Err(ControlError::InvalidParams {
            tool: "set_theme".into(),
            message: "unsupported theme preset".into(),
        });
    };
    (config.dispatcher)(ControlCommand::SetTheme {
        preset: Some(preset),
        custom_palette_id: None,
        overrides: ThemeOverrides::default(),
    })?;
    if let Some(ref blake3) = params.blake3
        && let Ok(mut sup) = config.echo_suppressor.lock()
    {
        sup.record_local_hash("owo.toml", blake3.clone());
    }
    Ok(true)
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
            ctl_protocol_version: Some(PROTOCOL_VERSION_STR.to_owned()),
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
            Value::String(PROTOCOL_VERSION_STR.to_owned()),
        );
        output.insert(
            "ctl_protocol_version".into(),
            Value::String(PROTOCOL_VERSION_STR.to_owned()),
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
    let peer_origin =
        classify_peer_origin_for_owod(peer_pid, pty_snapshot.as_ref(), &config.parent_pid_lookup);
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
                    &command,
                    &parsed.arguments,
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

    if let ControlCommand::GetApproval { approval_id } = command {
        let found = match config.approvals.lock() {
            Ok(mut queue) => queue.get_at(&approval_id, current_epoch_ms()),
            Err(_) => {
                return Envelope::ResErr {
                    id,
                    error: ErrorObject::new(
                        ErrorCode::InternalError,
                        "approval queue lock poisoned",
                    ),
                };
            }
        };
        return match found {
            Some(card) => {
                let output = json_value_to_map(&card.to_status_payload()).unwrap_or_default();
                serialize_command_result(id, &parsed.command, started, output)
            }
            None => Envelope::ResErr {
                id,
                error: ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("approval card `{approval_id}` not found"),
                ),
            },
        };
    }

    match (config.dispatcher)(command) {
        Ok(payload) => {
            let output = json_value_to_map(&payload).unwrap_or_default();
            if contains_secret_in_json(&Value::Object(output.clone())) {
                return Envelope::ResErr {
                    id,
                    error: ErrorObject::new(
                        ErrorCode::SecretRejected,
                        "command output rejected by RULE-036 secret scanner",
                    ),
                };
            }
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
    parent_pid_lookup: &ParentPidLookup,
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
            parent_pid_lookup(pid)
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

#[allow(clippy::too_many_arguments)]
fn verify_and_consume_approval_token(
    token: &str,
    full_command: &str,
    action: &str,
    command: &ControlCommand,
    raw_arguments: &Map<String, Value>,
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
    let expected_args_preview = format_args_preview(&command.to_wire_params().to_json_string());
    if let Ok(mut queue) = approvals.lock()
        && let Some(card) = queue.get_at(token, now_ms)
        && card.status == ApprovalStatus::Approved
        && card.expires_at_epoch_ms > now_ms
        && approval_matches_command(&card.tool, full_command, action)
        && card
            .diff_lines
            .iter()
            .any(|line| line == &expected_args_preview)
    {
        consumed_tokens.insert(token.to_owned());
        return Ok(());
    }

    if let Some(dir) = approvals_dir
        && verify_on_disk_approval(dir, token, full_command, action, raw_arguments, now_ms)?
    {
        consumed_tokens.insert(token.to_owned());
        return Ok(());
    }

    Err(Box::new(ErrorObject::new(
        ErrorCode::Unauthorized,
        "approval_token is missing, unapproved, expired, or mismatched",
    )))
}

/// Verifies and consumes a single-use Pillar 5 `approval_id` for `ctl/pty_stream_attach` scoped to `(session_id, mode)`.
pub(crate) fn verify_and_consume_pty_stream_approval(
    token: &str,
    session_id: owo_mux_core::SessionId,
    mode: owo_mux_core::PtyStreamMode,
    approvals: &Arc<Mutex<McpApprovalQueue>>,
    approvals_dir: Option<&Path>,
    consumed_tokens: &Mutex<HashSet<String>>,
) -> Result<(), String> {
    if !is_valid_approval_id(token) {
        return Err("invalid approval_id format".into());
    }
    let mut consumed = consumed_tokens
        .lock()
        .map_err(|_| "approval token ledger unavailable".to_string())?;
    if consumed.contains(token) {
        return Err("approval_id already consumed (single-use)".into());
    }

    let now_ms = current_epoch_ms();
    let full_command = "mux.pty_stream_attach";
    let action = "pty_stream_attach";
    let mut raw_arguments = Map::new();
    raw_arguments.insert("mode".into(), Value::String(mode.as_str().into()));
    raw_arguments.insert(
        "session_id".into(),
        Value::Number(serde_json::Number::from(session_id.raw())),
    );
    let expected_args_json = serde_json::to_string(&raw_arguments)
        .map_err(|err| format!("failed serializing pty_stream_attach approval args: {err}"))?;
    let expected_args_preview = format_args_preview(&expected_args_json);

    if let Ok(mut queue) = approvals.lock()
        && let Some(card) = queue.get_at(token, now_ms)
        && card.status == ApprovalStatus::Approved
        && card.expires_at_epoch_ms > now_ms
        && approval_matches_command(&card.tool, full_command, action)
        && card
            .diff_lines
            .iter()
            .any(|line| line == &expected_args_preview)
    {
        consumed.insert(token.to_owned());
        return Ok(());
    }

    if let Some(dir) = approvals_dir {
        match verify_on_disk_approval(dir, token, full_command, action, &raw_arguments, now_ms) {
            Ok(true) => {
                consumed.insert(token.to_owned());
                return Ok(());
            }
            Ok(false) => {}
            Err(err) => return Err(err.message),
        }
    }

    Err("approval_id is missing, unapproved, expired, or mismatched for (session_id, mode)".into())
}

fn format_args_preview(raw_json: &str) -> String {
    let truncated: String = raw_json.chars().take(240).collect();
    if raw_json.chars().count() > 240 {
        format!("+ args: {truncated}…")
    } else {
        format!("+ args: {truncated}")
    }
}

fn approval_matches_command(recorded_tool: &str, full_command: &str, action: &str) -> bool {
    recorded_tool == full_command
        || recorded_tool == action
        || recorded_tool.strip_prefix("owo_mux_") == Some(action)
        || recorded_tool.strip_prefix("ctl/") == Some(action)
}

fn current_euid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid(2)` is thread-safe, takes no arguments, and always succeeds.
    unsafe { geteuid() }
}

fn verify_on_disk_approval(
    approvals_dir: &Path,
    token: &str,
    full_command: &str,
    action: &str,
    raw_arguments: &Map<String, Value>,
    now_ms: u64,
) -> Result<bool, Box<ErrorObject>> {
    let path = approvals_dir.join(format!("{token}.json"));
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "macos")]
    opts.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    let file = match opts.open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(Box::new(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("cannot open approval record safely: {err}"),
            )));
        }
    };
    let meta = file.metadata().map_err(|err| {
        Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("cannot fstat approval record: {err}"),
        ))
    })?;
    if !meta.file_type().is_file() {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record must be a regular non-symlink file",
        )));
    }
    if meta.uid() != current_euid() {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record owner UID mismatch",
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
    let mut buf = Vec::new();
    file.take(MAX_ON_DISK_APPROVAL_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| {
            Box::new(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("failed reading approval record: {err}"),
            ))
        })?;
    if buf.len() as u64 > MAX_ON_DISK_APPROVAL_BYTES {
        return Err(Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            "on-disk approval record exceeds maximum allowed size",
        )));
    }
    let parsed: Value = serde_json::from_slice(&buf).map_err(|err| {
        Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("malformed approval record JSON: {err}"),
        ))
    })?;
    let Some(obj) = parsed.as_object() else {
        return Ok(false);
    };
    if obj.get("status").and_then(Value::as_str) != Some("approved") {
        return Ok(false);
    }
    let Some(exp) = obj.get("expires_at_epoch_ms").and_then(Value::as_u64) else {
        return Ok(false);
    };
    if exp <= now_ms {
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
    if !raw_arguments.is_empty() {
        let Some(recorded_args) = obj.get("arguments").and_then(Value::as_object) else {
            return Ok(false);
        };
        if recorded_args != raw_arguments {
            return Ok(false);
        }
    } else if let Some(recorded_args) = obj.get("arguments").and_then(Value::as_object)
        && recorded_args != raw_arguments
    {
        return Ok(false);
    }
    fs::remove_file(&path).map_err(|err| {
        Box::new(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("failed consuming single-use on-disk approval record: {err}"),
        ))
    })?;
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

fn evaluate_service_health(heartbeat: &UiHeartbeat) -> (ServiceHealthStatus, Option<u64>) {
    let (status, heartbeat_age_ms) = evaluate_ui_heartbeat(
        heartbeat.last_beat_epoch_ms(),
        current_epoch_ms(),
        DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    );
    let mapped = match status {
        HealthStatus::Ok => ServiceHealthStatus::Healthy,
        HealthStatus::UiStalled => ServiceHealthStatus::Degraded,
        HealthStatus::NotRunning | HealthStatus::Disabled | HealthStatus::Error => {
            ServiceHealthStatus::Error
        }
    };
    (mapped, heartbeat_age_ms)
}

fn send_health_report(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    heartbeat: &UiHeartbeat,
    version: &str,
    started_at: Instant,
) -> Result<(), Box<CtlError>> {
    let (status, heartbeat_age_ms) = evaluate_service_health(heartbeat);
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
    let Value::Object(mut map) = serde_json::to_value(&params).map_err(|err| {
        Box::new(CtlError::InvalidFrame(format!(
            "serialize health.report: {err}"
        )))
    })?
    else {
        return Err(Box::new(CtlError::InvalidFrame(
            "health.report did not serialize to object".into(),
        )));
    };
    map.insert(
        "ctl_protocol_version".into(),
        Value::String(PROTOCOL_VERSION_STR.to_owned()),
    );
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

fn flush_outbound_events(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    outbound_events: &Arc<Mutex<VecDeque<EventEmitParams>>>,
    next_seq: &mut u64,
) -> Result<(), Box<CtlError>> {
    let batch: Vec<EventEmitParams> = {
        let mut queue = match outbound_events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        queue.drain(..).collect()
    };
    for event in batch {
        let Value::Object(map) = serde_json::to_value(&event).map_err(|err| {
            Box::new(CtlError::InvalidFrame(format!(
                "serialize event.emit: {err}"
            )))
        })?
        else {
            continue;
        };
        let seq = *next_seq;
        *next_seq = next_seq.saturating_add(1);
        write_frame(
            stream,
            &Envelope::Notify {
                method: "event.emit".into(),
                seq: Some(seq),
                ts_ms: Some(current_epoch_ms()),
                params: map,
            },
            max_frame_bytes,
        )
        .map_err(Box::new)?;
    }
    Ok(())
}

/// Projects a validated metadata-only `speak.*` `event.emit` payload into [`SpeakEventUpdate`].
///
/// Drops any raw transcript text fields so only coarse state flags and opaque `record_id` cross.
fn project_speak_event_update(event: &EventEmitParams) -> Option<SpeakEventUpdate> {
    let kind = match event.topic.as_str() {
        "speak.state.changed" => SpeakEventKind::StateChanged,
        "speak.dictation.committed" => SpeakEventKind::DictationCommitted,
        "speak.meeting.state" => SpeakEventKind::MeetingState,
        "speak.meeting.detected" => SpeakEventKind::MeetingDetected,
        _ => return None,
    };
    let dictating = event
        .payload
        .get("dictating")
        .and_then(Value::as_bool)
        .or_else(|| {
            event
                .payload
                .get("state")
                .and_then(Value::as_str)
                .map(|s| s == "dictating" || s == "recording")
        });
    let meeting_active = event
        .payload
        .get("meeting_active")
        .and_then(Value::as_bool)
        .or_else(|| {
            matches!(kind, SpeakEventKind::MeetingState)
                .then(|| event.payload.get("active").and_then(Value::as_bool))
                .flatten()
        });
    let record_id = event
        .payload
        .get("record_id")
        .and_then(Value::as_str)
        .filter(|id| validate_speak_transcript_id(id).is_ok())
        .map(str::to_owned);
    Some(SpeakEventUpdate {
        kind,
        dictating,
        meeting_active,
        record_id,
        needs_refresh: true,
    })
}

fn contains_token_prefixed_by(haystack: &str, prefix: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(prefix) {
        let abs = offset + pos;
        let at_boundary =
            abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric() && bytes[abs - 1] != b'_';
        if at_boundary {
            return true;
        }
        offset = abs + 1;
    }
    false
}

fn clear_outbound_events(outbound_events: &Arc<Mutex<VecDeque<EventEmitParams>>>) {
    let mut queue = match outbound_events.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    queue.clear();
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn flush_state_publish(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    state_publish: &Arc<Mutex<StatePublishSlot>>,
    next_seq: &mut u64,
) -> Result<(), Box<CtlError>> {
    let pending = {
        let slot = lock_unpoisoned(state_publish);
        match (&slot.latest, &slot.last_sent) {
            (Some(latest), Some(last_sent)) if latest == last_sent => None,
            (Some(latest), _) => Some(latest.clone()),
            (None, _) => None,
        }
    };
    let Some(params) = pending else {
        return Ok(());
    };
    let Value::Object(map) = serde_json::to_value(&params).map_err(|err| {
        Box::new(CtlError::InvalidFrame(format!(
            "serialize state.publish: {err}"
        )))
    })?
    else {
        return Ok(());
    };
    let seq = *next_seq;
    *next_seq = next_seq.saturating_add(1);
    write_frame(
        stream,
        &Envelope::Notify {
            method: "state.publish".into(),
            seq: Some(seq),
            ts_ms: Some(current_epoch_ms()),
            params: map,
        },
        max_frame_bytes,
    )
    .map_err(Box::new)?;
    let mut slot = lock_unpoisoned(state_publish);
    slot.last_sent = Some(params);
    Ok(())
}

fn extract_display_label_from_payload(payload: &Map<String, Value>) -> Option<String> {
    for key in ["display_name", "label", "name"] {
        if let Some(raw) = payload.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn project_state_watch_entries(entries: &[StateEntry]) -> Vec<EcosystemStateEntry> {
    entries
        .iter()
        .filter(|entry| !contains_secret_in_json(&Value::Object(entry.payload.clone())))
        .map(|entry| EcosystemStateEntry {
            service_id: entry.service_id.clone(),
            key: entry.key.clone(),
            summary_state: entry.summary_state.and_then(map_summary_to_avatar_state),
            display_label: extract_display_label_from_payload(&entry.payload),
            updated_at_unix_ms: entry.updated_at_unix_ms,
        })
        .collect()
}

fn project_state_delta(delta: &StateDeltaParams) -> EcosystemStateDelta {
    EcosystemStateDelta {
        service_id: delta.service_id.clone(),
        key: delta.key.clone(),
        removed: delta.removed,
        summary_state: delta.summary_state.and_then(map_summary_to_avatar_state),
        display_label: delta
            .payload
            .as_ref()
            .and_then(extract_display_label_from_payload),
        updated_at_unix_ms: delta.updated_at_unix_ms,
    }
}
