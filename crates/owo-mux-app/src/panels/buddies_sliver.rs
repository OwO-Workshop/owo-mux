use gpui::{AnyElement, ImageSource, img, prelude::*, px};
use owo_mux_core::{
    BuddyIconId, BuddyPose, BuddyStateController, BuddyViewState, CockpitController, PanelSlot,
    StandardBuddy, ThemeColors,
};

use crate::buddy_sprites::BuddySpriteAtlas;
use crate::panels::buddy_vector::render_vector_buddy;

/// Returns `true` only when inline Sidebar Buddy sprites are visible with active Sessions to animate.
fn should_poll_inline_buddies(cockpit: &CockpitController, window_is_active: bool) -> bool {
    window_is_active
        && cockpit.is_panel_visible(PanelSlot::Sidebar)
        && !cockpit.sessions().is_empty()
        && cockpit.is_panel_visible(PanelSlot::BuddiesSliver)
}

/// Returns `true` when inline Sidebar Buddies or open Kanban linked-Session Buddies are visible with active Sessions to animate.
fn should_poll_buddies_surface(
    cockpit: &CockpitController,
    window_is_active: bool,
    kanban_buddies_visible: bool,
) -> bool {
    should_poll_inline_buddies(cockpit, window_is_active)
        || (window_is_active && !cockpit.sessions().is_empty() && kanban_buddies_visible)
}

/// UI state backing inline Sidebar Buddy sprites and animation frame polling.
pub(crate) struct BuddiesSliverState {
    /// Domain controller holding the active workspace Icon Pack, per-Session overrides, notes, and animation phase.
    pub(crate) controller: BuddyStateController,
    /// Lazy BGRA8 `RenderImage` sprite atlas caching built-in frames and LRU-evicted custom RGBA images.
    pub(crate) sprites: BuddySpriteAtlas,
    /// Hash of the last rendered Buddy frame state, stored so idle ticks skip redundant GPUI repaints.
    last_frame_signature: u64,
}

impl BuddiesSliverState {
    /// Initializes an empty lazy sprite atlas and Buddy animation state controller.
    pub(crate) fn new() -> Self {
        Self {
            controller: BuddyStateController::new(),
            sprites: BuddySpriteAtlas::new(),
            last_frame_signature: 0,
        }
    }

    /// Polls Buddy animation frames only when the window and Sidebar are visible with active Sessions
    /// and inline Buddies are showing.
    #[cfg(test)]
    pub(crate) fn poll_frame_changed_if_visible(
        &mut self,
        cockpit: &CockpitController,
        window_is_active: bool,
        now_ms: u64,
    ) -> bool {
        self.poll_frame_changed_if_visible_with_kanban(cockpit, window_is_active, false, now_ms)
    }

    /// Polls Buddy animation frames when inline Sidebar Buddies or open Kanban linked-Session Buddies are visible.
    pub(crate) fn poll_frame_changed_if_visible_with_kanban(
        &mut self,
        cockpit: &CockpitController,
        window_is_active: bool,
        kanban_buddies_visible: bool,
        now_ms: u64,
    ) -> bool {
        if !should_poll_buddies_surface(cockpit, window_is_active, kanban_buddies_visible) {
            return false;
        }
        let signature = self.controller.frame_signature(cockpit, now_ms);
        if signature != self.last_frame_signature {
            self.last_frame_signature = signature;
            true
        } else {
            false
        }
    }

    /// Returns the exact next Buddy animation frame boundary when visible and active, or `None` when idle/occluded.
    #[cfg(test)]
    pub(crate) fn next_frame_deadline_ms(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        now_ms: u64,
    ) -> Option<u64> {
        self.next_frame_deadline_ms_with_kanban(cockpit, window_is_active, false, now_ms)
    }

    /// Returns the exact next Buddy animation frame boundary including open Kanban linked-Session Buddies, or `None` when idle/occluded.
    pub(crate) fn next_frame_deadline_ms_with_kanban(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        kanban_buddies_visible: bool,
        now_ms: u64,
    ) -> Option<u64> {
        if !should_poll_buddies_surface(cockpit, window_is_active, kanban_buddies_visible) {
            return None;
        }
        self.controller.next_frame_deadline_ms(cockpit, now_ms)
    }
}

/// Resolved Buddy avatar visual ready to paint natively in GPUI (`#736`).
#[derive(Clone)]
pub(crate) enum ResolvedBuddyVisual {
    /// Canonical Figma Page 17.2 Row C Vector Buddy painted directly via GPUI `canvas` + `PathBuilder`.
    Vector {
        buddy: StandardBuddy,
        pose: BuddyPose,
        frame_index: usize,
    },
    /// Raster BGRA8 `ImageSource::Render` used for Agent (Auto) icons and custom PNG sprites.
    Sprite(ImageSource),
}

