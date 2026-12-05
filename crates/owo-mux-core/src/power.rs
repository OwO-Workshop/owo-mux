#[cfg(any(test, feature = "sim"))]
use std::sync::{Arc, Mutex, MutexGuard};

use crate::domain::{Host, HostKind, KeepAliveState, Session, SessionStatus};
use crate::error::CoreError;

/// Default human-readable reason registered with macOS IOKit `powerd` (`pmset -g assertions`).
pub const DEFAULT_KEEP_ALIVE_REASON: &str =
    "OwO Mux Keep Alive prevents idle sleep for active Sessions";

/// Fallback host label used when a remote lid-safe Host carries neither an alias nor an ID.
const FALLBACK_REMOTE_HOST_LABEL: &str = "remote";

/// Starting identifier issued by `SimPowerAssertion` for synthetic OS assertion handles.
#[cfg(any(test, feature = "sim"))]
const INITIAL_SIM_ASSERTION_ID: u32 = 1;

/// Opaque handle representing an active OS power-management assertion (`IOPMAssertionID` on macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PowerAssertionHandle(u32);

impl PowerAssertionHandle {
    /// Wraps a raw numeric OS assertion identifier.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric OS assertion identifier.
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Current power supply feeding the local Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerSource {
    /// Connected to AC wall power (or desktop Mac without an internal battery).
    Ac,
    /// Running on internal laptop battery.
    Battery,
    /// Running on an uninterruptible power supply (UPS).
    Ups,
    /// Power source could not be determined by the OS probe.
    #[default]
    Unknown,
}

impl PowerSource {
    /// Returns true only when the local Host is confirmed to be on AC wall power.
    pub const fn is_ac(self) -> bool {
        matches!(self, Self::Ac)
    }

    /// Returns a human-readable power source label for the Keep Alive UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ac => "AC Power",
            Self::Battery => "Battery",
            Self::Ups => "UPS Power",
            Self::Unknown => "Unknown",
        }
    }

    /// Returns a compact power source tag for the top-right toggle pill.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Ac => "AC",
            Self::Battery => "Battery",
            Self::Ups => "UPS",
            Self::Unknown => "Idle",
        }
    }

    /// Lowercase machine-readable wire identifier for JSON state responses (`PROG-012`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ac => "ac",
            Self::Battery => "battery",
            Self::Ups => "ups",
            Self::Unknown => "unknown",
        }
    }
}

/// Snapshot of the local Host power supply and external display status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerEnvironment {
    pub source: PowerSource,
    pub external_display_connected: bool,
}

/// Honest classification of what happens to local Sessions if the laptop lid closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClamshellBehavior {
    /// Keep Alive is off; macOS idle sleep and lid-close sleep both apply.
    IdleSleepAllowed,
    /// Keep Alive is on with AC power and an external display: Apple Clamshell Mode keeps local Sessions awake.
    AppleClamshellSupported,
    /// Keep Alive is on while plugged in with no external display: lid-open idle sleep is blocked, but closing the lid still sleeps local Sessions.
    IdleOnlyAcNoExternalDisplay,
    /// Keep Alive is on while on battery or UPS: lid-open idle sleep is blocked, and closing the lid always sleeps local Sessions.
    IdleOnlyOnBattery,
    /// Keep Alive is on, but power source is unknown: lid-open idle sleep is blocked, and closing the lid may sleep local Sessions.
    IdleOnlyUnknownPower,
}

impl ClamshellBehavior {
    /// Lowercase snake_case wire identifier for JSON state responses (`PROG-012`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleSleepAllowed => "idle_sleep_allowed",
            Self::AppleClamshellSupported => "apple_clamshell_supported",
            Self::IdleOnlyAcNoExternalDisplay => "idle_only_ac_no_external_display",
            Self::IdleOnlyOnBattery => "idle_only_on_battery",
            Self::IdleOnlyUnknownPower => "idle_only_unknown_power",
        }
    }
}

/// Honest status view-model rendered by the top-right Keep Alive button and popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepAliveSummary {
    pub enabled: bool,
    pub power_source: PowerSource,
    pub external_display_connected: bool,
    pub clamshell_behavior: ClamshellBehavior,
    pub button_label: String,
    pub headline: &'static str,
    pub lid_warning: &'static str,
    pub remote_lid_safe_sessions: usize,
    pub remote_lid_safe_hosts: Vec<String>,
    pub remote_persistence_note: String,
}

