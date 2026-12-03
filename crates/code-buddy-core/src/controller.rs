use std::collections::HashMap;

use crate::agent_detect::DetectedAgentKind;
use crate::domain::{
    Buddy, BuddyId, BuddySpecies, Host, HostId, KeepAliveState, Panel, PanelId, PanelSlot,
    RightDrawerTab, Session, SessionId, SessionStatus, SessionTelemetry, Ticket, TicketId,
    TicketState,
};
use crate::error::CoreError;

/// Starting value for monotonically assigned Session and Buddy identifiers.
const INITIAL_ENTITY_ID: u64 = 1;

/// Direction for stepping active Session focus across the Sidebar list.
#[derive(Debug, Clone, Copy)]
enum FocusDirection {
    /// Step forward to the next Session, wrapping from last to first.
    Next,
    /// Step backward to the previous Session, wrapping from first to last.
    Previous,
}

/// Pure-Rust application state machine driving the Code Buddy 4-panel cockpit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CockpitController {
    /// Registered local and remote Hosts able to own terminal Sessions.
    hosts: Vec<Host>,
    /// Open Sessions in Sidebar display order.
    sessions: Vec<Session>,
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
    /// Next monotonically increasing raw identifier allocated to a new Session and its Buddy.
    next_entity_raw_id: u64,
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
        ];

        Self {
            hosts: vec![local_host],
            sessions: Vec::new(),
            buddies: Vec::new(),
            panels: default_panels,
            tickets: Vec::new(),
            active_session_id: None,
            last_right_drawer_tab: RightDrawerTab::Tickets,
            keep_alive: KeepAliveState::default(),
            next_entity_raw_id: INITIAL_ENTITY_ID,
        }
    }

    /// Returns all registered Hosts.
    pub fn hosts(&self) -> &[Host] {
        &self.hosts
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
        if self.is_panel_visible(PanelSlot::Artifact) {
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
            buddy_id,
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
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
        for ticket in &mut self.tickets {
            if ticket.linked_session_id == Some(session_id) {
                ticket.linked_session_id = None;
                if ticket.state == TicketState::Active {
                    ticket.state = TicketState::Frontier;
                }
            }
        }

        if self.active_session_id == Some(session_id) {
            self.active_session_id = if self.sessions.is_empty() {
                None
            } else {
                let next_index = position.min(self.sessions.len() - 1);
                Some(self.sessions[next_index].id)
            };
        }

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
        session.unread_attention =
            status == SessionStatus::NeedsAttention && !is_effectively_focused;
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
                PanelSlot::Tickets => Some((PanelSlot::Artifact, RightDrawerTab::Tickets)),
                PanelSlot::Artifact => Some((PanelSlot::Tickets, RightDrawerTab::Artifact)),
                PanelSlot::Sidebar | PanelSlot::BuddiesSliver | PanelSlot::Terminal => None,
            };
            if let Some((sibling_slot, active_tab)) = right_drawer_switch {
                if let Some(sibling) = self
                    .panels
                    .iter_mut()
                    .find(|candidate| candidate.slot == sibling_slot)
                {
                    sibling.visible = false;
                }
                self.last_right_drawer_tab = active_tab;
            }
        }
        Ok(visible)
    }

    /// Opens the unified right drawer on `tab`, hiding the sibling right-drawer tab.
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

    /// Moves active focus by one position in `direction` with wraparound, returning `None` when no Sessions exist.
    fn step_session_focus(&mut self, direction: FocusDirection) -> Option<SessionId> {
        let count = self.sessions.len();
        if count == 0 {
            return None;
        }
        let current_index = self
            .active_session_id
            .and_then(|active_id| self.sessions.iter().position(|s| s.id == active_id))
            .unwrap_or(0);
        let next_index = match direction {
            FocusDirection::Next => {
                if current_index + 1 < count {
                    current_index + 1
                } else {
                    0
                }
            }
            FocusDirection::Previous => {
                if current_index == 0 {
                    count - 1
                } else {
                    current_index - 1
                }
            }
        };
        let target_id = self.sessions[next_index].id;
        self.focus_session_at_index(next_index);
        Some(target_id)
    }
}
