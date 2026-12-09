//! Pure-Rust projection of `OwO Mux` live state for `owod` `state.publish` (`SPEC.md` §6.8)
//! and open-world `EcosystemStateCache` for `state.watch` / `state.delta` ecosystem indicators.

use std::collections::BTreeMap;

use crate::controller::CockpitController;
use crate::domain::SessionStatus;
use crate::json::JsonValue;
use crate::terminal_bridge::{
    ActiveRunningPhase, OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX, OWO_TOKEN_IDLE_HEX,
    OWO_TOKEN_SLEEPING_HEX, OWO_TOKEN_THINKING_HEX, OWO_TOKEN_WORKING_HEX, OwOAvatarState,
};

/// Canonical `StateTable` key published by `OwO Mux` under `service_id: "mux"`.
pub const MUX_STATE_TABLE_KEY: &str = "summary";

/// Hard byte ceiling for `state.publish` JSON payloads (`4 KiB`, `SPEC.md` §6.8).
pub const MAX_STATE_PUBLISH_PAYLOAD_BYTES: usize = 4_096;

/// Default maximum character count for sanitized workspace label/folder/host metadata fields.
const MAX_WORKSPACE_FIELD_CHARS: usize = 160;

/// Maximum character count for a rendered ecosystem service display label.
const MAX_ECOSYSTEM_LABEL_CHARS: usize = 48;

/// Metadata-only active workspace descriptor published in `state.publish` (zero PTY text or secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWorkspaceMetadata {
    /// Sanitized display label of the active Session.
    pub session_label: String,
    /// Optional sanitized display name of the folder containing the active Session.
    pub folder_name: Option<String>,
    /// Sanitized identifier of the host owning the active Session.
    pub host_id: String,
}

/// Deterministic live `OwO Mux` state snapshot projected from `CockpitController` for `owod` `state.publish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxLiveStateSnapshot {
    /// Aggregate 6-state summary (`idle | thinking | working | happy | alert | sleeping`).
    pub summary_state: OwOAvatarState,
    /// Count of Sessions currently in `SessionStatus::Running`.
    pub active_session_count: usize,
    /// Count of Sessions currently in `SessionStatus::NeedsAttention`.
    pub attention_count: usize,
    /// Count of Sessions currently in `SessionStatus::Error`.
    pub error_count: usize,
    /// Total number of tracked Sessions across all statuses.
    pub total_session_count: usize,
    /// Optional metadata-only active workspace summary (omitted when no Session is focused).
    pub active_workspace: Option<ActiveWorkspaceMetadata>,
}

impl MuxLiveStateSnapshot {
    /// Serializes this snapshot's metadata payload into a `JsonValue::Object` guaranteed to stay
    /// strictly within `MAX_STATE_PUBLISH_PAYLOAD_BYTES` (`<= 4_096` bytes).
    #[must_use]
    pub fn to_bounded_json(&self) -> JsonValue {
        let mut workspace = self
            .active_workspace
            .as_ref()
            .map(|ws| ActiveWorkspaceMetadata {
                session_label: sanitize_single_line(&ws.session_label, MAX_WORKSPACE_FIELD_CHARS),
                folder_name: ws
                    .folder_name
                    .as_deref()
                    .map(|name| sanitize_single_line(name, MAX_WORKSPACE_FIELD_CHARS))
                    .filter(|name| !name.is_empty()),
                host_id: sanitize_single_line(&ws.host_id, MAX_WORKSPACE_FIELD_CHARS),
            });

        let candidate = self.build_payload_object(workspace.as_ref());
        if candidate.to_json_string().len() <= MAX_STATE_PUBLISH_PAYLOAD_BYTES {
            return candidate;
        }

        if let Some(ref mut ws) = workspace {
            for limit in [64usize, 32, 16] {
                ws.session_label = truncate_chars(&ws.session_label, limit);
                ws.folder_name = ws
                    .folder_name
                    .as_deref()
                    .map(|name| truncate_chars(name, limit))
                    .filter(|name| !name.is_empty());
                ws.host_id = truncate_chars(&ws.host_id, limit);
                let shrunk = self.build_payload_object(Some(ws));
                if shrunk.to_json_string().len() <= MAX_STATE_PUBLISH_PAYLOAD_BYTES {
                    return shrunk;
                }
            }
        }

        self.build_payload_object(None)
    }

