use crate::domain::{
    Artifact, Buddy, BuddyId, BuddySpecies, Host, HostId, KeepAliveState, Panel, PanelId,
    PanelSlot, Session, SessionId, SessionStatus, Ticket,
};
use crate::error::CoreError;

/// Starting value for monotonically assigned Session and Buddy identifiers.
const INITIAL_ENTITY_ID: u64 = 1;

/// Pure-Rust application state machine driving the Code Buddy 4-panel cockpit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CockpitController {
    hosts: Vec<Host>,
    sessions: Vec<Session>,
    buddies: Vec<Buddy>,
    panels: Vec<Panel>,
    tickets: Vec<Ticket>,
    artifacts: Vec<Artifact>,
    active_session_id: Option<SessionId>,
    keep_alive: KeepAliveState,
    next_session_raw_id: u64,
    next_buddy_raw_id: u64,
    assigned_buddy_count: usize,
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
                title: "Animal Buddies".into(),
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
            artifacts: Vec::new(),
            active_session_id: None,
            keep_alive: KeepAliveState::default(),
            next_session_raw_id: INITIAL_ENTITY_ID,
            next_buddy_raw_id: INITIAL_ENTITY_ID,
            assigned_buddy_count: 0,
        }
    }

    /// Registers an additional Host (such as a remote SSH `mini` Host) if not already present.
    pub fn register_host(&mut self, host: Host) {
        if let Some(existing) = self
            .hosts
            .iter_mut()
            .find(|candidate| candidate.id == host.id)
        {
            *existing = host;
        } else {
            self.hosts.push(host);
        }
    }

    /// Returns all registered Hosts.
    pub fn hosts(&self) -> &[Host] {
        &self.hosts
    }

    /// Looks up a Host by identifier.
    pub fn host(&self, host_id: &HostId) -> Option<&Host> {
        self.hosts.iter().find(|host| &host.id == host_id)
    }

    /// Returns all tracked Sessions in display order.
    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    /// Returns the currently focused Session identifier, if any.
    pub fn active_session_id(&self) -> Option<SessionId> {
        self.active_session_id
    }

    /// Returns the currently focused Session, if any.
    pub fn active_session(&self) -> Option<&Session> {
        let active_id = self.active_session_id?;
        self.sessions.iter().find(|session| session.id == active_id)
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

    /// Returns all registered Panels.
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

    /// Returns tracked Tickets.
    pub fn tickets(&self) -> &[Ticket] {
        &self.tickets
    }

    /// Returns tracked Artifacts.
    pub fn artifacts(&self) -> &[Artifact] {
        &self.artifacts
    }

    /// Returns the current Keep Alive state.
    pub fn keep_alive(&self) -> &KeepAliveState {
        &self.keep_alive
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
        let next_session_raw = self
            .next_session_raw_id
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let next_buddy_raw = self
            .next_buddy_raw_id
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let next_buddy_count = self
            .assigned_buddy_count
            .checked_add(1)
            .ok_or(CoreError::ArithmeticOverflow)?;

        let session_id = SessionId::new(self.next_session_raw_id);
        let buddy_id = BuddyId::new(self.next_buddy_raw_id);
        let species = BuddySpecies::from_sequence(self.assigned_buddy_count);

        self.next_session_raw_id = next_session_raw;
        self.next_buddy_raw_id = next_buddy_raw;
        self.assigned_buddy_count = next_buddy_count;

        self.sessions.push(Session {
            id: session_id,
            title: trimmed_title.to_string(),
            host_id: host_id.clone(),
            working_directory,
            status: SessionStatus::Running,
            buddy_id,
            linked_ticket_id: None,
            unread_attention: false,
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

    /// Removes a Session and its Buddy, shifting active focus to an adjacent Session when needed.
    pub fn close_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let position = self
            .sessions
            .iter()
            .position(|session| session.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        self.sessions.remove(position);
        self.buddies.retain(|buddy| buddy.session_id != session_id);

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

    /// Focuses the given Session and clears its unread attention flag.
    pub fn focus_session(&mut self, session_id: SessionId) -> Result<(), CoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;
        session.unread_attention = false;
        self.active_session_id = Some(session_id);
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
        let target_id = self.sessions[one_based_index - 1].id;
        self.focus_session(target_id)?;
        Ok(target_id)
    }

    /// Advances focus to the next Session, wrapping to the first (`Cmd+Option+Down`).
    pub fn focus_next_session(&mut self) -> Option<SessionId> {
        self.step_session_focus(1)
    }

    /// Moves focus to the previous Session, wrapping to the last (`Cmd+Option+Up`).
    pub fn focus_previous_session(&mut self) -> Option<SessionId> {
        self.step_session_focus(-1)
    }

    /// Cycles focus to the next Session in `NeedsAttention` status (`Cmd+Shift+U`).
    pub fn focus_next_attention_session(&mut self) -> Option<SessionId> {
        if self.sessions.is_empty() {
            return None;
        }
        let count = self.sessions.len();
        let start_index = self
            .active_session_id
            .and_then(|active_id| self.sessions.iter().position(|s| s.id == active_id))
            .map_or(0, |index| (index + 1) % count);

        let target_id = (0..count)
            .map(|offset| (start_index + offset) % count)
            .find_map(|index| {
                let candidate = &self.sessions[index];
                (candidate.status == SessionStatus::NeedsAttention).then_some(candidate.id)
            })?;

        let _ = self.focus_session(target_id);
        Some(target_id)
    }

    /// Updates a Session's live status and marks unread attention for background Sessions.
    pub fn set_session_status(
        &mut self,
        session_id: SessionId,
        status: SessionStatus,
    ) -> Result<(), CoreError> {
        let is_active = self.active_session_id == Some(session_id);
        let session = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session_id)
            .ok_or(CoreError::UnknownSession(session_id))?;

        session.status = status;
        if status == SessionStatus::NeedsAttention && !is_active {
            session.unread_attention = true;
        } else if status != SessionStatus::NeedsAttention {
            session.unread_attention = false;
        }
        Ok(())
    }

    /// Renames a Session (for example from terminal OSC title updates).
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

    /// Returns the number of Sessions waiting on unread attention.
    pub fn unread_attention_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|session| session.unread_attention)
            .count()
    }

    /// Toggles a Panel slot's visibility and returns the new visibility state.
    pub fn toggle_panel(&mut self, slot: PanelSlot) -> Result<bool, CoreError> {
        let panel = self
            .panels
            .iter_mut()
            .find(|candidate| candidate.slot == slot)
            .ok_or(CoreError::UnknownPanel(slot))?;
        panel.visible = !panel.visible;
        Ok(panel.visible)
    }

    /// Sets a Panel slot's visibility explicitly.
    pub fn set_panel_visible(&mut self, slot: PanelSlot, visible: bool) -> Result<(), CoreError> {
        let panel = self
            .panels
            .iter_mut()
            .find(|candidate| candidate.slot == slot)
            .ok_or(CoreError::UnknownPanel(slot))?;
        panel.visible = visible;
        Ok(())
    }

    fn step_session_focus(&mut self, delta: isize) -> Option<SessionId> {
        let count = self.sessions.len();
        if count == 0 {
            return None;
        }
        let current_index = self
            .active_session_id
            .and_then(|active_id| self.sessions.iter().position(|s| s.id == active_id))
            .unwrap_or(0);
        let next_index = if delta >= 0 {
            (current_index + delta.unsigned_abs()) % count
        } else {
            let back = delta.unsigned_abs() % count;
            (current_index + count - back) % count
        };
        let target_id = self.sessions[next_index].id;
        let _ = self.focus_session(target_id);
        Some(target_id)
    }
}
