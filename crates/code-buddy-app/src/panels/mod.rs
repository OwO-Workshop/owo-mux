mod artifact_webview;
mod buddies_sliver;
mod sidebar;
mod tickets;

use code_buddy_core::SessionStatus;

use crate::theme;

pub(crate) use artifact_webview::{ArtifactPanelHost, render_artifact_panel};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, render_buddies_sliver_panel, render_keep_alive_popover,
};
pub(crate) use sidebar::render_sidebar_panel;
pub(crate) use tickets::{TicketsPanelState, render_tickets_panel};

pub(crate) const fn status_color(status: SessionStatus) -> u32 {
    match status {
        SessionStatus::Running => theme::STATUS_RUNNING,
        SessionStatus::NeedsAttention => theme::STATUS_ATTENTION,
        SessionStatus::Stopped => theme::STATUS_STOPPED,
        SessionStatus::Error => theme::STATUS_ERROR,
    }
}