/// Port seam wrapping OS idle-sleep assertions and local power/display probes.
pub trait PowerAssertion {
    /// Acquires an unprivileged idle-sleep assertion (`kIOPMAssertPreventUserIdleSystemSleep` on macOS,
    /// paired with `PreventSystemSleep` so a closed lid on AC stays awake).
    fn acquire_idle_sleep_assertion(
        &mut self,
        reason: &str,
    ) -> Result<PowerAssertionHandle, CoreError>;

    /// Releases a previously acquired assertion handle.
    fn release_assertion(&mut self, handle: PowerAssertionHandle) -> Result<(), CoreError>;

    /// Probes the local Host power source (AC/battery/UPS) and external display connectivity.
    fn probe_environment(&self) -> Result<PowerEnvironment, CoreError>;
}

/// Stateful Keep Alive coordinator owning an active OS power assertion with RAII release on drop.
pub struct KeepAliveController<P: PowerAssertion> {
    provider: P,
    active_handle: Option<PowerAssertionHandle>,
    environment: PowerEnvironment,
    reason: String,
}

impl<P: PowerAssertion> KeepAliveController<P> {
    /// Creates a disabled Keep Alive controller backed by `provider`.
    pub fn new(provider: P) -> Self {
        Self::with_reason(provider, DEFAULT_KEEP_ALIVE_REASON)
    }

    /// Creates a disabled Keep Alive controller with a custom OS assertion reason string.
    pub fn with_reason(provider: P, reason: impl Into<String>) -> Self {
        Self {
            provider,
            active_handle: None,
            environment: PowerEnvironment::default(),
            reason: reason.into(),
        }
    }

    /// Returns whether an idle-sleep assertion is currently held.
    pub const fn is_enabled(&self) -> bool {
        self.active_handle.is_some()
    }

    /// Returns the active OS assertion handle, if Keep Alive is enabled.
    pub const fn active_handle(&self) -> Option<PowerAssertionHandle> {
        self.active_handle
    }

    /// Returns the last probed local power and external display environment.
    pub const fn environment(&self) -> PowerEnvironment {
        self.environment
    }

    /// Returns the canonical `KeepAliveState` domain snapshot.
    pub const fn state(&self) -> KeepAliveState {
        KeepAliveState {
            enabled: self.is_enabled(),
            on_ac_power: self.environment.source.is_ac(),
            external_display_connected: self.environment.external_display_connected,
        }
    }

    /// Enables Keep Alive idempotently by acquiring a single OS idle-sleep assertion.
    pub fn enable(&mut self) -> Result<KeepAliveState, CoreError> {
        if self.active_handle.is_some() {
            return Ok(self.state());
        }
        let handle = self.provider.acquire_idle_sleep_assertion(&self.reason)?;
        self.active_handle = Some(handle);
        Ok(self.state())
    }

    /// Disables Keep Alive idempotently by releasing the active OS assertion if held.
    pub fn disable(&mut self) -> Result<KeepAliveState, CoreError> {
        let Some(handle) = self.active_handle else {
            return Ok(self.state());
        };
        // Release before clearing state so a failed OS call leaves the handle tracked for retry (PROG-064).
        self.provider.release_assertion(handle)?;
        self.active_handle = None;
        Ok(self.state())
    }

    /// Toggles Keep Alive on or off and returns the resulting `KeepAliveState`.
    pub fn toggle(&mut self) -> Result<KeepAliveState, CoreError> {
        if self.is_enabled() {
            self.disable()
        } else {
            self.enable()
        }
    }

    /// Probes live AC/battery and external-display status, preserving prior state on probe error.
    pub fn refresh_environment(&mut self) -> Result<PowerEnvironment, CoreError> {
        let probed = self.provider.probe_environment()?;
        self.environment = probed;
        Ok(probed)
    }

    /// Applies an off-thread `PowerEnvironment` probe result, returning `true` when state changed.
    pub fn apply_probed_environment(&mut self, probed: PowerEnvironment) -> bool {
        if self.environment == probed {
            return false;
        }
        self.environment = probed;
        true
    }

