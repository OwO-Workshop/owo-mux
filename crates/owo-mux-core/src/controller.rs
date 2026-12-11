use std::collections::{BTreeMap, HashMap, HashSet};

use crate::agent_detect::DetectedAgentKind;
use crate::agents::is_valid_agent_id;
use crate::domain::{
    Buddy, BuddyId, BuddySpecies, ExternalAppTarget, Host, HostId, KeepAliveState, Panel, PanelId,
    PanelSlot, RightDrawerTab, Session, SessionFolder, SessionId, SessionIndicator,
    SessionShareMode, SessionStatus, SessionTelemetry, Ticket, TicketId, TicketState,
    sanitize_folder_name, validate_external_app_subtitle,
};
use crate::error::CoreError;
use crate::owo_ui::{MuxBuiltInSurface, OwOUiWebViewTarget};
use crate::settings::debug_overlay_next_deadline_ms;

/// Starting value for monotonically assigned Session and Buddy identifiers.
const INITIAL_ENTITY_ID: u64 = 1;
/// Prefix used for deterministically generated Sidebar Session folder identifiers (`folder-1`, `folder-2`, ...).
const FOLDER_ID_PREFIX: &str = "folder-";

/// Result returned when releasing an external app attachment from a Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalAppReleaseOutcome {
    /// Target Session identifier that was processed.
    pub session_id: SessionId,
    /// `true` when an external app attachment was detached or closed (`false` for an already-unadopted PTY Session).
    pub released: bool,
    /// `true` when a pure non-PTY external app Session was closed (`false` for an adopted PTY Session restored to terminal mode).
    pub closed: bool,
}

/// Direction for stepping active Session focus across the Sidebar list.
#[derive(Debug, Clone, Copy)]
enum FocusDirection {
    /// Step forward to the next Session, wrapping from last to first.
    Next,
    /// Step backward to the previous Session, wrapping from first to last.
    Previous,
}

/// Pure-Rust application state machine driving the OwO Mux 4-panel cockpit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CockpitController {
    /// Registered local and remote Hosts able to own terminal Sessions.
    hosts: Vec<Host>,
    /// Open Sessions in Sidebar display order.
    sessions: Vec<Session>,
    /// Collapsible Sidebar Session folders in display order.
    folders: Vec<SessionFolder>,
    /// Animated pixel-art Buddies paired 1-to-1 with open Sessions.
    buddies: Vec<Buddy>,
    /// Canonical dockable Panels and their current visibility flags.
    panels: Vec<Panel>,
    /// Cached Tickets tracked for linking and display in the Tickets Panel.
    tickets: Vec<Ticket>,
    /// Currently focused Session receiving keyboard input, if any Session is open.
    active_session_id: Option<SessionId>,
    /// Most recently active right-drawer tab restored when reopening the collapsed drawer via `Cmd+B`.
    last_right_drawer_tab: RightDrawerTab,
    /// Workspace Keep Alive toggle state and latest local power/display environment snapshot.
    keep_alive: KeepAliveState,
    /// When `true`, enables developer debug overlays and benchmark triggers (`false` by default for 0 Hz idle overhead).
    debug_mode: bool,
    /// Next monotonically increasing raw identifier allocated to a new Session and its Buddy.
    next_entity_raw_id: u64,
    /// Next numeric suffix considered when allocating a new deterministic `folder-<N>` identifier.
    next_folder_seq: u64,
    /// 1:1 mapping from a Browser / Product `SessionId` to its dedicated coupled Agent PTY `SessionId`.
    coupled_driver_by_session: BTreeMap<SessionId, SessionId>,
}

impl CockpitController {
    /// Initializes the cockpit with the local Host and the canonical Panel slots.
    pub fn new(local_host: Host) -> Self {
        let default_panels = vec![
            Panel {
                id: PanelId::new("sidebar"),
                slot: PanelSlot::Sidebar,
                title: "Sessions".into(),
                visible: true,
            },
            Panel {
                id: PanelId::new("buddies-sliver"),
                slot: PanelSlot::BuddiesSliver,
                title: "Buddies".into(),
                visible: true,
            },
            Panel {
                id: PanelId::new("terminal"),
                slot: PanelSlot::Terminal,
                title: "Terminal".into(),
                visible: true,
            },
            Panel {
                id: PanelId::new("tickets"),
                slot: PanelSlot::Tickets,
                title: "Tickets".into(),
                visible: true,
            },
            Panel {
                id: PanelId::new("artifact"),
                slot: PanelSlot::Artifact,
                title: "Artifact".into(),
                visible: false,
            },
            Panel {
                id: PanelId::new("transcripts"),
                slot: PanelSlot::Transcripts,
                title: "Dictation".into(),
                visible: false,
            },
        ];

        Self {
            hosts: vec![local_host],
            sessions: Vec::new(),
            folders: Vec::new(),
            buddies: Vec::new(),
            panels: default_panels,
            tickets: Vec::new(),
            active_session_id: None,
            last_right_drawer_tab: RightDrawerTab::Tickets,
            keep_alive: KeepAliveState::default(),
            debug_mode: false,
            next_entity_raw_id: INITIAL_ENTITY_ID,
            next_folder_seq: INITIAL_ENTITY_ID,
            coupled_driver_by_session: BTreeMap::new(),
        }
    }

    /// Returns all registered Hosts.
    pub fn hosts(&self) -> &[Host] {
        &self.hosts
    }

    /// Returns whether developer Debug Mode is currently active (`false` by default).
    pub const fn debug_mode(&self) -> bool {
        self.debug_mode
    }

    /// Updates developer Debug Mode, returning `true` when the flag changed and `false` when unchanged.
    pub fn set_debug_mode(&mut self, enabled: bool) -> bool {
        if self.debug_mode == enabled {
            return false;
        }
        self.debug_mode = enabled;
        true
    }

    /// Returns the next monotonic millisecond deadline for debug-only sampling, or `None` (0 Hz) whenever Debug Mode is off.
    pub const fn debug_timer_deadline_ms(&self, now_ms: u64, interval_ms: u64) -> Option<u64> {
        debug_overlay_next_deadline_ms(self.debug_mode, interval_ms, now_ms)
    }

    /// Registers an additional Host (such as a configured remote SSH Host like `devbox`).
    pub fn register_host(&mut self, host: Host) -> Result<(), CoreError> {
        if self.hosts.iter().any(|existing| existing.id == host.id) {
            return Err(CoreError::backend(
                "register host",
                format!("host already registered: {}", host.id),
            ));
        }
        self.hosts.push(host);
        Ok(())
    }