    fn build_payload_object(&self, workspace: Option<&ActiveWorkspaceMetadata>) -> JsonValue {
        let mut fields = BTreeMap::new();
        fields.insert(
            "active_session_count".to_string(),
            JsonValue::Integer(i64::try_from(self.active_session_count).unwrap_or(i64::MAX)),
        );
        fields.insert(
            "attention_count".to_string(),
            JsonValue::Integer(i64::try_from(self.attention_count).unwrap_or(i64::MAX)),
        );
        fields.insert(
            "error_count".to_string(),
            JsonValue::Integer(i64::try_from(self.error_count).unwrap_or(i64::MAX)),
        );
        fields.insert(
            "total_session_count".to_string(),
            JsonValue::Integer(i64::try_from(self.total_session_count).unwrap_or(i64::MAX)),
        );
        if let Some(ws) = workspace {
            let mut ws_fields = BTreeMap::new();
            ws_fields.insert(
                "session_label".to_string(),
                JsonValue::String(ws.session_label.clone()),
            );
            if let Some(ref folder_name) = ws.folder_name {
                ws_fields.insert(
                    "folder_name".to_string(),
                    JsonValue::String(folder_name.clone()),
                );
            }
            ws_fields.insert("host_id".to_string(), JsonValue::String(ws.host_id.clone()));
            fields.insert("active_workspace".to_string(), JsonValue::Object(ws_fields));
        }
        JsonValue::Object(fields)
    }
}

/// Projects `CockpitController` session and folder state into a deterministic `MuxLiveStateSnapshot`.
#[must_use]
pub fn project_mux_live_state(controller: &CockpitController) -> MuxLiveStateSnapshot {
    project_mux_live_state_with_context(controller, None, false, false)
}

/// Projects `CockpitController` state plus optional active running phase, sleep, and transient happy
/// flags onto the canonical 6-state `summary_state` vocabulary (`error > attention > running > happy > sleeping > idle`).
#[must_use]
pub fn project_mux_live_state_with_context(
    controller: &CockpitController,
    active_running_phase: Option<ActiveRunningPhase>,
    is_sleeping: bool,
    happy_transient: bool,
) -> MuxLiveStateSnapshot {
    let sessions = controller.sessions();
    let active_id = controller.active_session_id();

    let mut active_session_count = 0usize;
    let mut attention_count = 0usize;
    let mut error_count = 0usize;
    let mut active_is_running = false;

    for session in sessions {
        match session.status {
            SessionStatus::Error => error_count += 1,
            SessionStatus::NeedsAttention => attention_count += 1,
            SessionStatus::Running => {
                active_session_count += 1;
                if active_id == Some(session.id) {
                    active_is_running = true;
                }
            }
            SessionStatus::Stopped => {}
        }
    }

    let summary_state = if error_count > 0 || attention_count > 0 {
        OwOAvatarState::Alert
    } else if active_session_count > 0 {
        if active_is_running && active_running_phase == Some(ActiveRunningPhase::Thinking) {
            OwOAvatarState::Thinking
        } else {
            OwOAvatarState::Working
        }
    } else if happy_transient {
        OwOAvatarState::Happy
    } else if is_sleeping {
        OwOAvatarState::Sleeping
    } else {
        OwOAvatarState::Idle
    };

    let active_workspace = active_id
        .and_then(|id| controller.session(id))
        .map(|session| {
            let folder_name = session
                .folder_id
                .as_deref()
                .and_then(|fid| controller.folder(fid))
                .map(|folder| sanitize_single_line(&folder.name, MAX_WORKSPACE_FIELD_CHARS))
                .filter(|name| !name.is_empty());
            ActiveWorkspaceMetadata {
                session_label: sanitize_single_line(&session.title, MAX_WORKSPACE_FIELD_CHARS),
                folder_name,
                host_id: sanitize_single_line(session.host_id.as_str(), MAX_WORKSPACE_FIELD_CHARS),
            }
        });

    MuxLiveStateSnapshot {
        summary_state,
        active_session_count,
        attention_count,
        error_count,
        total_session_count: sessions.len(),
        active_workspace,
    }
}