    /// Builds an honest Keep Alive status summary for the UI, including live remote lid-safe Sessions.
    pub fn summary(&self, hosts: &[Host], sessions: &[Session]) -> KeepAliveSummary {
        let (remote_lid_safe_sessions, remote_lid_safe_hosts) = sessions
            .iter()
            .filter(|session| is_live_session_status(session.status))
            .filter_map(|session| {
                hosts
                    .iter()
                    .find(|candidate| candidate.id == session.host_id && candidate.is_lid_safe)
            })
            .fold(
                (0usize, Vec::<String>::new()),
                |(count, mut names), host| {
                    let host_name = remote_host_display_name(host);
                    if !names.iter().any(|existing| existing == host_name) {
                        names.push(host_name.to_string());
                    }
                    // Clamp count at usize::MAX rather than panicking; Session counts fit trivially in usize.
                    (count.saturating_add(1), names)
                },
            );

        build_keep_alive_summary(
            self.is_enabled(),
            self.environment,
            remote_lid_safe_hosts,
            remote_lid_safe_sessions,
        )
    }
}

impl<P: PowerAssertion> Drop for KeepAliveController<P> {
    fn drop(&mut self) {
        if let Some(handle) = self.active_handle.take()
            && let Err(err) = self.provider.release_assertion(handle)
        {
            eprintln!("owo-mux failed to release Keep Alive power assertion on drop: {err}");
        }
    }
}

/// Classifies honest macOS clamshell behavior from the Keep Alive toggle and live hardware state.
pub const fn classify_clamshell_behavior(
    enabled: bool,
    environment: PowerEnvironment,
) -> ClamshellBehavior {
    if !enabled {
        return ClamshellBehavior::IdleSleepAllowed;
    }
    match environment.source {
        PowerSource::Ac if environment.external_display_connected => {
            ClamshellBehavior::AppleClamshellSupported
        }
        PowerSource::Ac => ClamshellBehavior::IdleOnlyAcNoExternalDisplay,
        PowerSource::Battery | PowerSource::Ups => ClamshellBehavior::IdleOnlyOnBattery,
        PowerSource::Unknown => ClamshellBehavior::IdleOnlyUnknownPower,
    }
}

/// Leading literal prefix for remote lid-safe host badges (`RULE-027`).
pub(crate) const LID_SAFE_BADGE_PREFIX: &str = "Lid-safe (";
/// Trailing literal suffix for remote lid-safe host badges (`RULE-027`).
pub(crate) const LID_SAFE_BADGE_SUFFIX: &str = ")";

/// Returns the display name of a lid-safe remote Host without formatting, or `None` for non-lid-safe Hosts.
pub(crate) fn lid_safe_badge_host_name(host: &Host) -> Option<&str> {
    host.is_lid_safe.then(|| remote_host_display_name(host))
}

/// Returns the formatted `Lid-safe (<host>)` badge label for remote lid-safe Hosts, or `None` for local Hosts.
pub fn lid_safe_badge_label(host: &Host) -> Option<String> {
    lid_safe_badge_host_name(host)
        .map(|name| format!("{LID_SAFE_BADGE_PREFIX}{name}{LID_SAFE_BADGE_SUFFIX}"))
}

const fn is_live_session_status(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::NeedsAttention
    )
}