    /// Unregisters a non-local remote SSH Host when no tracked Sessions remain on it.
    pub fn unregister_host(&mut self, host_id: &HostId) -> Result<Host, CoreError> {
        let position = self
            .hosts
            .iter()
            .position(|existing| &existing.id == host_id)
            .ok_or_else(|| CoreError::UnknownHost(host_id.clone()))?;
        if !matches!(
            self.hosts[position].kind,
            crate::domain::HostKind::RemoteSsh { .. }
        ) {
            return Err(CoreError::backend(
                "unregister host",
                format!("cannot remove local host: {host_id}"),
            ));
        }
        if self
            .sessions
            .iter()
            .any(|session| &session.host_id == host_id)
        {
            return Err(CoreError::backend(
                "unregister host",
                format!("cannot remove host with active sessions: {host_id}"),
            ));
        }
        Ok(self.hosts.remove(position))
    }

    /// Returns all tracked Sessions in display order.
    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    /// Returns the currently focused Session identifier, if any.
    pub fn active_session_id(&self) -> Option<SessionId> {
        self.active_session_id
    }

    /// Looks up a Session by identifier.
    pub fn session(&self, session_id: SessionId) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|session| session.id == session_id)
    }

    /// Returns all Sidebar Session folders in display order.
    pub fn folders(&self) -> &[SessionFolder] {
        &self.folders
    }

    /// Looks up a Sidebar Session folder by identifier.
    pub fn folder(&self, folder_id: &str) -> Option<&SessionFolder> {
        self.folders.iter().find(|folder| folder.id == folder_id)
    }

    /// Restores persisted Sidebar folders on startup, deduplicating IDs, advancing the ID counter past persisted suffixes, and clearing any dangling Session folder references.
    pub fn restore_folders(&mut self, folders: Vec<SessionFolder>) {
        let mut seen_ids = HashSet::new();
        let mut restored = Vec::with_capacity(folders.len());
        let mut max_seq = 0u64;
        for folder in folders {
            let trimmed_id = folder.id.trim();
            if trimmed_id.is_empty() || !seen_ids.insert(trimmed_id.to_string()) {
                continue;
            }
            let Ok(name) = normalize_folder_name(&folder.name) else {
                seen_ids.remove(trimmed_id);
                continue;
            };
            if let Some(seq) = parse_folder_id_seq(trimmed_id) {
                max_seq = max_seq.max(seq);
            }
            restored.push(SessionFolder {
                id: trimmed_id.to_string(),
                name,
                collapsed: folder.collapsed,
            });
        }
        self.folders = restored;
        self.next_folder_seq = max_seq
            .checked_add(1)
            .unwrap_or(max_seq)
            .max(INITIAL_ENTITY_ID);
        for session in &mut self.sessions {
            if let Some(folder_id) = session.folder_id.as_deref()
                && !seen_ids.contains(folder_id)
            {
                session.folder_id = None;
            }
        }
    }

    /// Creates a new expanded Sidebar folder with a validated name and deterministic collision-free identifier.
    pub fn create_folder(&mut self, name: impl Into<String>) -> Result<SessionFolder, CoreError> {
        let normalized_name = normalize_folder_name(&name.into())?;
        let mut candidate_seq = self.next_folder_seq;
        let folder_id = loop {
            let candidate_id = format!("{FOLDER_ID_PREFIX}{candidate_seq}");
            let next_seq = candidate_seq
                .checked_add(1)
                .ok_or(CoreError::ArithmeticOverflow)?;
            if self
                .folders
                .iter()
                .all(|existing| existing.id != candidate_id)
            {
                self.next_folder_seq = next_seq;
                break candidate_id;
            }
            candidate_seq = next_seq;
        };
        let folder = SessionFolder {
            id: folder_id,
            name: normalized_name,
            collapsed: false,
        };
        self.folders.push(folder.clone());
        Ok(folder)
    }

    /// Renames an existing Sidebar folder after trimming and validating a non-empty bounded name.
    pub fn rename_folder(
        &mut self,
        folder_id: &str,
        new_name: impl Into<String>,
    ) -> Result<(), CoreError> {
        let normalized_name = normalize_folder_name(&new_name.into())?;
        let folder = self
            .folders
            .iter_mut()
            .find(|candidate| candidate.id == folder_id)
            .ok_or_else(|| CoreError::UnknownFolder(folder_id.to_string()))?;
        folder.name = normalized_name;
        Ok(())
    }

    /// Explicitly sets a folder's collapsed state, returning `Ok(true)` when the state changed.
    pub fn set_folder_collapsed(
        &mut self,
        folder_id: &str,
        collapsed: bool,
    ) -> Result<bool, CoreError> {
        let folder = self
            .folders
            .iter_mut()
            .find(|candidate| candidate.id == folder_id)
            .ok_or_else(|| CoreError::UnknownFolder(folder_id.to_string()))?;
        if folder.collapsed == collapsed {
            return Ok(false);
        }
        folder.collapsed = collapsed;
        Ok(true)
    }

    /// Toggles a folder's collapsed state and returns the new `collapsed` boolean.
    pub fn toggle_folder_collapsed(&mut self, folder_id: &str) -> Result<bool, CoreError> {
        let folder = self
            .folders
            .iter_mut()
            .find(|candidate| candidate.id == folder_id)
            .ok_or_else(|| CoreError::UnknownFolder(folder_id.to_string()))?;
        folder.collapsed = !folder.collapsed;
        Ok(folder.collapsed)
    }

    /// Assigns `session_id` to an existing folder (`Some(folder_id)`) or moves it back to root (`None`), returning `Ok(true)` when membership changed.
    pub fn set_session_folder(
        &mut self,
        session_id: SessionId,
        folder_id: Option<&str>,
    ) -> Result<bool, CoreError> {
        let session_index = self
            .sessions
            .iter()
            .position(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if let Some(target_folder_id) = folder_id
            && !self
                .folders
                .iter()
                .any(|folder| folder.id == target_folder_id)
        {
            return Err(CoreError::UnknownFolder(target_folder_id.to_string()));
        }
        let previous_folder_id = self.sessions[session_index].folder_id.clone();
        let next_folder_id = folder_id.map(ToString::to_string);
        if previous_folder_id == next_folder_id {
            return Ok(false);
        }
        self.sessions[session_index].folder_id = next_folder_id;
        if previous_folder_id.is_some() {
            self.prune_empty_folders();
        }
        Ok(true)
    }

    /// Groups `target_id` and `dragged_id` into a newly created expanded folder in `[target_id, dragged_id]` order.
    pub fn group_sessions_into_folder(
        &mut self,
        dragged_id: SessionId,
        target_id: SessionId,
        default_name: impl Into<String>,
    ) -> Result<SessionFolder, CoreError> {
        if dragged_id == target_id {
            return Err(CoreError::CannotGroupSameSession(dragged_id));
        }
        let dragged_index = self
            .sessions
            .iter()
            .position(|session| session.id == dragged_id)
            .ok_or(CoreError::UnknownSession(dragged_id))?;
        let target_index = self
            .sessions
            .iter()
            .position(|session| session.id == target_id)
            .ok_or(CoreError::UnknownSession(target_id))?;
        let normalized_name = normalize_folder_name(&default_name.into())?;
        let folder = self.create_folder(normalized_name)?;

        let left_old_folder = self.sessions[target_index].folder_id.is_some()
            || self.sessions[dragged_index].folder_id.is_some();
        self.sessions[target_index].folder_id = Some(folder.id.clone());
        self.sessions[dragged_index].folder_id = Some(folder.id.clone());

        let desired_index = if dragged_index < target_index {
            target_index
        } else {
            target_index.saturating_add(1)
        };
        let _ = self.reorder_session(dragged_id, desired_index)?;
        if left_old_folder {
            self.prune_empty_folders();
        }
        Ok(folder)
    }

    /// Removes any Sidebar folder that has no Sessions assigned to it, returning the number of folders removed.
    pub fn prune_empty_folders(&mut self) -> usize {
        let before = self.folders.len();
        self.folders.retain(|folder| {
            self.sessions
                .iter()
                .any(|session| session.folder_id.as_deref() == Some(folder.id.as_str()))
        });
        before.saturating_sub(self.folders.len())
    }

    /// Removes `folder_id` and moves all its member Sessions back to root without closing any Session, returning the count of ungrouped Sessions.
    pub fn delete_folder(&mut self, folder_id: &str) -> Result<usize, CoreError> {
        let position = self
            .folders
            .iter()
            .position(|folder| folder.id == folder_id)
            .ok_or_else(|| CoreError::UnknownFolder(folder_id.to_string()))?;
        self.folders.remove(position);
        let mut ungrouped_count = 0usize;
        for session in &mut self.sessions {
            if session.folder_id.as_deref() == Some(folder_id) {
                session.folder_id = None;
                ungrouped_count = ungrouped_count.saturating_add(1);
            }
        }
        Ok(ungrouped_count)
    }

    /// Moves `folder_id` to `target_index` (clamped to the last valid folder slot) in Sidebar display order.
    ///
    /// Returns `Ok(true)` when the display order changed, `Ok(false)` on a no-op, or `Err(CoreError::UnknownFolder)` if `folder_id` is absent.
    pub fn reorder_folder(
        &mut self,
        folder_id: &str,
        target_index: usize,
    ) -> Result<bool, CoreError> {
        let current_index = self
            .folders
            .iter()
            .position(|folder| folder.id == folder_id)
            .ok_or_else(|| CoreError::UnknownFolder(folder_id.to_string()))?;
        let clamped_target = target_index.min(self.folders.len().saturating_sub(1));
        if current_index == clamped_target {
            return Ok(false);
        }
        let folder = self.folders.remove(current_index);
        self.folders.insert(clamped_target, folder);
        Ok(true)
    }

    /// Returns all Buddies paired with active Sessions.
    pub fn buddies(&self) -> &[Buddy] {
        &self.buddies
    }

    /// Looks up the Buddy assigned to a Session.
    pub fn buddy_for_session(&self, session_id: SessionId) -> Option<&Buddy> {
        self.buddies
            .iter()
            .find(|buddy| buddy.session_id == session_id)
    }

    /// Returns all registered modular Panels in display order.
    pub fn panels(&self) -> &[Panel] {
        &self.panels
    }

    /// Returns whether the given Panel slot is currently visible.
    pub fn is_panel_visible(&self, slot: PanelSlot) -> bool {
        self.panels
            .iter()
            .find(|panel| panel.slot == slot)
            .is_some_and(|panel| panel.visible)
    }

    /// Returns the currently visible tab inside the unified right drawer, or `None` when collapsed.
    pub fn active_right_drawer_tab(&self) -> Option<RightDrawerTab> {
        if self.is_panel_visible(PanelSlot::Transcripts) {
            Some(RightDrawerTab::Transcripts)
        } else if self.is_panel_visible(PanelSlot::Artifact) {
            Some(RightDrawerTab::Artifact)
        } else if self.is_panel_visible(PanelSlot::Tickets) {
            Some(RightDrawerTab::Tickets)
        } else {
            None
        }
    }

    /// Returns the most recently active right-drawer tab so `Cmd+B` reopens it after collapse.
    pub const fn last_right_drawer_tab(&self) -> RightDrawerTab {
        self.last_right_drawer_tab
    }

    /// Returns the current Keep Alive state.
    pub fn keep_alive(&self) -> &KeepAliveState {
        &self.keep_alive
    }

    /// Returns all currently tracked Tickets.
    pub fn tickets(&self) -> &[Ticket] {
        &self.tickets
    }

    /// Replaces tracked Tickets while preserving active Session <-> Ticket bindings.
    pub fn sync_tickets(&mut self, mut tickets: Vec<Ticket>) {
        let linked = self.linked_sessions_by_ticket();
        for ticket in &mut tickets {
            if let Some(&session_id) = linked.get(&ticket.id) {
                ticket.linked_session_id = Some(session_id);
                ticket.state = TicketState::Active;
            }
        }
        self.tickets = tickets;
    }

    /// Returns a map from linked `TicketId` to its active `SessionId`.
    pub fn linked_sessions_by_ticket(&self) -> HashMap<TicketId, SessionId> {
        self.sessions
            .iter()
            .filter_map(|session| {
                session
                    .linked_ticket_id
                    .as_ref()
                    .map(|ticket_id| (ticket_id.clone(), session.id))
            })
            .collect()
    }

    /// Binds a live Session, a Ticket, and the Session's Buddy note atomically.
    pub fn link_session_to_ticket(
        &mut self,
        session_id: SessionId,
        ticket_id: TicketId,
        buddy_note: Option<String>,
    ) -> Result<(), CoreError> {
        // Validate Session existence before mutating any state (PROG-064).
        let session_index = self
            .sessions
            .iter()
            .position(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        let mut detached_sessions = Vec::new();
        for session in &mut self.sessions {
            if session.linked_ticket_id.as_ref() == Some(&ticket_id) && session.id != session_id {
                session.linked_ticket_id = None;
                detached_sessions.push(session.id);
            }
        }
        self.sessions[session_index].linked_ticket_id = Some(ticket_id.clone());

        for buddy in &mut self.buddies {
            if detached_sessions.contains(&buddy.session_id) {
                buddy.note = None;
            } else if buddy.session_id == session_id {
                buddy.note = buddy_note.clone();
            }
        }

        for ticket in &mut self.tickets {
            if ticket.linked_session_id == Some(session_id) && ticket.id != ticket_id {
                ticket.linked_session_id = None;
                if ticket.state == TicketState::Active {
                    ticket.state = TicketState::Frontier;
                }
            }
            if ticket.id == ticket_id {
                ticket.linked_session_id = Some(session_id);
                ticket.state = TicketState::Active;
            }
        }

        Ok(())
    }

    /// Focuses the active Session linked to `ticket_id`, or returns `CoreError::UnknownTicket`.
    pub fn focus_ticket_session(&mut self, ticket_id: &TicketId) -> Result<SessionId, CoreError> {
        let session_id = self
            .sessions
            .iter()
            .find(|session| session.linked_ticket_id.as_ref() == Some(ticket_id))
            .map(|session| session.id)
            .ok_or_else(|| CoreError::UnknownTicket(ticket_id.clone()))?;
        self.focus_session(session_id)?;
        Ok(session_id)
    }

    /// Creates a new Session on a registered Host, pairs a Buddy, and focuses the Session.
    pub fn create_session(
        &mut self,
        host_id: &HostId,
        title: String,
        working_directory: Option<String>,
    ) -> Result<SessionId, CoreError> {
        // Validate every precondition before mutating state (PROG-064).
        if !self.hosts.iter().any(|host| &host.id == host_id) {
            return Err(CoreError::UnknownHost(host_id.clone()));
        }
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            return Err(CoreError::EmptySessionTitle);
        }
        let current_raw_id = self.next_entity_raw_id;
        let next_raw_id = current_raw_id
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let sequence_index = usize::try_from(current_raw_id - INITIAL_ENTITY_ID)
            .map_err(|_| CoreError::ArithmeticOverflow)?;

        let session_id = SessionId::new(current_raw_id);
        let buddy_id = BuddyId::new(current_raw_id);
        let species = BuddySpecies::from_sequence(sequence_index);

        self.next_entity_raw_id = next_raw_id;
        self.sessions.push(Session {
            id: session_id,
            title: trimmed_title.to_string(),
            host_id: host_id.clone(),
            working_directory,
            status: SessionStatus::Running,
            indicator: SessionIndicator::None,
            share_mode: SessionShareMode::None,
            error_message: None,
            buddy_id,
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        });
        self.buddies.push(Buddy {
            id: buddy_id,
            session_id,
            species,
            note: None,
        });
        self.active_session_id = Some(session_id);

        Ok(session_id)
    }

    /// Focuses the webview Session already showing `target`, or creates and focuses a new one on
    /// `host_id`; returns the Session and whether it was created. No PTY is spawned.
    pub fn open_webview_session(
        &mut self,
        host_id: &HostId,
        target: OwOUiWebViewTarget,
    ) -> Result<(SessionId, bool), CoreError> {
        if let Some(existing) = self
            .sessions
            .iter()
            .find(|session| session.webview.as_ref() == Some(&target))
            .map(|session| session.id)
        {
            self.focus_session(existing)?;
            return Ok((existing, false));
        }
        let session_id = self.create_session(host_id, target.title(), None)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.webview = Some(target);
        Ok((session_id, true))
    }

    /// Focuses the built-in `owo-mux://` webview Session already showing `surface`, or creates and
    /// focuses a new one on `host_id`; returns the Session and whether it was created. No PTY is spawned.
    pub fn open_built_in_webview_session(
        &mut self,
        host_id: &HostId,
        surface: MuxBuiltInSurface,
    ) -> Result<(SessionId, bool), CoreError> {
        if let Some(existing) = self
            .sessions
            .iter()
            .find(|session| session.built_in_webview == Some(surface))
            .map(|session| session.id)
        {
            self.focus_session(existing)?;
            return Ok((existing, false));
        }
        let session_id = self.create_session(host_id, surface.title().to_string(), None)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.built_in_webview = Some(surface);
        Ok((session_id, true))
    }

    /// Registers or idempotently updates a generic external desktop app or headless `owo ui` surface Session on `host_id`.
    ///
    /// Upsert matching checks `(pid, window_key)` (when `pid` is `Some`), else `(bundle_id, window_key)`
    /// (when `bundle_id` is `Some`), else `(app_name, window_key)` (when `app_name` is `Some`), else
    /// `(surface, title)` (when `surface` is `Some`). Optional `folder` matches an existing folder by ID
    /// or case-insensitive name, creating a new folder if none matches. Preserves existing active focus
    /// when another Session is already active so background registration never steals keyboard focus.
    pub fn register_external_app_session(
        &mut self,
        host_id: &HostId,
        title: String,
        target: ExternalAppTarget,
        folder: Option<&str>,
    ) -> Result<SessionId, CoreError> {
        if !self.hosts.iter().any(|host| &host.id == host_id) {
            return Err(CoreError::UnknownHost(host_id.clone()));
        }
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            return Err(CoreError::EmptySessionTitle);
        }
        if trimmed_title.chars().any(char::is_control) {
            return Err(CoreError::InvalidConfig {
                key: "title".into(),
                message: "session title cannot contain control characters".into(),
            });
        }
        let validated_target = target.validated()?;
        let normalized_folder = match folder {
            Some(raw) => Some(normalize_folder_name(raw)?),
            None => None,
        };

        let matched_index =
            self.find_matching_external_app_session(&validated_target, trimmed_title);
        let resolved_folder_id = match normalized_folder {
            Some(folder_name_or_id) => Some(self.resolve_or_create_folder_id(&folder_name_or_id)?),
            None => None,
        };

        if let Some(index) = matched_index {
            let session = &mut self.sessions[index];
            if !session.user_named {
                session.title = trimmed_title.to_string();
            }
            if let Some(ref mut existing) = session.external_app {
                if validated_target.pid.is_some() {
                    existing.pid = validated_target.pid;
                }
                if validated_target.bundle_id.is_some() {
                    existing.bundle_id = validated_target.bundle_id;
                }
                if validated_target.app_name.is_some() {
                    existing.app_name = validated_target.app_name;
                }
                if validated_target.surface.is_some() {
                    existing.surface = validated_target.surface;
                }
                if validated_target.subtitle.is_some() {
                    existing.subtitle = validated_target.subtitle;
                }
            } else {
                session.external_app = Some(validated_target);
            }
            if let Some(folder_id) = resolved_folder_id {
                session.folder_id = Some(folder_id);
            }
            return Ok(session.id);
        }

        let current_raw_id = self.next_entity_raw_id;
        let next_raw_id = current_raw_id
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let sequence_index = usize::try_from(current_raw_id - INITIAL_ENTITY_ID)
            .map_err(|_| CoreError::ArithmeticOverflow)?;

        let session_id = SessionId::new(current_raw_id);
        let buddy_id = BuddyId::new(current_raw_id);
        let species = BuddySpecies::from_sequence(sequence_index);

        self.next_entity_raw_id = next_raw_id;
        self.sessions.push(Session {
            id: session_id,
            title: trimmed_title.to_string(),
            host_id: host_id.clone(),
            working_directory: None,
            status: SessionStatus::Running,
            indicator: SessionIndicator::None,
            share_mode: SessionShareMode::None,
            error_message: None,
            buddy_id,
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: resolved_folder_id,
            external_app: Some(validated_target),
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        });
        self.buddies.push(Buddy {
            id: buddy_id,
            session_id,
            species,
            note: None,
        });
        if self.active_session_id.is_none() {
            self.active_session_id = Some(session_id);
        }

        Ok(session_id)
    }

    /// Adopts an existing Session in-place as a docked External App Session without creating a new row.
    ///
    /// Preserves `target_id`'s Sidebar index, `BuddyId`, and existing folder (updating `folder_id`
    /// only when `folder` is explicitly provided), saves the original terminal title into
    /// `adopted_prior_title` on first adoption of a PTY Session, sets `status = Running` and
    /// `unread_attention = false`, and focuses `target_id` cleanly.
    pub fn adopt_external_app_session(
        &mut self,
        target_id: SessionId,
        title: String,
        target: ExternalAppTarget,
        folder: Option<&str>,
    ) -> Result<SessionId, CoreError> {
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            return Err(CoreError::EmptySessionTitle);
        }
        if trimmed_title.chars().any(char::is_control) {
            return Err(CoreError::InvalidConfig {
                key: "title".into(),
                message: "session title cannot contain control characters".into(),
            });
        }
        let validated_target = target.validated()?;
        let normalized_folder = match folder {
            Some(raw) => Some(normalize_folder_name(raw)?),
            None => None,
        };
        let index = self
            .sessions
            .iter()
            .position(|candidate| candidate.id == target_id)
            .ok_or(CoreError::UnknownSession(target_id))?;
        let resolved_folder_id = match normalized_folder {
            Some(folder_name_or_id) => Some(self.resolve_or_create_folder_id(&folder_name_or_id)?),
            None => None,
        };

        let session = &mut self.sessions[index];
        if session.external_app.is_none() && session.adopted_prior_title.is_none() {
            session.adopted_prior_title = Some(session.title.clone());
        }
        if !session.user_named {
            session.title = trimmed_title.to_string();
        }
        session.external_app = Some(validated_target);
        session.status = SessionStatus::Running;
        session.unread_attention = false;
        if let Some(folder_id) = resolved_folder_id {
            session.folder_id = Some(folder_id);
        }
        self.focus_session_at_index(index);
        Ok(target_id)
    }

    /// Detaches an adopted external app from a PTY Session (restoring `adopted_prior_title` and
    /// `SessionStatus::Running`), closes a pure non-PTY external app Session cleanly, or returns an
    /// idempotent no-op for an unadopted PTY Session.
    pub fn release_external_app_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<ExternalAppReleaseOutcome, CoreError> {
        let index = self
            .sessions
            .iter()
            .position(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        if self.sessions[index].is_adopted_external_app() {
            let session = &mut self.sessions[index];
            session.external_app = None;
            if let Some(prior_title) = session.adopted_prior_title.take() {
                session.title = prior_title;
            }
            session.status = SessionStatus::Running;
            session.unread_attention = false;
            return Ok(ExternalAppReleaseOutcome {
                session_id,
                released: true,
                closed: false,
            });
        }

        if self.sessions[index].is_external_app() {
            self.close_session(session_id)?;
            return Ok(ExternalAppReleaseOutcome {
                session_id,
                released: true,
                closed: true,
            });
        }

        Ok(ExternalAppReleaseOutcome {
            session_id,
            released: false,
            closed: false,
        })
    }

    /// Updates a Session's optional custom Sidebar subtitle (stored on `external_app.subtitle` for
    /// external app Sessions, or `buddy.note` for standard Sessions).
    pub fn set_session_subtitle(
        &mut self,
        session_id: SessionId,
        raw_subtitle: Option<&str>,
    ) -> Result<(), CoreError> {
        let normalized = match raw_subtitle {
            Some(raw) => validate_external_app_subtitle(raw)?,
            None => None,
        };
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if let Some(ref mut external_app) = session.external_app {
            external_app.subtitle = normalized;
        } else if let Some(buddy) = self
            .buddies
            .iter_mut()
            .find(|candidate| candidate.session_id == session_id)
        {
            buddy.note = normalized;
        }
        Ok(())
    }

    /// Finds an existing external app Session matching `(pid, window_key)` (if `pid` is `Some`),
    /// else `(bundle_id, window_key)` (if `bundle_id` is `Some`), else `(app_name, window_key)`
    /// (if `app_name` is `Some`), else `(surface, title)` (if `surface` is `Some`).
    fn find_matching_external_app_session(
        &self,
        target: &ExternalAppTarget,
        title: &str,
    ) -> Option<usize> {
        if let Some(pid) = target.pid
            && let Some(idx) = self.sessions.iter().position(|session| {
                session.external_app.as_ref().is_some_and(|existing| {
                    existing.pid == Some(pid) && existing.window_key == target.window_key
                })
            })
        {
            return Some(idx);
        }
        if let Some(bundle_id) = target.bundle_id.as_deref()
            && let Some(idx) = self.sessions.iter().position(|session| {
                session.external_app.as_ref().is_some_and(|existing| {
                    existing.window_key == target.window_key
                        && existing
                            .bundle_id
                            .as_deref()
                            .is_some_and(|existing_id| existing_id.eq_ignore_ascii_case(bundle_id))
                })
            })
        {
            return Some(idx);
        }
        if let Some(app_name) = target.app_name.as_deref()
            && let Some(idx) = self.sessions.iter().position(|session| {
                session.external_app.as_ref().is_some_and(|existing| {
                    existing.window_key == target.window_key
                        && existing.app_name.as_deref().is_some_and(|existing_name| {
                            existing_name.eq_ignore_ascii_case(app_name)
                        })
                })
            })
        {
            return Some(idx);
        }
        if let Some(surface) = target.surface.as_ref()
            && let Some(idx) = self.sessions.iter().position(|session| {
                session.title.eq_ignore_ascii_case(title)
                    && session.external_app.as_ref().is_some_and(|existing| {
                        existing.surface.as_ref() == Some(surface)
                            && existing.window_key == target.window_key
                    })
            })
        {
            return Some(idx);
        }
        None
    }

    /// Resolves an existing folder ID by exact ID or case-insensitive name, or creates a new folder.
    fn resolve_or_create_folder_id(&mut self, name_or_id: &str) -> Result<String, CoreError> {
        if let Some(existing) = self
            .folders
            .iter()
            .find(|folder| folder.id == name_or_id || folder.name.eq_ignore_ascii_case(name_or_id))
        {
            return Ok(existing.id.clone());
        }
        let created = self.create_folder(name_or_id)?;
        Ok(created.id)
    }

    /// Undoes the most recently created Session if its backend failed to spawn, restoring prior focus and ID counter.
    pub(crate) fn rollback_created_session(
        &mut self,
        session_id: SessionId,
        previous_active_session_id: Option<SessionId>,
    ) {
        self.sessions.retain(|session| session.id != session_id);
        self.buddies.retain(|buddy| buddy.session_id != session_id);
        if self.next_entity_raw_id == session_id.raw().saturating_add(1) {
            // Rewind the ID counter when rolling back the latest allocation so Buddy rotation stays contiguous.
            self.next_entity_raw_id = session_id.raw();
        }
        self.active_session_id = previous_active_session_id;
    }

    /// Removes a Session and its Buddy, shifting active focus to an adjacent Session when needed.
    pub fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let position = self
            .sessions
            .iter()
            .position(|session| session.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        self.sessions.remove(position);
        self.buddies.retain(|buddy| buddy.session_id != session_id);
        self.coupled_driver_by_session.remove(&session_id);
        self.coupled_driver_by_session
            .retain(|_, driver_id| *driver_id != session_id);
        for ticket in &mut self.tickets {
            if ticket.linked_session_id == Some(session_id) {
                ticket.linked_session_id = None;
                if ticket.state == TicketState::Active {
                    ticket.state = TicketState::Frontier;
                }
            }
        }

        if self.active_session_id == Some(session_id) {
            self.active_session_id = self.sessions[position..]
                .iter()
                .find(|session| !session.is_helper)
                .or_else(|| {
                    self.sessions[..position]
                        .iter()
                        .rev()
                        .find(|session| !session.is_helper)
                })
                .map(|session| session.id);
        }

        self.prune_empty_folders();

        Ok(())
    }

    /// Moves `session_id` to `target_index` (clamped to the last valid slot) while preserving active focus and 1-to-1 Buddy alignment.
    ///
    /// Returns `Ok(true)` when the display order changed, `Ok(false)` on a no-op, or `Err(CoreError::UnknownSession)` if `session_id` is absent.
    pub fn reorder_session(
        &mut self,
        session_id: SessionId,
        target_index: usize,
    ) -> Result<bool, CoreError> {
        let current_index = self
            .sessions
            .iter()
            .position(|session| session.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        let clamped_target = target_index.min(self.sessions.len() - 1);
        if current_index == clamped_target {
            return Ok(false);
        }

        let session = self.sessions.remove(current_index);
        self.sessions.insert(clamped_target, session);

        if let Some(buddy_index) = self
            .buddies
            .iter()
            .position(|buddy| buddy.session_id == session_id)
        {
            let buddy = self.buddies.remove(buddy_index);
            let buddy_target = clamped_target.min(self.buddies.len());
            self.buddies.insert(buddy_target, buddy);
        }

        Ok(true)
    }

    /// Focuses the given Session and clears its unread attention flag.
    pub fn focus_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let index = self
            .sessions
            .iter()
            .position(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        self.focus_session_at_index(index);
        Ok(())
    }

    /// Focuses a Session by 1-based position (`Cmd+1..9`).
    pub fn focus_session_by_number(
        &mut self,
        one_based_index: usize,
    ) -> Result<SessionId, CoreError> {
        let count = self.sessions.len();
        if one_based_index == 0 || one_based_index > count {
            return Err(CoreError::SessionIndexOutOfRange {
                index: one_based_index,
                count,
            });
        }
        let index = one_based_index - 1;
        let target_id = self.sessions[index].id;
        self.focus_session_at_index(index);
        Ok(target_id)
    }

    /// Advances focus to the next Session, wrapping to the first (`Cmd+Down` / `Cmd+Option+Down`).
    pub fn focus_next_session(&mut self) -> Option<SessionId> {
        self.step_session_focus(FocusDirection::Next)
    }

    /// Moves focus to the previous Session, wrapping to the last (`Cmd+Up` / `Cmd+Option+Up`).
    pub fn focus_previous_session(&mut self) -> Option<SessionId> {
        self.step_session_focus(FocusDirection::Previous)
    }

    /// Cycles focus to the next Session in `NeedsAttention` status (`Cmd+Shift+U`).
    pub fn focus_next_attention_session(&mut self) -> Option<SessionId> {
        let count = self.sessions.len();
        if count == 0 {
            return None;
        }
        let start_index = self
            .active_session_id
            .and_then(|active_id| self.sessions.iter().position(|s| s.id == active_id))
            .map_or(0, |index| (index + 1) % count);

        let target_index = (0..count)
            .map(|offset| {
                let remaining = count - start_index;
                if offset < remaining {
                    start_index + offset
                } else {
                    offset - remaining
                }
            })
            .find(|&index| self.sessions[index].status == SessionStatus::NeedsAttention)?;

        let target_id = self.sessions[target_index].id;
        self.focus_session_at_index(target_index);
        Some(target_id)
    }

    /// Updates a Session's live status and marks unread attention for background Sessions.
    pub fn set_session_status(
        &mut self,
        session_id: SessionId,
        status: SessionStatus,
    ) -> Result<(), CoreError> {
        let is_active = self.active_session_id == Some(session_id);
        self.set_session_status_with_focus(session_id, status, is_active)
    }

    /// Updates a Session's live status using explicit effective-focus state (including window blur).
    pub fn set_session_status_with_focus(
        &mut self,
        session_id: SessionId,
        status: SessionStatus,
        is_effectively_focused: bool,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        session.status = status;
        if status != SessionStatus::Error {
            session.error_message = None;
        }
        session.unread_attention =
            status == SessionStatus::NeedsAttention && !is_effectively_focused;
        Ok(())
    }

    /// Updates a Session's generic Sidebar corner indicator (`None` or `Recording`).
    pub fn set_session_indicator(
        &mut self,
        session_id: SessionId,
        indicator: SessionIndicator,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.indicator = indicator;
        Ok(())
    }

    /// Updates a Session's active external PTY share mode (`None`, `Watch`, or `Drive`), returning `true` when it changed.
    pub fn set_session_share_mode(
        &mut self,
        session_id: SessionId,
        share_mode: SessionShareMode,
    ) -> Result<bool, CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if session.share_mode == share_mode {
            return Ok(false);
        }
        session.share_mode = share_mode;
        Ok(true)
    }

    /// Records or clears the retained error message for `session_id`.
    pub fn set_session_error_message(
        &mut self,
        session_id: SessionId,
        message: Option<String>,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.error_message = message.and_then(|msg| {
            let trimmed = msg.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        Ok(())
    }

    /// Renames a Session explicitly via a user-initiated action.
    pub fn set_session_title(
        &mut self,
        session_id: SessionId,
        title: String,
    ) -> Result<(), CoreError> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(CoreError::EmptySessionTitle);
        }
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.title = trimmed.to_string();
        session.user_named = true;
        if session.adopted_prior_title.is_some() {
            // Release and persistence restore this title, so the user's rename must land here too.
            session.adopted_prior_title = Some(trimmed.to_string());
        }
        Ok(())
    }

    /// Marks whether the user named this Session (restored from `sessions.json` or pinned at creation).
    pub fn set_session_user_named(
        &mut self,
        session_id: SessionId,
        user_named: bool,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.user_named = user_named;
        Ok(())
    }

    /// Updates a Session's tracked working directory (for example from OSC 7).
    pub fn set_session_working_directory(
        &mut self,
        session_id: SessionId,
        working_directory: String,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.working_directory = Some(working_directory);
        Ok(())
    }

    /// Updates a Session's live context % and active subagent count telemetry.
    pub fn set_session_telemetry(
        &mut self,
        session_id: SessionId,
        telemetry: SessionTelemetry,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.telemetry = telemetry;
        Ok(())
    }

    /// Updates a Session's live auto-detected coding agent.
    pub fn set_session_detected_agent(
        &mut self,
        session_id: SessionId,
        detected_agent: DetectedAgentKind,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.detected_agent = detected_agent;
        Ok(())
    }

    /// Updates a Session's discovered coding agent session/conversation ID, returning `true` when it changed.
    pub fn set_session_agent_session_id(
        &mut self,
        session_id: SessionId,
        agent_session_id: Option<String>,
    ) -> Result<bool, CoreError> {
        let normalized = agent_session_id
            .map(|raw| raw.trim().to_string())
            .filter(|s| !s.is_empty());
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if session.agent_session_id == normalized {
            return Ok(false);
        }
        session.agent_session_id = normalized;
        Ok(true)
    }

    /// Associates a validated `[agents.<id>]` profile identifier with `session_id`, or clears it when `None`.
    pub fn set_session_agent_profile(
        &mut self,
        session_id: SessionId,
        agent_profile: Option<String>,
    ) -> Result<(), CoreError> {
        let normalized = match agent_profile {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if !is_valid_agent_id(trimmed) {
                    return Err(CoreError::InvalidConfig {
                        key: "agent_profile".into(),
                        message: format!("invalid agent profile identifier `{raw}`"),
                    });
                }
                Some(trimmed.to_string())
            }
        };
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.agent_profile = normalized;
        Ok(())
    }

    /// Marks or clears `session_id` as the dedicated OwO Helper session.
    pub fn set_session_helper(
        &mut self,
        session_id: SessionId,
        is_helper: bool,
    ) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.is_helper = is_helper;
        Ok(())
    }

    /// Marks `session_id`'s underlying PTY process as exited, returning `Ok(true)` if the flag changed.
    pub fn mark_session_pty_exited(&mut self, session_id: SessionId) -> Result<bool, CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        if session.pty_exited {
            return Ok(false);
        }
        session.pty_exited = true;
        Ok(true)
    }

    /// Clears the Center Stage active Session selection (`active_session_id = None`).
    pub fn clear_active_session(&mut self) {
        self.active_session_id = None;
    }

    /// Binds `driver_session_id` as the dedicated 1:1 coupled Agent PTY for `parent_session_id`,
    /// marking the driver as a hidden `is_helper` Session and returning any previously bound driver.
    pub fn bind_coupled_driver(
        &mut self,
        parent_session_id: SessionId,
        driver_session_id: SessionId,
    ) -> Result<Option<SessionId>, CoreError> {
        if self.session(parent_session_id).is_none() {
            return Err(CoreError::UnknownSession(parent_session_id));
        }
        if self.session(driver_session_id).is_none() {
            return Err(CoreError::UnknownSession(driver_session_id));
        }
        self.set_session_helper(driver_session_id, true)?;
        let previous = self
            .coupled_driver_by_session
            .insert(parent_session_id, driver_session_id);
        Ok(previous.filter(|prev| *prev != driver_session_id))
    }

    /// Removes and returns the coupled Agent PTY `SessionId` paired with `parent_session_id`, if any.
    pub fn unbind_coupled_driver(&mut self, parent_session_id: SessionId) -> Option<SessionId> {
        self.coupled_driver_by_session.remove(&parent_session_id)
    }

    /// Returns the live (non-exited PTY) coupled Agent PTY `SessionId` bound to `parent_session_id`.
    pub fn coupled_driver_session_id(&self, parent_session_id: SessionId) -> Option<SessionId> {
        let driver_id = *self.coupled_driver_by_session.get(&parent_session_id)?;
        self.session(driver_id)
            .filter(|session| session.is_helper && !session.pty_exited)
            .map(|session| session.id)
    }

    /// Returns the parent Browser / Product `SessionId` that owns `driver_session_id`, if any.
    pub fn coupled_driver_parent_session_id(
        &self,
        driver_session_id: SessionId,
    ) -> Option<SessionId> {
        self.coupled_driver_by_session
            .iter()
            .find_map(|(parent_id, driver_id)| {
                (*driver_id == driver_session_id).then_some(*parent_id)
            })
    }

    /// Returns `true` when `session_id` is currently bound as a 1:1 coupled Agent PTY for any Browser / Product session.
    pub fn is_coupled_driver_session(&self, session_id: SessionId) -> bool {
        self.coupled_driver_parent_session_id(session_id).is_some()
    }

    /// Returns the first live (non-exited PTY) global OwO Helper Session identifier (excluding per-session coupled drivers).
    pub fn global_helper_session_id(&self) -> Option<SessionId> {
        self.sessions
            .iter()
            .find(|session| {
                session.is_helper
                    && !session.pty_exited
                    && !self.is_coupled_driver_session(session.id)
            })
            .map(|session| session.id)
    }

    /// Returns the first live (non-exited, non-helper) Terminal PTY in the same sidebar folder
    /// as `browser_session_id`, allowing suite Browser sessions to bind to their folder's Driver Terminal (`#698`).
    pub fn folder_driver_terminal_session_id(
        &self,
        browser_session_id: SessionId,
    ) -> Option<SessionId> {
        let folder_id = self
            .session(browser_session_id)?
            .folder_id
            .as_deref()?;
        self.sessions
            .iter()
            .find(|session| {
                session.id != browser_session_id
                    && !session.is_helper
                    && !session.pty_exited
                    && !session.is_browser_session()
                    && session.folder_id.as_deref() == Some(folder_id)
            })
            .map(|session| session.id)
    }

    /// Returns the active right-panel Agent / Helper Session identifier: when the active Center Stage
    /// session is a Browser / Product session (or has a bound coupled driver), returns its dedicated
    /// 1:1 coupled driver PTY or else the sibling Driver Terminal in the same sidebar folder;
    /// otherwise returns the global OwO Helper Session.
    pub fn helper_session_id(&self) -> Option<SessionId> {
        if let Some(active_id) = self.active_session_id
            && let Some(active) = self.session(active_id)
            && (active.is_browser_session()
                || self.coupled_driver_by_session.contains_key(&active_id))
        {
            return self
                .coupled_driver_session_id(active_id)
                .or_else(|| self.folder_driver_terminal_session_id(active_id));
        }
        self.global_helper_session_id()
    }

    /// Returns the set of all live (non-exited PTY) OwO Helper and Coupled Driver Session identifiers for `LOCAL_PEERPID` peer authorization.
    pub fn helper_session_ids(&self) -> HashSet<SessionId> {
        self.sessions
            .iter()
            .filter(|session| session.is_helper && !session.pty_exited)
            .map(|session| session.id)
            .collect()
    }

    /// Returns the number of Sessions waiting on unread attention.
    pub fn unread_attention_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|session| session.unread_attention)
            .count()
    }

    /// Toggles a Panel slot's visibility and returns the new visibility state.
    pub fn toggle_panel(&mut self, slot: PanelSlot) -> Result<bool, CoreError> {
        let next_visible = !self.is_panel_visible(slot);
        self.set_panel_visible(slot, next_visible)
    }

    /// Explicitly sets a Panel slot's visibility and returns the applied state.
    ///
    /// Both `PanelSlot::Terminal` and `PanelSlot::Sidebar` stay visible so the cockpit always keeps
    /// an active terminal surface and a reachable Left Sessions Sidebar (`Expanded` or `Condensed`).
    /// `PanelSlot::Tickets` and `PanelSlot::Artifact` are mutually exclusive tabs inside the unified right drawer.
    pub fn set_panel_visible(&mut self, slot: PanelSlot, visible: bool) -> Result<bool, CoreError> {
        if slot == PanelSlot::Terminal && !visible {
            return Err(CoreError::backend(
                "set panel visibility",
                "center Terminal Panel cannot be hidden",
            ));
        }
        if slot == PanelSlot::Sidebar && !visible {
            return Err(CoreError::backend(
                "set panel visibility",
                "Left Sessions Sidebar cannot be hidden",
            ));
        }
        let panel = self.find_panel_mut(slot)?;
        panel.visible = visible;
        if visible {
            let right_drawer_switch = match slot {
                PanelSlot::Tickets => Some((
                    [PanelSlot::Artifact, PanelSlot::Transcripts],
                    RightDrawerTab::Tickets,
                )),
                PanelSlot::Artifact => Some((
                    [PanelSlot::Tickets, PanelSlot::Transcripts],
                    RightDrawerTab::Artifact,
                )),
                PanelSlot::Transcripts => Some((
                    [PanelSlot::Tickets, PanelSlot::Artifact],
                    RightDrawerTab::Transcripts,
                )),
                PanelSlot::Sidebar | PanelSlot::BuddiesSliver | PanelSlot::Terminal => None,
            };
            if let Some((sibling_slots, active_tab)) = right_drawer_switch {
                for panel in &mut self.panels {
                    if sibling_slots.contains(&panel.slot) {
                        panel.visible = false;
                    }
                }
                self.last_right_drawer_tab = active_tab;
            }
        }
        Ok(visible)
    }

    /// Resets `last_right_drawer_tab` back to `Tickets` when it points at a disabled `Transcripts` tab.
    pub fn reset_last_right_drawer_tab_if_transcripts(&mut self) {
        if self.last_right_drawer_tab == RightDrawerTab::Transcripts {
            self.last_right_drawer_tab = RightDrawerTab::Tickets;
        }
    }

    /// Opens the unified right drawer on `tab`, hiding sibling right-drawer tabs.
    pub fn select_right_drawer_tab(&mut self, tab: RightDrawerTab) -> Result<(), CoreError> {
        self.set_panel_visible(tab.panel_slot(), true)?;
        Ok(())
    }

    /// Collapses the unified right drawer if open, or reopens it on the last active tab (`Cmd+B`).
    pub fn toggle_right_drawer(&mut self) -> Result<Option<RightDrawerTab>, CoreError> {
        if let Some(active) = self.active_right_drawer_tab() {
            self.last_right_drawer_tab = active;
            self.set_panel_visible(PanelSlot::Tickets, false)?;
            self.set_panel_visible(PanelSlot::Artifact, false)?;
            self.set_panel_visible(PanelSlot::Transcripts, false)?;
            Ok(None)
        } else {
            let tab = self.last_right_drawer_tab;
            self.set_panel_visible(tab.panel_slot(), true)?;
            Ok(Some(tab))
        }
    }

    /// Returns a mutable reference to the registered `Panel` for `slot`, or `CoreError::UnknownPanel`.
    fn find_panel_mut(&mut self, slot: PanelSlot) -> Result<&mut Panel, CoreError> {
        self.panels
            .iter_mut()
            .find(|candidate| candidate.slot == slot)
            .ok_or(CoreError::UnknownPanel(slot))
    }

    /// Marks the Session at `index` active and clears its `unread_attention` flag.
    fn focus_session_at_index(&mut self, index: usize) {
        let session = &mut self.sessions[index];
        session.unread_attention = false;
        self.active_session_id = Some(session.id);
    }

    /// Moves active focus by one position in `direction` across non-helper Sessions with wraparound,
    /// returning `None` when no non-helper Sessions exist.
    fn step_session_focus(&mut self, direction: FocusDirection) -> Option<SessionId> {
        let cycle_indices: Vec<usize> = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(index, session)| (!session.is_helper).then_some(index))
            .collect();
        if cycle_indices.is_empty() {
            return None;
        }
        let next_index = match self
            .active_session_id
            .and_then(|active_id| self.sessions.iter().position(|s| s.id == active_id))
        {
            Some(active_index) => {
                if let Some(pos) = cycle_indices.iter().position(|&idx| idx == active_index) {
                    let next_pos = match direction {
                        FocusDirection::Next => (pos + 1) % cycle_indices.len(),
                        FocusDirection::Previous => {
                            if pos == 0 {
                                cycle_indices.len() - 1
                            } else {
                                pos - 1
                            }
                        }
                    };
                    cycle_indices[next_pos]
                } else {
                    match direction {
                        FocusDirection::Next => cycle_indices
                            .iter()
                            .copied()
                            .find(|&idx| idx > active_index)
                            .unwrap_or(cycle_indices[0]),
                        FocusDirection::Previous => cycle_indices
                            .iter()
                            .rev()
                            .copied()
                            .find(|&idx| idx < active_index)
                            .unwrap_or(cycle_indices[cycle_indices.len() - 1]),
                    }
                }
            }
            None => match direction {
                FocusDirection::Next => cycle_indices[1 % cycle_indices.len()],
                FocusDirection::Previous => cycle_indices[cycle_indices.len() - 1],
            },
        };
        let target_id = self.sessions[next_index].id;
        self.focus_session_at_index(next_index);
        Some(target_id)
    }
}

/// Validates and trims a Sidebar folder name using `sanitize_folder_name`, rejecting blank strings.
fn normalize_folder_name(raw: &str) -> Result<String, CoreError> {
    let sanitized = sanitize_folder_name(raw);
    if sanitized.is_empty() {
        return Err(CoreError::EmptyFolderName);
    }
    Ok(sanitized)
}

/// Parses the trailing numeric suffix of a deterministic `folder-<N>` identifier when present.
fn parse_folder_id_seq(folder_id: &str) -> Option<u64> {
    folder_id
        .strip_prefix(FOLDER_ID_PREFIX)?
        .parse::<u64>()
        .ok()
}