/// Single retained `StateTable` entry projected for open-world ecosystem status caching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcosystemStateEntry {
    /// Open-world OwO product/component identifier (e.g. `"speak"`, `"print"`, `"custom-plugin"`).
    pub service_id: String,
    /// Per-service `StateTable` key (e.g. `"summary"`).
    pub key: String,
    /// Optional canonical 6-state summary badge.
    pub summary_state: Option<OwOAvatarState>,
    /// Optional human-friendly display label extracted from metadata payload.
    pub display_label: Option<String>,
    /// Unix epoch milliseconds when this entry was last updated.
    pub updated_at_unix_ms: u64,
}

/// Live `state.delta` mutation applied to [`EcosystemStateCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcosystemStateDelta {
    /// Open-world service identifier.
    pub service_id: String,
    /// Per-service `StateTable` key.
    pub key: String,
    /// `true` when the entry was evicted (disconnect / `NOTE_EXIT`).
    pub removed: bool,
    /// Optional canonical 6-state summary badge (present on upserts).
    pub summary_state: Option<OwOAvatarState>,
    /// Optional human-friendly display label extracted from metadata payload.
    pub display_label: Option<String>,
    /// Unix epoch milliseconds when the delta occurred.
    pub updated_at_unix_ms: u64,
}

/// Aggregated live state for a single discovered service in [`EcosystemStateCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcosystemServiceState {
    /// Open-world service identifier.
    pub service_id: String,
    /// Retained entries keyed by `StateTable` key.
    pub entries: BTreeMap<String, EcosystemStateEntry>,
}

impl EcosystemServiceState {
    /// Returns the service's effective `summary_state`, preferring `"summary"` when present and
    /// otherwise selecting the highest-priority state across all retained keys.
    #[must_use]
    pub fn summary_state(&self) -> OwOAvatarState {
        if let Some(summary) = self
            .entries
            .get(MUX_STATE_TABLE_KEY)
            .and_then(|entry| entry.summary_state)
        {
            return summary;
        }
        self.entries
            .values()
            .filter_map(|entry| entry.summary_state)
            .max_by_key(|state| summary_state_priority(*state))
            .unwrap_or(OwOAvatarState::Idle)
    }

    /// Returns the human-friendly label for this service, preferring explicit metadata over a
    /// title-cased form of `service_id`.
    #[must_use]
    pub fn display_label(&self) -> String {
        if let Some(label) = self
            .entries
            .get(MUX_STATE_TABLE_KEY)
            .and_then(|entry| entry.display_label.as_deref())
            .map(|raw| sanitize_single_line(raw, MAX_ECOSYSTEM_LABEL_CHARS))
            .filter(|label| !label.is_empty())
        {
            return label;
        }
        for entry in self.entries.values() {
            if let Some(label) = entry
                .display_label
                .as_deref()
                .map(|raw| sanitize_single_line(raw, MAX_ECOSYSTEM_LABEL_CHARS))
                .filter(|label| !label.is_empty())
            {
                return label;
            }
        }
        format_service_display_label(&self.service_id)
    }

    /// Returns the newest `updated_at_unix_ms` timestamp across this service's retained entries.
    #[must_use]
    pub fn updated_at_unix_ms(&self) -> u64 {
        self.entries
            .values()
            .map(|entry| entry.updated_at_unix_ms)
            .max()
            .unwrap_or(0)
    }
}