fn build_keep_alive_summary(
    enabled: bool,
    environment: PowerEnvironment,
    remote_lid_safe_hosts: Vec<String>,
    remote_lid_safe_sessions: usize,
) -> KeepAliveSummary {
    let clamshell_behavior = classify_clamshell_behavior(enabled, environment);
    let button_label = if enabled {
        format!("Keep Alive: On ({})", environment.source.short_label())
    } else {
        "Keep Alive: Off".to_string()
    };

    let (headline, lid_warning) = match (clamshell_behavior, environment.source) {
        (ClamshellBehavior::IdleSleepAllowed, _) => (
            "Inactive — macOS idle sleep is enabled",
            "Local Sessions pause if macOS idles to sleep or you close the laptop lid.",
        ),
        (ClamshellBehavior::AppleClamshellSupported, _) => (
            "Active — Clamshell Mode supported (AC + external display)",
            "Preventing idle sleep via unprivileged IOKit assertion. Closing the lid keeps local Sessions awake while on AC power with an external display.",
        ),
        (ClamshellBehavior::IdleOnlyAcNoExternalDisplay, _) => (
            "Active (idle only) — AC power, no external display",
            "Prevents idle sleep while the lid stays open. Closing the laptop lid still sleeps local Sessions without an external display — dispatch long-running work to a remote SSH Host for lid-safe persistence.",
        ),
        (ClamshellBehavior::IdleOnlyOnBattery, PowerSource::Ups) => (
            "Active (idle only) — running on UPS power",
            "Prevents idle sleep while the lid stays open, but closing the laptop lid sleeps local Sessions on UPS power. macOS requires AC power plus an external display for Clamshell Mode — dispatch long-running work to a remote SSH Host for lid-safe persistence.",
        ),
        (ClamshellBehavior::IdleOnlyOnBattery, _) => (
            "Active (idle only) — running on battery",
            "Prevents idle sleep while the lid stays open, but closing the laptop lid sleeps local Sessions on battery. macOS requires AC power plus an external display for Clamshell Mode — dispatch long-running work to a remote SSH Host for lid-safe persistence.",
        ),
        (ClamshellBehavior::IdleOnlyUnknownPower, _) => (
            "Active (idle only) — power source unavailable",
            "Prevents idle sleep while the lid stays open. Power source could not be verified, so closing the laptop lid may still sleep local Sessions.",
        ),
    };

    let remote_persistence_note = if remote_lid_safe_sessions == 0 {
        "Remote SSH Host Sessions display a Lid-safe badge and persist independently when the laptop lid closes."
            .to_string()
    } else {
        let hosts_joined = remote_lid_safe_hosts.join(", ");
        if remote_lid_safe_sessions == 1 {
            format!(
                "1 active remote Session on {hosts_joined} stays alive even when the laptop lid closes."
            )
        } else {
            format!(
                "{remote_lid_safe_sessions} active remote Sessions on {hosts_joined} stay alive even when the laptop lid closes."
            )
        }
    };

    KeepAliveSummary {
        enabled,
        power_source: environment.source,
        external_display_connected: environment.external_display_connected,
        clamshell_behavior,
        button_label,
        headline,
        lid_warning,
        remote_lid_safe_sessions,
        remote_lid_safe_hosts,
        remote_persistence_note,
    }
}

fn remote_host_display_name(host: &Host) -> &str {
    match &host.kind {
        HostKind::RemoteSsh { alias } if !alias.trim().is_empty() => alias.trim(),
        _ => {
            let trimmed_id = host.id.as_str().trim();
            if trimmed_id.is_empty() {
                FALLBACK_REMOTE_HOST_LABEL
            } else {
                trimmed_id
            }
        }
    }
}

/// In-memory simulated `PowerAssertion` adapter for deterministic TDD (`PROG-045`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
pub struct SimPowerAssertion {
    state: Arc<Mutex<SimPowerState>>,
}

#[cfg(any(test, feature = "sim"))]
#[derive(Debug)]
struct SimPowerState {
    next_handle_id: u32,
    active_handles: Vec<(PowerAssertionHandle, String)>,
    acquire_count: usize,
    release_count: usize,
    environment: PowerEnvironment,
    fail_next_acquire: Option<String>,
    fail_next_release: Option<String>,
    fail_next_probe: Option<String>,
}

#[cfg(any(test, feature = "sim"))]
impl SimPowerAssertion {
    /// Creates a simulated power provider with the given initial hardware environment.
    pub fn new(environment: PowerEnvironment) -> Self {
        Self {
            state: Arc::new(Mutex::new(SimPowerState {
                next_handle_id: INITIAL_SIM_ASSERTION_ID,
                active_handles: Vec::new(),
                acquire_count: 0,
                release_count: 0,
                environment,
                fail_next_acquire: None,
                fail_next_release: None,
                fail_next_probe: None,
            })),
        }
    }

    /// Updates the simulated AC/battery and external-display environment.
    pub fn set_environment(&self, environment: PowerEnvironment) -> Result<(), CoreError> {
        let mut state = self.lock_state("set_environment")?;
        state.environment = environment;
        Ok(())
    }