/// Renders a `ResolvedBuddyVisual` at `size_px` harmonized to `colors`.
pub(crate) fn render_buddy_visual(
    visual: &ResolvedBuddyVisual,
    size_px: f32,
    colors: ThemeColors,
) -> AnyElement {
    match visual {
        ResolvedBuddyVisual::Vector {
            buddy,
            pose,
            frame_index,
        } => render_vector_buddy(*buddy, *pose, *frame_index, size_px, colors),
        ResolvedBuddyVisual::Sprite(source) => img(source.clone())
            .flex_shrink_0()
            .size(px(size_px))
            .into_any_element(),
    }
}

/// Resolves a registered `BuddyIconId` into either a native GPUI Vector Buddy or a cached BGRA8 sprite.
pub(crate) fn resolve_icon_visual(
    icon: BuddyIconId,
    pose: BuddyPose,
    frame_index: usize,
    sprite_atlas: &mut BuddySpriteAtlas,
) -> Option<ResolvedBuddyVisual> {
    match icon {
        BuddyIconId::OwOStandard(buddy) => Some(ResolvedBuddyVisual::Vector {
            buddy,
            pose,
            frame_index,
        }),
        BuddyIconId::Agent(_) => {
            resolve_icon_sprite_source(icon, pose, frame_index, sprite_atlas)
                .map(ResolvedBuddyVisual::Sprite)
        }
    }
}

/// Resolves a Session's built-in Vector Buddy, Agent icon, or custom PNG sprite into a `ResolvedBuddyVisual`.
pub(super) fn resolve_buddy_visual(
    buddy: &BuddyViewState,
    sprite_atlas: &mut BuddySpriteAtlas,
) -> Option<ResolvedBuddyVisual> {
    if let Some(custom_grid) = buddy.custom_sprite.as_ref() {
        match sprite_atlas.custom_image(custom_grid) {
            Ok(render_image) => {
                return Some(ResolvedBuddyVisual::Sprite(ImageSource::Render(
                    render_image,
                )));
            }
            Err(err) => {
                eprintln!(
                    "owo-mux failed to build custom buddy sprite for {}: {err}",
                    buddy.session_id
                );
            }
        }
    }
    resolve_icon_visual(buddy.icon, buddy.pose, buddy.frame_index, sprite_atlas)
}