/// View-model badge rendered generically in `OwO Mux` sidebar and status bar HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcosystemStatusBadge {
    /// Open-world service identifier.
    pub service_id: String,
    /// Human-friendly display label.
    pub display_label: String,
    /// Canonical 6-state summary badge.
    pub summary_state: OwOAvatarState,
    /// Short lowercase state label (`"idle"`, `"thinking"`, `"working"`, `"happy"`, `"alert"`, `"sleeping"`).
    pub state_label: &'static str,
    /// Canonical `tokens.json` hex accent color for `summary_state`.
    pub dot_color_hex: &'static str,
    /// Most recent freshness timestamp in Unix epoch milliseconds.
    pub updated_at_unix_ms: u64,
    /// Single-line tooltip describing the service and its current state.
    pub tooltip: String,
}

/// Open-world cache of live `owod` `StateTable` snapshots keyed by arbitrary `service_id: String`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EcosystemStateCache {
    services: BTreeMap<String, EcosystemServiceState>,
}

impl EcosystemStateCache {
    /// Creates an empty open-world `EcosystemStateCache`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the entire cache from a fresh `state.watch` snapshot (evicting stale entries).
    pub fn apply_snapshot(&mut self, entries: Vec<EcosystemStateEntry>) {
        self.services.clear();
        for entry in entries {
            if entry.service_id.is_empty() || entry.key.is_empty() {
                continue;
            }
            let service = self
                .services
                .entry(entry.service_id.clone())
                .or_insert_with(|| EcosystemServiceState {
                    service_id: entry.service_id.clone(),
                    entries: BTreeMap::new(),
                });
            service.entries.insert(entry.key.clone(), entry);
        }
    }

    /// Applies a single `state.delta` update or removal. Returns `true` when the cache changed.
    pub fn apply_delta(&mut self, delta: EcosystemStateDelta) -> bool {
        if delta.service_id.is_empty() || delta.key.is_empty() {
            return false;
        }
        if delta.removed {
            let Some(service) = self.services.get_mut(&delta.service_id) else {
                return false;
            };
            let removed = service.entries.remove(&delta.key).is_some();
            if service.entries.is_empty() {
                self.services.remove(&delta.service_id);
            }
            return removed;
        }

        let entry = EcosystemStateEntry {
            service_id: delta.service_id.clone(),
            key: delta.key.clone(),
            summary_state: delta.summary_state,
            display_label: delta.display_label,
            updated_at_unix_ms: delta.updated_at_unix_ms,
        };
        let service =
            self.services
                .entry(delta.service_id)
                .or_insert_with(|| EcosystemServiceState {
                    service_id: entry.service_id.clone(),
                    entries: BTreeMap::new(),
                });
        let unchanged = service.entries.get(&entry.key) == Some(&entry);
        if unchanged {
            return false;
        }
        service.entries.insert(entry.key.clone(), entry);
        true
    }

    /// Clears all cached entries (invoked on `owod.sock` disconnect). Returns `true` if non-empty.
    pub fn clear(&mut self) -> bool {
        if self.services.is_empty() {
            return false;
        }
        self.services.clear();
        true
    }

    /// Returns `true` when no live ecosystem services are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
    }

    /// Returns the number of distinct services currently cached.
    #[must_use]
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    /// Looks up a cached service by open-world `service_id`.
    #[must_use]
    pub fn service(&self, service_id: &str) -> Option<&EcosystemServiceState> {
        self.services.get(service_id)
    }

    /// Projects sorted live status badges for every cached service, optionally excluding
    /// `exclude_service_id` (e.g. `Some("mux")` so Mux renders sibling OwO components).
    #[must_use]
    pub fn project_badges(&self, exclude_service_id: Option<&str>) -> Vec<EcosystemStatusBadge> {
        self.services
            .values()
            .filter(|svc| exclude_service_id != Some(svc.service_id.as_str()))
            .map(|svc| {
                let summary_state = svc.summary_state();
                let display_label = svc.display_label();
                let state_label = summary_state.as_str();
                let dot_color_hex = summary_state_color_hex(summary_state);
                let tooltip = format!("{display_label} · {state_label}");
                EcosystemStatusBadge {
                    service_id: svc.service_id.clone(),
                    display_label,
                    summary_state,
                    state_label,
                    dot_color_hex,
                    updated_at_unix_ms: svc.updated_at_unix_ms(),
                    tooltip,
                }
            })
            .collect()
    }
}