    /// Injects a one-shot error for the next `acquire_idle_sleep_assertion` call.
    pub fn fail_next_acquire(&self, message: impl Into<String>) -> Result<(), CoreError> {
        let mut state = self.lock_state("fail_next_acquire")?;
        state.fail_next_acquire = Some(message.into());
        Ok(())
    }

    /// Injects a one-shot error for the next `release_assertion` call.
    pub fn fail_next_release(&self, message: impl Into<String>) -> Result<(), CoreError> {
        let mut state = self.lock_state("fail_next_release")?;
        state.fail_next_release = Some(message.into());
        Ok(())
    }

    /// Injects a one-shot error for the next `probe_environment` call.
    pub fn fail_next_probe(&self, message: impl Into<String>) -> Result<(), CoreError> {
        let mut state = self.lock_state("fail_next_probe")?;
        state.fail_next_probe = Some(message.into());
        Ok(())
    }

    /// Returns how many assertions have been successfully acquired.
    pub fn acquire_count(&self) -> Result<usize, CoreError> {
        Ok(self.lock_state("acquire_count")?.acquire_count)
    }

    /// Returns how many assertions have been successfully released.
    pub fn release_count(&self) -> Result<usize, CoreError> {
        Ok(self.lock_state("release_count")?.release_count)
    }

    /// Returns the number of assertions currently active in the sim provider.
    pub fn active_handle_count(&self) -> Result<usize, CoreError> {
        Ok(self.lock_state("active_handle_count")?.active_handles.len())
    }

    /// Returns the recorded reason strings for all currently active assertions.
    pub fn active_reasons(&self) -> Result<Vec<String>, CoreError> {
        Ok(self
            .lock_state("active_reasons")?
            .active_handles
            .iter()
            .map(|(_, reason)| reason.clone())
            .collect())
    }

    fn lock_state(&self, context: &str) -> Result<MutexGuard<'_, SimPowerState>, CoreError> {
        self.state
            .lock()
            .map_err(|_| CoreError::backend(context, "sim power state lock poisoned"))
    }
}

#[cfg(any(test, feature = "sim"))]
impl PowerAssertion for SimPowerAssertion {
    fn acquire_idle_sleep_assertion(
        &mut self,
        reason: &str,
    ) -> Result<PowerAssertionHandle, CoreError> {
        if reason.trim().is_empty() {
            return Err(CoreError::backend(
                "acquire_idle_sleep_assertion",
                "assertion reason cannot be empty",
            ));
        }
        let mut state = self.lock_state("acquire_idle_sleep_assertion")?;
        if let Some(message) = state.fail_next_acquire.take() {
            return Err(CoreError::backend("acquire_idle_sleep_assertion", message));
        }
        let raw_id = state.next_handle_id;
        let next_id = raw_id.checked_add(1).ok_or(CoreError::ArithmeticOverflow)?;
        let handle = PowerAssertionHandle::new(raw_id);
        state.next_handle_id = next_id;
        // Clamp sim telemetry counters on overflow rather than failing a synthetic test counter.
        state.acquire_count = state.acquire_count.saturating_add(1);
        state.active_handles.push((handle, reason.to_string()));
        Ok(handle)
    }

    fn release_assertion(&mut self, handle: PowerAssertionHandle) -> Result<(), CoreError> {
        let mut state = self.lock_state("release_assertion")?;
        if let Some(message) = state.fail_next_release.take() {
            return Err(CoreError::backend("release_assertion", message));
        }
        let Some(position) = state
            .active_handles
            .iter()
            .position(|(active, _)| *active == handle)
        else {
            return Err(CoreError::backend(
                "release_assertion",
                format!("unknown power assertion handle {}", handle.raw()),
            ));
        };
        state.active_handles.remove(position);
        // Clamp sim telemetry counters on overflow rather than failing a synthetic test counter.
        state.release_count = state.release_count.saturating_add(1);
        Ok(())
    }

    fn probe_environment(&self) -> Result<PowerEnvironment, CoreError> {
        let mut state = self.lock_state("probe_environment")?;
        if let Some(message) = state.fail_next_probe.take() {
            return Err(CoreError::backend("probe_environment", message));
        }
        Ok(state.environment)
    }
}