/// Resolves and pre-warms any registered pack's BGRA8 `RenderImage` frame into a synchronous GPUI `ImageSource::Render` (`RULE-027`).
pub(crate) fn resolve_icon_sprite_source(
    icon: BuddyIconId,
    pose: BuddyPose,
    frame_index: usize,
    sprite_atlas: &mut BuddySpriteAtlas,
) -> Option<ImageSource> {
    if let Err(err) = sprite_atlas.take_icon_pose_frames_to_warm(icon, pose) {
        eprintln!(
            "owo-mux failed to build built-in buddy sprite for {}: {err}",
            icon.wire_id()
        );
        return None;
    }
    match sprite_atlas.icon_image(icon, pose, frame_index) {
        Ok(render_image) => Some(ImageSource::Render(render_image)),
        Err(err) => {
            eprintln!(
                "owo-mux failed to build built-in buddy sprite for {}: {err}",
                icon.wire_id()
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        BuddyPose, BuddySpecies, CockpitController, Host, HostId, PanelSlot, SessionStatus,
        TYPING_FRAME_DURATION_MS,
    };

    use super::{BuddiesSliverState, should_poll_inline_buddies};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn build_controller_with_local_and_remote_hosts()
    -> Result<CockpitController, Box<dyn std::error::Error>> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        controller.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
        Ok(controller)
    }

    #[test]
    fn inline_buddy_polling_pauses_when_buddies_hidden_inactive_or_empty_and_rejects_sidebar_hide()
    -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();

        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS
        ));

        let session_id =
            controller.create_session(&HostId::new("local"), "zsh".to_string(), None)?;
        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS - 1
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS
        ));

        assert!(
            controller
                .set_panel_visible(PanelSlot::Sidebar, false)
                .is_err()
        );
        assert!(controller.is_panel_visible(PanelSlot::Sidebar));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 2
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 3
        ));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, true)?;
        assert!(!should_poll_inline_buddies(&controller, false));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            false,
            TYPING_FRAME_DURATION_MS * 4
        ));

        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 6
        ));

        buddies
            .controller
            .set_custom_sprite(session_id, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 6
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 7
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));

        buddies
            .controller
            .set_note(session_id, Some("fixing #29".to_string()))?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));
        buddies
            .controller
            .set_species_override(session_id, BuddySpecies::Clack);
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 9
        ));

        controller.close_session(session_id)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 10
        ));
        Ok(())
    }

    #[test]
    fn inline_buddies_project_all_poses_metadata_and_valid_sprites() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();

        let running_id =
            controller.create_session(&HostId::new("local"), "local run".to_string(), None)?;
        let attention_id =
            controller.create_session(&HostId::new("devbox"), "remote attn".to_string(), None)?;
        let stopped_id =
            controller.create_session(&HostId::new("local"), "stopped".to_string(), None)?;
        let error_id =
            controller.create_session(&HostId::new("devbox"), "errored".to_string(), None)?;

        controller.set_session_status(running_id, SessionStatus::Running)?;
        controller.set_session_status(attention_id, SessionStatus::NeedsAttention)?;
        controller.set_session_status(stopped_id, SessionStatus::Stopped)?;
        controller.set_session_status(error_id, SessionStatus::Error)?;

        buddies
            .controller
            .set_species_override(attention_id, BuddySpecies::Clack);
        buddies
            .controller
            .set_note(attention_id, Some("review PR".to_string()))?;

        let views = buddies.controller.project_buddies(&controller, 250);
        assert_eq!(views.len(), 4);
        assert_eq!(views[0].pose, BuddyPose::Typing);
        assert_eq!(views[0].lid_safe_badge, None);
        assert_eq!(views[1].pose, BuddyPose::Waving);
        assert_eq!(views[1].species, BuddySpecies::Clack);
        assert_eq!(views[1].note.as_deref(), Some("review PR"));
        assert_eq!(
            views[1].lid_safe_badge.as_deref(),
            Some("Lid-safe (devbox)")
        );
        assert_eq!(views[2].pose, BuddyPose::Snoozing);
        assert_eq!(views[3].pose, BuddyPose::Alarmed);
        assert_eq!(
            views[3].lid_safe_badge.as_deref(),
            Some("Lid-safe (devbox)")
        );

        for view in &views {
            let image = buddies
                .sprites
                .builtin_image(view.species, view.pose, view.frame_index)?;
            assert_eq!(image.frame_count(), 1);
            assert_eq!(
                image.size(0),
                gpui::size(gpui::DevicePixels(64), gpui::DevicePixels(64))
            );
            assert_eq!(image.as_bytes(0).map(<[u8]>::len), Some(64 * 64 * 4));
        }
        Ok(())
    }

    #[test]
    fn next_frame_deadline_returns_none_when_occluded_hidden_or_empty_and_exact_boundary_when_active()
    -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let buddies = BuddiesSliverState::new();

        assert_eq!(buddies.next_frame_deadline_ms(&controller, true, 100), None);

        let running_id =
            controller.create_session(&HostId::new("local"), "active run".to_string(), None)?;
        controller.set_session_status(running_id, SessionStatus::Running)?;

        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, false, 100),
            None
        );

        let visible_deadline = buddies.next_frame_deadline_ms(&controller, true, 100);
        assert_eq!(
            visible_deadline,
            buddies.controller.next_frame_deadline_ms(&controller, 100)
        );
        assert!(visible_deadline.is_some());

        assert!(
            controller
                .set_panel_visible(PanelSlot::Sidebar, false)
                .is_err()
        );
        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert_eq!(buddies.next_frame_deadline_ms(&controller, true, 100), None);
        Ok(())
    }

    #[test]
    fn kanban_buddies_polling_animates_while_inline_buddies_hidden_and_stops_when_closed_or_blurred()
    -> Result<(), owo_mux_core::CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let _s1 =
            controller.create_session(&HostId::new("local"), "Linked session".into(), None)?;
        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;

        let mut buddies = BuddiesSliverState::new();
        assert_eq!(
            buddies.next_frame_deadline_ms_with_kanban(&controller, true, false, 100),
            None
        );
        assert!(!buddies.poll_frame_changed_if_visible_with_kanban(
            &controller,
            true,
            false,
            100,
        ));

        let expected = buddies.controller.next_frame_deadline_ms(&controller, 100);
        assert!(expected.is_some());
        assert_eq!(
            buddies.next_frame_deadline_ms_with_kanban(&controller, true, true, 100),
            expected
        );
        assert!(buddies.poll_frame_changed_if_visible_with_kanban(&controller, true, true, 100));

        assert_eq!(
            buddies.next_frame_deadline_ms_with_kanban(&controller, false, true, 100),
            None
        );
        assert!(!buddies.poll_frame_changed_if_visible_with_kanban(
            &controller,
            false,
            true,
            250,
        ));
        Ok(())
    }
}
