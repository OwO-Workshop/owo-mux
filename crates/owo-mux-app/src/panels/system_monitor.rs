use std::collections::BTreeMap;
use std::path::PathBuf;

use owo_mux_core::{CockpitController, CpuTicksSample, HostId, SessionId, SystemMetricsSnapshot};

/// Canonical session title for the native PTY `owo-monitor` TUI launched from the Row 3 footer trigger.
pub(crate) const OWO_MONITOR_SESSION_TITLE: &str = "OwO Monitor";
/// Canonical executable name for the native Rust TUI system monitor.
pub(crate) const OWO_MONITOR_BINARY_NAME: &str = "owo-monitor";

/// Returns the `SessionId` of an existing live native PTY `OwO Monitor` session, if any.
pub(crate) fn find_live_owo_monitor_session(controller: &CockpitController) -> Option<SessionId> {
    controller
        .sessions()
        .iter()
        .find(|session| {
            !session.is_helper
                && !session.is_webview()
                && !session.is_external_app()
                && !session.pty_exited
                && session.title.eq_ignore_ascii_case(OWO_MONITOR_SESSION_TITLE)
        })
        .map(|session| session.id)
}

/// Resolves the `owo-monitor` binary path across standard macOS/Cargo install locations, falling back to `PATH`.
pub(crate) fn resolve_owo_monitor_binary() -> String {
    let mut candidates = Vec::with_capacity(4);
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        candidates.push(PathBuf::from(home).join(".cargo/bin").join(OWO_MONITOR_BINARY_NAME));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin").join(OWO_MONITOR_BINARY_NAME));
    candidates.push(PathBuf::from("/usr/local/bin").join(OWO_MONITOR_BINARY_NAME));
    for candidate in candidates {
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    OWO_MONITOR_BINARY_NAME.to_string()
}

/// Live per-Host metrics state backing the built-in `owo-mux://system-monitor` WebView Session.
pub(crate) struct SystemMonitorState {
    /// Currently selected Host whose live metrics are displayed and polled.
    selected_host_id: HostId,
    /// Latest collected metrics snapshot per Host so switching tabs shows immediate context.
    snapshots_by_host: BTreeMap<HostId, SystemMetricsSnapshot>,
    /// Latest collection error message per Host, cleared on the next successful poll.
    errors_by_host: BTreeMap<HostId, String>,
    /// Previous raw CPU tick sample per Host used to compute zero-sleep CPU deltas on subsequent polls.
    last_ticks_by_host: BTreeMap<HostId, CpuTicksSample>,
    /// `true` while a metrics collection request for `selected_host_id` is currently in flight.
    loading: bool,
}

impl SystemMonitorState {
    /// Creates System Monitor telemetry state targeting `initial_host_id`.
    pub(crate) fn new(initial_host_id: HostId) -> Self {
        Self {
            selected_host_id: initial_host_id,
            snapshots_by_host: BTreeMap::new(),
            errors_by_host: BTreeMap::new(),
            last_ticks_by_host: BTreeMap::new(),
            loading: true,
        }
    }

    /// Returns the currently selected Host ID.
    pub(crate) fn selected_host_id(&self) -> &HostId {
        &self.selected_host_id
    }

    /// Switches the selected Host ID, marking loading active and returning `true` when the selection changed.
    pub(crate) fn select_host(&mut self, host_id: HostId) -> bool {
        if self.selected_host_id == host_id {
            return false;
        }
        self.selected_host_id = host_id;
        self.loading = true;
        true
    }

    /// Marks the currently selected Host as loading (for manual refresh requests).
    pub(crate) fn mark_loading(&mut self) {
        self.loading = true;
    }

    /// Clears the in-flight loading indicator (for example when a target Host is unavailable).
    pub(crate) fn clear_loading(&mut self) {
        self.loading = false;
    }

    /// Prunes cached snapshots, errors, and CPU ticks for a removed Host.
    pub(crate) fn remove_host(&mut self, host_id: &HostId) {
        self.snapshots_by_host.remove(host_id);
        self.errors_by_host.remove(host_id);
        self.last_ticks_by_host.remove(host_id);
    }

    /// Returns the previously recorded per-core CPU ticks for `host_id`, if any.
    pub(crate) fn last_cpu_ticks(&self, host_id: &HostId) -> Option<CpuTicksSample> {
        self.last_ticks_by_host.get(host_id).cloned()
    }

    /// Records a freshly collected snapshot for its Host, clearing any prior error for that Host.
    pub(crate) fn apply_snapshot(&mut self, snapshot: SystemMetricsSnapshot) {
        let host_id = snapshot.host_id.clone();
        if let Some(ticks) = snapshot.raw_cpu_ticks.clone() {
            self.last_ticks_by_host.insert(host_id.clone(), ticks);
        }
        self.errors_by_host.remove(&host_id);
        self.snapshots_by_host.insert(host_id.clone(), snapshot);
        if self.selected_host_id == host_id {
            self.loading = false;
        }
    }

    /// Records a non-fatal collection error for `host_id` without discarding the last good snapshot.
    pub(crate) fn apply_error(&mut self, host_id: HostId, error: String) {
        self.errors_by_host.insert(host_id.clone(), error);
        if self.selected_host_id == host_id {
            self.loading = false;
        }
    }

    /// Returns the latest snapshot cached for the currently selected Host, if any.
    pub(crate) fn selected_snapshot(&self) -> Option<&SystemMetricsSnapshot> {
        self.snapshots_by_host.get(&self.selected_host_id)
    }

    /// Returns the latest error recorded for the currently selected Host, if any.
    pub(crate) fn selected_error(&self) -> Option<&str> {
        self.errors_by_host
            .get(&self.selected_host_id)
            .map(String::as_str)
    }

    /// Returns `true` while an initial or switched-Host poll is in flight.
    pub(crate) const fn is_loading(&self) -> bool {
        self.loading
    }
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        CpuMetrics, CpuTicksSample, HostId, MemoryMetrics, SystemMetricsSnapshot, UsageCacheState,
    };

    use super::SystemMonitorState;

    #[test]
    fn monitor_state_tracks_host_selection_snapshots_and_errors() {
        let mut state = SystemMonitorState::new(HostId::new("local"));
        assert!(state.is_loading());
        assert_eq!(state.selected_host_id(), &HostId::new("local"));

        state.apply_snapshot(SystemMetricsSnapshot {
            host_id: HostId::new("local"),
            collected_at_epoch_secs: 1000,
            cpu: CpuMetrics::default(),
            memory: MemoryMetrics::default(),
            top_processes: Vec::new(),
            storage: Vec::new(),
            agent_usage: UsageCacheState::Missing,
            raw_cpu_ticks: Some(CpuTicksSample::default()),
        });
        assert!(!state.is_loading());
        assert!(state.selected_snapshot().is_some());

        assert!(state.select_host(HostId::new("devbox")));
        assert!(!state.select_host(HostId::new("devbox")));
        assert_eq!(state.selected_host_id(), &HostId::new("devbox"));
        assert!(state.is_loading());

        state.apply_error(HostId::new("devbox"), "ssh timeout".into());
        assert!(!state.is_loading());
        assert_eq!(state.selected_error(), Some("ssh timeout"));

        assert!(state.select_host(HostId::new("local")));
        assert_eq!(state.selected_host_id(), &HostId::new("local"));
        assert!(state.selected_snapshot().is_some());

        state.remove_host(&HostId::new("devbox"));
        assert!(state.select_host(HostId::new("devbox")));
        assert_eq!(state.selected_error(), None);
        state.clear_loading();
        assert!(!state.is_loading());
    }

    #[test]
    fn find_live_owo_monitor_session_matches_only_live_native_pty_sessions()
    -> Result<(), owo_mux_core::CoreError> {
        let mut controller =
            owo_mux_core::CockpitController::new(owo_mux_core::Host::local(
                HostId::new("local"),
                "Local",
            ));
        assert_eq!(super::find_live_owo_monitor_session(&controller), None);

        let helper_id = controller.create_session(
            &HostId::new("local"),
            super::OWO_MONITOR_SESSION_TITLE.into(),
            None,
        )?;
        controller.set_session_helper(helper_id, true)?;
        assert_eq!(super::find_live_owo_monitor_session(&controller), None);

        let exited_id = controller.create_session(
            &HostId::new("local"),
            super::OWO_MONITOR_SESSION_TITLE.into(),
            None,
        )?;
        controller.mark_session_pty_exited(exited_id)?;
        assert_eq!(super::find_live_owo_monitor_session(&controller), None);

        let live_id = controller.create_session(
            &HostId::new("local"),
            super::OWO_MONITOR_SESSION_TITLE.into(),
            None,
        )?;
        assert_eq!(
            super::find_live_owo_monitor_session(&controller),
            Some(live_id)
        );
        assert!(!super::resolve_owo_monitor_binary().is_empty());
        Ok(())
    }
}