/// Maps a canonical 6-state `summary_state` to its `tokens.json` hex accent color.
#[must_use]
pub const fn summary_state_color_hex(state: OwOAvatarState) -> &'static str {
    match state {
        OwOAvatarState::Idle => OWO_TOKEN_IDLE_HEX,
        OwOAvatarState::Thinking => OWO_TOKEN_THINKING_HEX,
        OwOAvatarState::Working => OWO_TOKEN_WORKING_HEX,
        OwOAvatarState::Happy => OWO_TOKEN_HAPPY_HEX,
        OwOAvatarState::Alert => OWO_TOKEN_ALERT_HEX,
        OwOAvatarState::Sleeping => OWO_TOKEN_SLEEPING_HEX,
    }
}

/// Returns deterministic aggregation precedence for the 6-state `summary_state` vocabulary.
#[must_use]
pub const fn summary_state_priority(state: OwOAvatarState) -> u8 {
    match state {
        OwOAvatarState::Sleeping => 0,
        OwOAvatarState::Idle => 1,
        OwOAvatarState::Happy => 2,
        OwOAvatarState::Thinking => 3,
        OwOAvatarState::Working => 4,
        OwOAvatarState::Alert => 5,
    }
}

/// Formats an arbitrary `service_id` (e.g. `"custom-plugin"`, `"print"`) into a concise display label.
#[must_use]
pub fn format_service_display_label(service_id: &str) -> String {
    let mut words = Vec::new();
    for part in service_id.split(['-', '_', '.']) {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            let mut word = String::new();
            for upper in first.to_uppercase() {
                word.push(upper);
            }
            word.push_str(chars.as_str());
            words.push(word);
        }
    }
    if words.is_empty() {
        truncate_chars(service_id.trim(), MAX_ECOSYSTEM_LABEL_CHARS)
    } else {
        truncate_chars(&words.join(" "), MAX_ECOSYSTEM_LABEL_CHARS)
    }
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::new();
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if cleaned.is_empty() || prev_space {
                continue;
            }
            prev_space = true;
            cleaned.push(' ');
        } else {
            prev_space = false;
            cleaned.push(mapped);
        }
        count += 1;
        if count >= max_chars {
            break;
        }
    }
    cleaned.trim().to_string()
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveWorkspaceMetadata, EcosystemStateCache, EcosystemStateDelta, EcosystemStateEntry,
        MAX_STATE_PUBLISH_PAYLOAD_BYTES, MUX_STATE_TABLE_KEY, MuxLiveStateSnapshot,
        format_service_display_label, project_mux_live_state, project_mux_live_state_with_context,
        summary_state_color_hex,
    };
    use crate::controller::CockpitController;
    use crate::domain::{Host, HostId, SessionStatus};
    use crate::terminal_bridge::{
        ActiveRunningPhase, OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX, OWO_TOKEN_IDLE_HEX,
        OWO_TOKEN_SLEEPING_HEX, OWO_TOKEN_THINKING_HEX, OWO_TOKEN_WORKING_HEX, OwOAvatarState,
    };

    fn test_controller_with_host() -> (CockpitController, HostId) {
        let host_id = HostId::new("local");
        let controller = CockpitController::new(Host::local(host_id.clone(), "Local"));
        (controller, host_id)
    }

    #[test]
    fn project_mux_live_state_maps_every_session_status_combination_deterministically() {
        let (mut controller, host_id) = test_controller_with_host();

        let empty = project_mux_live_state(&controller);
        assert_eq!(empty.summary_state, OwOAvatarState::Idle);
        assert_eq!(empty.active_session_count, 0);
        assert_eq!(empty.attention_count, 0);
        assert_eq!(empty.error_count, 0);
        assert_eq!(empty.total_session_count, 0);
        assert_eq!(empty.active_workspace, None);

        let sleeping = project_mux_live_state_with_context(&controller, None, true, false);
        assert_eq!(sleeping.summary_state, OwOAvatarState::Sleeping);

        let happy = project_mux_live_state_with_context(&controller, None, false, true);
        assert_eq!(happy.summary_state, OwOAvatarState::Happy);

        let s1 = controller.create_session(&host_id, "Alpha".to_string(), None);
        assert!(s1.is_ok());
        let s1 = match s1 {
            Ok(id) => id,
            Err(_) => return,
        };
        let s2 = controller.create_session(&host_id, "Beta".to_string(), None);
        assert!(s2.is_ok());
        let s2 = match s2 {
            Ok(id) => id,
            Err(_) => return,
        };
        let s3 = controller.create_session(&host_id, "Gamma".to_string(), None);
        assert!(s3.is_ok());
        let s3 = match s3 {
            Ok(id) => id,
            Err(_) => return,
        };

        assert!(
            controller
                .set_session_status(s1, SessionStatus::Stopped)
                .is_ok()
        );
        assert!(
            controller
                .set_session_status(s2, SessionStatus::Stopped)
                .is_ok()
        );
        assert!(
            controller
                .set_session_status(s3, SessionStatus::Stopped)
                .is_ok()
        );
        let all_stopped = project_mux_live_state(&controller);
        assert_eq!(all_stopped.summary_state, OwOAvatarState::Idle);
        assert_eq!(all_stopped.total_session_count, 3);

        assert!(
            controller
                .set_session_status(s1, SessionStatus::Running)
                .is_ok()
        );
        assert!(controller.focus_session(s1).is_ok());
        let working = project_mux_live_state(&controller);
        assert_eq!(working.summary_state, OwOAvatarState::Working);
        assert_eq!(working.active_session_count, 1);

        let thinking = project_mux_live_state_with_context(
            &controller,
            Some(ActiveRunningPhase::Thinking),
            false,
            false,
        );
        assert_eq!(thinking.summary_state, OwOAvatarState::Thinking);

        assert!(
            controller
                .set_session_status(s2, SessionStatus::NeedsAttention)
                .is_ok()
        );
        let attention = project_mux_live_state(&controller);
        assert_eq!(attention.summary_state, OwOAvatarState::Alert);
        assert_eq!(attention.active_session_count, 1);
        assert_eq!(attention.attention_count, 1);
        assert_eq!(attention.error_count, 0);

        assert!(
            controller
                .set_session_status(s3, SessionStatus::Error)
                .is_ok()
        );
        let errored = project_mux_live_state(&controller);
        assert_eq!(errored.summary_state, OwOAvatarState::Alert);
        assert_eq!(errored.active_session_count, 1);
        assert_eq!(errored.attention_count, 1);
        assert_eq!(errored.error_count, 1);
    }

    #[test]
    fn project_mux_live_state_includes_active_folder_and_caps_payload_at_4096_bytes()
    -> Result<(), crate::error::CoreError> {
        let (mut controller, host_id) = test_controller_with_host();
        let long_title = "w".repeat(10_000);
        let long_folder = "f".repeat(10_000);
        let session_id = controller.create_session(&host_id, long_title, None)?;
        let second_id = controller.create_session(&host_id, "Companion".to_string(), None)?;
        controller.group_sessions_into_folder(second_id, session_id, &long_folder)?;
        controller.focus_session(session_id)?;

        let snapshot = project_mux_live_state(&controller);
        assert!(snapshot.active_workspace.is_some());
        let json = snapshot.to_bounded_json();
        let encoded = json.to_json_string();
        assert!(
            encoded.len() <= MAX_STATE_PUBLISH_PAYLOAD_BYTES,
            "encoded payload {} bytes exceeded {MAX_STATE_PUBLISH_PAYLOAD_BYTES}",
            encoded.len()
        );
        assert!(!encoded.contains("scrollback"));
        assert!(!encoded.contains("pty"));

        let huge_multibyte = MuxLiveStateSnapshot {
            summary_state: OwOAvatarState::Working,
            active_session_count: 1,
            attention_count: 0,
            error_count: 0,
            total_session_count: 1,
            active_workspace: Some(ActiveWorkspaceMetadata {
                session_label: "🦀".repeat(2_000),
                folder_name: Some("🚀".repeat(2_000)),
                host_id: "host".repeat(1_000),
            }),
        };
        let encoded_utf8 = huge_multibyte.to_bounded_json().to_json_string();
        assert!(encoded_utf8.len() <= MAX_STATE_PUBLISH_PAYLOAD_BYTES);
        Ok(())
    }

    #[test]
    fn ecosystem_state_cache_handles_arbitrary_unknown_services_deltas_and_clear() {
        let mut cache = EcosystemStateCache::new();
        cache.apply_snapshot(vec![
            EcosystemStateEntry {
                service_id: "print".into(),
                key: MUX_STATE_TABLE_KEY.into(),
                summary_state: Some(OwOAvatarState::Working),
                display_label: Some("OwO Print".into()),
                updated_at_unix_ms: 1_000,
            },
            EcosystemStateEntry {
                service_id: "mux".into(),
                key: MUX_STATE_TABLE_KEY.into(),
                summary_state: Some(OwOAvatarState::Idle),
                display_label: Some("OwO Mux".into()),
                updated_at_unix_ms: 1_001,
            },
            EcosystemStateEntry {
                service_id: "custom-plugin".into(),
                key: "status".into(),
                summary_state: Some(OwOAvatarState::Thinking),
                display_label: None,
                updated_at_unix_ms: 1_002,
            },
        ]);

        assert_eq!(cache.service_count(), 3);
        let badges = cache.project_badges(Some("mux"));
        assert_eq!(badges.len(), 2);
        assert_eq!(badges[0].service_id, "custom-plugin");
        assert_eq!(badges[0].display_label, "Custom Plugin");
        assert_eq!(badges[0].summary_state, OwOAvatarState::Thinking);
        assert_eq!(badges[0].dot_color_hex, OWO_TOKEN_THINKING_HEX);
        assert_eq!(badges[1].service_id, "print");
        assert_eq!(badges[1].display_label, "OwO Print");
        assert_eq!(badges[1].summary_state, OwOAvatarState::Working);
        assert_eq!(badges[1].dot_color_hex, OWO_TOKEN_WORKING_HEX);

        let changed = cache.apply_delta(EcosystemStateDelta {
            service_id: "maker".into(),
            key: MUX_STATE_TABLE_KEY.into(),
            removed: false,
            summary_state: Some(OwOAvatarState::Alert),
            display_label: None,
            updated_at_unix_ms: 2_000,
        });
        assert!(changed);
        assert_eq!(cache.service_count(), 4);

        let removed = cache.apply_delta(EcosystemStateDelta {
            service_id: "print".into(),
            key: MUX_STATE_TABLE_KEY.into(),
            removed: true,
            summary_state: None,
            display_label: None,
            updated_at_unix_ms: 2_500,
        });
        assert!(removed);
        assert!(cache.service("print").is_none());

        assert!(cache.clear());
        assert!(cache.is_empty());
        assert!(!cache.clear());
    }

    #[test]
    fn summary_state_color_hex_covers_all_six_canonical_states() {
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Idle),
            OWO_TOKEN_IDLE_HEX
        );
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Thinking),
            OWO_TOKEN_THINKING_HEX
        );
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Working),
            OWO_TOKEN_WORKING_HEX
        );
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Happy),
            OWO_TOKEN_HAPPY_HEX
        );
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Alert),
            OWO_TOKEN_ALERT_HEX
        );
        assert_eq!(
            summary_state_color_hex(OwOAvatarState::Sleeping),
            OWO_TOKEN_SLEEPING_HEX
        );
        assert_eq!(
            format_service_display_label("my_drop-in.svc"),
            "My Drop In Svc"
        );
    }
}
