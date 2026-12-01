mod artifact_webview;
mod buddies_sliver;
mod sidebar;
mod tickets;

use code_buddy_core::{SessionStatus, ThemeColors};

pub(crate) use artifact_webview::{ArtifactPanelHost, render_artifact_panel};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, KeepAlivePanelProps, render_keep_alive_popover,
};
pub(crate) use sidebar::render_sidebar_panel;
pub(crate) use tickets::{TicketsPanelState, render_tickets_panel};

/// Maps a `SessionStatus` to its corresponding RGB hex color from `ThemeColors`.
pub(crate) const fn status_color(status: SessionStatus, colors: ThemeColors) -> u32 {
    match status {
        SessionStatus::Running => colors.status_running,
        SessionStatus::NeedsAttention => colors.status_attention,
        SessionStatus::Stopped => colors.status_stopped,
        SessionStatus::Error => colors.status_error,
    }
}
