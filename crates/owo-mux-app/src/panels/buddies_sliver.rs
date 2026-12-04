use std::sync::Arc;

use gpui::{
    Context, FontWeight, ImageSource, MouseButton, SharedString, div, img, prelude::*, px, rgb,
};
use owo_mux_core::{
    BuddyIconId, BuddyPose, BuddySpriteCommand, BuddyStateController, BuddyViewState,
    CockpitController, ControlError, CustomBuddyCharacter, DetectedAgentKind, IconPackId,
    LocalBuddyPack, PanelSlot, SessionId, TYPING_FRAME_DURATION_MS, ThemeColors,
    apply_buddy_sprite_command, frame_index_for_icon_at,
};

use crate::buddy_sprites::{BUDDY_SPRITE_LOGICAL_PX, BuddySpriteAtlas};
use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::theme;

/// Number of character columns in the floating Buddy character picker grid (4 columns lay out all 8 OwO Standard characters across 2 compact rows).
const BUDDY_PICKER_COLUMNS: usize = 4;
/// Width in logical pixels of the floating Buddy character picker (fits 4 animated Buddy columns comfortably).
const BUDDY_PICKER_WIDTH_PX: f32 = 344.0;
/// Conservative logical height in pixels of the multi-pack Buddy character picker (OwO, Agent, and Custom tabs + wrap headroom + up to 4 rows of 4 sprites).
const BUDDY_PICKER_ESTIMATED_HEIGHT_PX: f32 = 424.0;
/// Vertical alignment offset in logical pixels lifting the Buddy character picker header beside the clicked Sidebar row (24 px centers the header against a ~44 px Sidebar Session row).
const BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX: f32 = 24.0;
/// Horizontal gap in logical pixels separating Sidebar-anchored popovers from the Left Sidebar right border (8 px matches panel gutter spacing).
const SIDEBAR_POPOVER_HORIZONTAL_GAP_PX: f32 = 8.0;
/// Minimum viewport inset in logical pixels keeping Sidebar-anchored popovers clear of window edges (8 px matches `p_2` chrome padding).
const SIDEBAR_POPOVER_EDGE_MARGIN_PX: f32 = 8.0;
/// Font size in logical pixels for compact Buddy character picker labels (9 px fits species names beneath 32 px sprites).
const BUDDY_META_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact Buddy character picker labels (11 px gives 2 px vertical breathing room for 9 px labels).
const BUDDY_META_LINE_HEIGHT_PX: f32 = 11.0;
/// Hover opacity applied to the Condensed unread attention badge so GPUI 0.2.2 refreshes tooltip dismissal on mouse-leave.
const CONDENSED_BADGE_HOVER_OPACITY: f32 = 0.85;

/// Viewport and native `WKWebView` clearance inputs for positioning the floating Buddy character picker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BuddyCharacterPickerViewport {
    /// Active GPUI window viewport width in logical pixels.
    pub(crate) width_px: f32,
    /// Active GPUI window viewport height in logical pixels.
    pub(crate) height_px: f32,
    /// Current logical width in pixels of the Left Sessions Sidebar (`264.0` Expanded or `60.0` Condensed).
    pub(crate) sidebar_width_px: f32,
    /// Whether the top-middle native Ambient Sliver `WKWebView` (`AMBIENT_SLIVER_HEIGHT_PX`) is mounted.
    pub(crate) ambient_visible: bool,
    /// Logical width reserved on the right edge for an open native Artifacts `WKWebView` (`0.0` when closed).
    pub(crate) artifact_right_inset_px: f32,
}

/// Anchor coordinates for the floating Buddy character picker beside the Left Sidebar.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BuddyCharacterPickerAnchor {
    /// Horizontal offset from the window's left edge in logical pixels, clamped inside narrow viewports.
    left_px: f32,
    /// Vertical offset from the window's top edge in logical pixels, clamped inside short viewports.
    top_px: f32,
    /// Rendered picker width in logical pixels, shrunk inside margins when the viewport is narrower than `BUDDY_PICKER_WIDTH_PX`.
    width_px: f32,
    /// Maximum rendered height in logical pixels below `top_px` so bottom edges scroll internally instead of clipping off-screen.
    max_height_px: f32,
}

/// Computes shared horizontal `(left_px, width_px)` bounds for popovers anchored beside the Left Sidebar (`RULE-027`),
/// keeping the popover clear of `right_inset_px` when a native `WKWebView` occupies the right drawer.
fn sidebar_popover_horizontal_bounds(
    preferred_width_px: f32,
    viewport_width_px: f32,
    sidebar_width_px: f32,
    right_inset_px: f32,
) -> (f32, f32) {
    let sidebar_span = theme::sanitize_sidebar_width_px(sidebar_width_px);
    let preferred_left_px = sidebar_span + SIDEBAR_POPOVER_HORIZONTAL_GAP_PX;
    if !viewport_width_px.is_finite() || viewport_width_px <= 0.0 {
        return (preferred_left_px, preferred_width_px);
    }
    let usable_right_px = if right_inset_px.is_finite() && right_inset_px > 0.0 {
        (viewport_width_px - right_inset_px).max(0.0)
    } else {
        viewport_width_px
    };
    let margin = SIDEBAR_POPOVER_EDGE_MARGIN_PX;
    let available_width_px = usable_right_px - 2.0 * margin;
    if available_width_px > 0.0 {
        let width_px = preferred_width_px.min(available_width_px);
        let max_left_px = (usable_right_px - width_px - margin).max(margin);
        (preferred_left_px.min(max_left_px), width_px)
    } else if usable_right_px > 0.0 {
        (0.0, preferred_width_px.min(usable_right_px))
    } else {
        let fallback_available = viewport_width_px - 2.0 * margin;
        if fallback_available > 0.0 {
            (margin, preferred_width_px.min(fallback_available))
        } else {
            (0.0, preferred_width_px.min(viewport_width_px))
        }
    }
}

/// Computes the non-clipping window-relative anchor placing the Buddy character picker beside the clicked Sidebar row,
/// clearing any mounted Ambient Sliver or Artifacts `WKWebView` and capping `max_height_px` to the space below `top_px`.
fn buddy_character_picker_anchor(
    anchor_y_px: f32,
    viewport: BuddyCharacterPickerViewport,
) -> BuddyCharacterPickerAnchor {
    let (left_px, width_px) = sidebar_popover_horizontal_bounds(
        BUDDY_PICKER_WIDTH_PX,
        viewport.width_px,
        viewport.sidebar_width_px,
        viewport.artifact_right_inset_px,
    );
    let margin = SIDEBAR_POPOVER_EDGE_MARGIN_PX;
    let top_margin = if viewport.ambient_visible {
        theme::AMBIENT_SLIVER_HEIGHT_PX + margin
    } else {
        margin
    };
    let preferred_top_px = if anchor_y_px.is_finite() {
        anchor_y_px - BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX
    } else {
        top_margin
    };
    let (top_px, max_height_px) = if viewport.height_px.is_finite() && viewport.height_px > 0.0 {
        let effective_top_margin = top_margin.min((viewport.height_px - margin).max(0.0));
        let available_height_px = viewport.height_px - effective_top_margin - margin;
        if available_height_px > 0.0 {
            let clamped_height_px = BUDDY_PICKER_ESTIMATED_HEIGHT_PX.min(available_height_px);
            let max_top_px =
                (viewport.height_px - clamped_height_px - margin).max(effective_top_margin);
            let top_px = preferred_top_px.clamp(effective_top_margin, max_top_px);
            let max_height_px = (viewport.height_px - top_px - margin).max(1.0);
            (top_px, max_height_px)
        } else {
            let top_px = effective_top_margin;
            let max_height_px = (viewport.height_px - top_px).max(1.0);
            (top_px, max_height_px)
        }
    } else {
        (
            preferred_top_px.max(top_margin),
            BUDDY_PICKER_ESTIMATED_HEIGHT_PX,
        )
    };
    BuddyCharacterPickerAnchor {
        left_px,
        top_px,
        width_px,
        max_height_px,
    }
}

/// Transient UI state for the floating multi-pack Sidebar Buddy character picker popover.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BuddyCharacterPickerState {
    /// Target Session whose Buddy character will be updated on selection.
    pub(crate) session_id: SessionId,
    /// Window-relative vertical click coordinate in logical pixels used to align the popover beside the clicked row.
    pub(crate) anchor_y_px: f32,
    /// Currently browsed built-in Icon Pack tab inside the picker popover.
    pub(crate) selected_pack: IconPackId,
    /// When `true`, displays the saved Custom Buddy characters tab instead of `selected_pack`.
    pub(crate) custom_tab_selected: bool,
    /// When `Some(pack_id)`, displays the unlocked local Buddy sprite pack tab instead of built-in or Custom tabs.
    pub(crate) selected_local_pack_id: Option<String>,
}

/// Toggles the Buddy character picker for `session_id`: closes if already targeting `session_id`, otherwise opens or switches target on `initial_pack`.
#[cfg(test)]
pub(crate) fn toggle_buddy_character_picker(
    picker: &mut Option<BuddyCharacterPickerState>,
    session_id: SessionId,
    anchor_y_px: f32,
    initial_pack: IconPackId,
) -> bool {
    toggle_buddy_character_picker_with_local_pack(picker, session_id, anchor_y_px, initial_pack, None)
}

/// Toggles the Buddy character picker for `session_id`, optionally focusing an unlocked local pack tab on open.
pub(crate) fn toggle_buddy_character_picker_with_local_pack(
    picker: &mut Option<BuddyCharacterPickerState>,
    session_id: SessionId,
    anchor_y_px: f32,
    initial_pack: IconPackId,
    initial_local_pack_id: Option<String>,
) -> bool {
    if picker
        .as_ref()
        .is_some_and(|state| state.session_id == session_id)
    {
        *picker = None;
        false
    } else {
        *picker = Some(BuddyCharacterPickerState {
            session_id,
            anchor_y_px,
            selected_pack: initial_pack,
            custom_tab_selected: false,
            selected_local_pack_id: initial_local_pack_id,
        });
        true
    }
}

/// Switches the active pack preview tab inside an open Buddy character picker, returning `true` if changed.
pub(crate) fn select_buddy_picker_pack(
    picker: &mut Option<BuddyCharacterPickerState>,
    pack: IconPackId,
) -> bool {
    let Some(state) = picker.as_mut() else {
        return false;
    };
    if state.selected_pack == pack
        && !state.custom_tab_selected
        && state.selected_local_pack_id.is_none()
    {
        return false;
    }
    state.selected_pack = pack;
    state.custom_tab_selected = false;
    state.selected_local_pack_id = None;
    true
}

/// Switches the Buddy character picker to the Custom Buddy tab, returning `true` if changed.
pub(crate) fn select_buddy_picker_custom_tab(
    picker: &mut Option<BuddyCharacterPickerState>,
) -> bool {
    let Some(state) = picker.as_mut() else {
        return false;
    };
    if state.custom_tab_selected && state.selected_local_pack_id.is_none() {
        return false;
    }
    state.custom_tab_selected = true;
    state.selected_local_pack_id = None;
    true
}

/// Switches the Buddy character picker to an unlocked local Buddy sprite pack tab, returning `true` if changed.
pub(crate) fn select_buddy_picker_local_pack(
    picker: &mut Option<BuddyCharacterPickerState>,
    pack_id: &str,
) -> bool {
    let Some(state) = picker.as_mut() else {
        return false;
    };
    if !state.custom_tab_selected && state.selected_local_pack_id.as_deref() == Some(pack_id) {
        return false;
    }
    state.custom_tab_selected = false;
    state.selected_local_pack_id = Some(pack_id.to_string());
    true
}

/// Returns the per-session override reset button label matching `active_pack`.
pub(crate) const fn buddy_picker_reset_label(active_pack: IconPackId) -> &'static str {
    match active_pack {
        IconPackId::Agent => "Auto (Detect)",
        IconPackId::OwOStandard => "Pack Default",
    }
}

/// Returns `true` when at least one live Session in `controller` carries an explicit Buddy sprite override.
fn has_any_live_sprite_overrides(
    controller: &CockpitController,
    buddies: &BuddyStateController,
) -> bool {
    buddies.has_any_sprite_overrides()
        && controller
            .sessions()
            .iter()
            .any(|session| buddies.has_sprite_override(session.id))
}

/// Returns `true` when the `"Use for All"` action should be shown instead of the muted `"Active pack"` badge.
fn buddy_picker_show_use_for_all(
    selected_pack: IconPackId,
    active_pack: IconPackId,
    has_any_overrides: bool,
) -> bool {
    selected_pack != active_pack || has_any_overrides
}

/// Applies a picker sprite action (`BuddySpriteCommand::Icon` or `BuddySpriteCommand::Clear`)
/// to `session_id` via the shared MCP/GUI command path (`RULE-027`).
///
/// Unconditionally dismisses `*picker` (even when `session_id` is stale) and returns
/// `Err(ControlError::Core(CoreError::UnknownSession(session_id)))` if the target Session no longer exists.
pub(crate) fn apply_buddy_picker_sprite(
    controller: &CockpitController,
    buddies: &mut BuddyStateController,
    picker: &mut Option<BuddyCharacterPickerState>,
    session_id: SessionId,
    sprite: BuddySpriteCommand,
) -> Result<(), ControlError> {
    *picker = None;
    apply_buddy_sprite_command(controller, buddies, session_id, sprite)?;
    Ok(())
}

/// Returns the Session's currently rendered built-in `BuddyIconId`, or `None` when a custom RGBA sprite override is active or the Session does not exist.
pub(crate) fn active_builtin_icon_for_session(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    session_id: SessionId,
) -> Option<BuddyIconId> {
    buddies
        .project_buddies(controller, 0)
        .into_iter()
        .find(|view| view.session_id == session_id)
        .and_then(|view| view.custom_sprite.is_none().then_some(view.icon))
}

/// ASCII `"PICKER\0\x01"` domain-separation seed mixed into `BuddiesSliverState::last_frame_signature` while the Buddy character picker is open so picker hashes stay disjoint from inline-only hashes.
const BUDDY_PICKER_SIGNATURE_SEED: u64 = 0x5049_434B_4552_0001;
/// 64-bit golden-ratio constant (`floor(2^64 / phi)`) mixing picker target session and animation frame steps into the frame signature.
const BUDDY_PICKER_SIGNATURE_MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// Returns `true` only when inline Sidebar Buddy sprites or an open Buddy character picker are visible with active Sessions to animate.
fn should_poll_inline_buddies(
    cockpit: &CockpitController,
    window_is_active: bool,
    picker_open: bool,
) -> bool {
    window_is_active
        && cockpit.is_panel_visible(PanelSlot::Sidebar)
        && !cockpit.sessions().is_empty()
        && (cockpit.is_panel_visible(PanelSlot::BuddiesSliver) || picker_open)
}

/// Returns `true` when inline Sidebar Buddies, an open Buddy picker, or open Kanban linked-Session Buddies are visible with active Sessions to animate.
fn should_poll_buddies_surface(
    cockpit: &CockpitController,
    window_is_active: bool,
    picker_open: bool,
    kanban_buddies_visible: bool,
) -> bool {
    should_poll_inline_buddies(cockpit, window_is_active, picker_open)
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
    /// and either inline Buddies or a live-Session Buddy character picker are showing.
    #[cfg(test)]
    pub(crate) fn poll_frame_changed_if_visible(
        &mut self,
        cockpit: &CockpitController,
        window_is_active: bool,
        picker: Option<&BuddyCharacterPickerState>,
        now_ms: u64,
    ) -> bool {
        self.poll_frame_changed_if_visible_with_kanban(
            cockpit,
            window_is_active,
            picker,
            false,
            now_ms,
        )
    }

    /// Polls Buddy animation frames when inline Sidebar Buddies, an open Buddy picker, or open Kanban linked-Session Buddies are visible.
    ///
    /// Uses intentional wrapping 64-bit mixing (`PROG-072`) when folding open-picker frame steps into
    /// `last_frame_signature` so animation ticks advance cleanly at 8 FPS without overflowing.
    pub(crate) fn poll_frame_changed_if_visible_with_kanban(
        &mut self,
        cockpit: &CockpitController,
        window_is_active: bool,
        picker: Option<&BuddyCharacterPickerState>,
        kanban_buddies_visible: bool,
        now_ms: u64,
    ) -> bool {
        let live_picker = picker.filter(|state| {
            cockpit.is_panel_visible(PanelSlot::Sidebar)
                && cockpit.session(state.session_id).is_some()
        });
        if !should_poll_buddies_surface(
            cockpit,
            window_is_active,
            live_picker.is_some(),
            kanban_buddies_visible,
        ) {
            return false;
        }
        let sprite_grid_visible = (cockpit.is_panel_visible(PanelSlot::Sidebar)
            && cockpit.is_panel_visible(PanelSlot::BuddiesSliver))
            || kanban_buddies_visible;
        let mut signature = if sprite_grid_visible {
            self.controller.frame_signature(cockpit, now_ms)
        } else {
            0
        };
        if let Some(active_picker) = live_picker {
            let picker_step = now_ms / TYPING_FRAME_DURATION_MS;
            signature ^= BUDDY_PICKER_SIGNATURE_SEED;
            signature = signature
                .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                .wrapping_add(active_picker.session_id.raw());
            if let Some(local_pack_id) = active_picker.selected_local_pack_id.as_deref() {
                signature = signature
                    .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                    .wrapping_add((IconPackId::ALL.len() + 1) as u64);
                for &byte in local_pack_id.as_bytes() {
                    signature = signature
                        .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                        .wrapping_add(u64::from(byte));
                }
            } else {
                signature = signature
                    .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                    .wrapping_add(if active_picker.custom_tab_selected {
                        IconPackId::ALL.len() as u64
                    } else {
                        active_picker.selected_pack.index() as u64
                    });
            }
            signature = signature
                .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                .wrapping_add(picker_step);
        }
        if signature != self.last_frame_signature {
            self.last_frame_signature = signature;
            true
        } else {
            false
        }
    }

    /// Returns the exact next Buddy animation frame boundary when visible and active (including an open Buddy picker), or `None` when idle/occluded.
    #[cfg(test)]
    pub(crate) fn next_frame_deadline_ms(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        picker: Option<&BuddyCharacterPickerState>,
        now_ms: u64,
    ) -> Option<u64> {
        self.next_frame_deadline_ms_with_kanban(cockpit, window_is_active, picker, false, now_ms)
    }

    /// Returns the exact next Buddy animation frame boundary including open Kanban linked-Session Buddies, or `None` when idle/occluded.
    pub(crate) fn next_frame_deadline_ms_with_kanban(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        picker: Option<&BuddyCharacterPickerState>,
        kanban_buddies_visible: bool,
        now_ms: u64,
    ) -> Option<u64> {
        let live_picker = picker.filter(|state| {
            cockpit.is_panel_visible(PanelSlot::Sidebar)
                && cockpit.session(state.session_id).is_some()
        });
        if !should_poll_buddies_surface(
            cockpit,
            window_is_active,
            live_picker.is_some(),
            kanban_buddies_visible,
        ) {
            return None;
        }
        let sprite_grid_visible = (cockpit.is_panel_visible(PanelSlot::Sidebar)
            && cockpit.is_panel_visible(PanelSlot::BuddiesSliver))
            || kanban_buddies_visible;
        let inline_deadline = if sprite_grid_visible {
            self.controller.next_frame_deadline_ms(cockpit, now_ms)
        } else {
            None
        };
        let picker_deadline = live_picker.map(|_| {
            let next_step = (now_ms / TYPING_FRAME_DURATION_MS).saturating_add(1);
            next_step.saturating_mul(TYPING_FRAME_DURATION_MS)
        });
        match (inline_deadline, picker_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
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

/// Resolves the synchronous BGRA8 GPUI `ImageSource::Render` for a Session's built-in or custom Buddy sprite.
pub(super) fn resolve_buddy_sprite_source(
    buddy: &BuddyViewState,
    sprite_atlas: &mut BuddySpriteAtlas,
) -> Option<ImageSource> {
    if let Some(custom_grid) = buddy.custom_sprite.as_ref() {
        match sprite_atlas.custom_image(custom_grid) {
            Ok(render_image) => return Some(ImageSource::Render(render_image)),
            Err(err) => {
                eprintln!(
                    "owo-mux failed to build custom buddy sprite for {}: {err}",
                    buddy.session_id
                );
            }
        }
    }
    resolve_icon_sprite_source(buddy.icon, buddy.pose, buddy.frame_index, sprite_atlas)
}

/// Renders the compact floating multi-pack Buddy character picker beside the Sidebar with pack tabs,
/// live animated previews, workspace pack switching, and a `"Pack Default"` / `"Auto (Detect)"` reset action when overridden.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_buddy_character_picker(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    custom_buddies: &[Arc<CustomBuddyCharacter>],
    local_packs: &[Arc<LocalBuddyPack>],
    picker: BuddyCharacterPickerState,
    now_ms: u64,
    viewport: BuddyCharacterPickerViewport,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let anchor = buddy_character_picker_anchor(picker.anchor_y_px, viewport);
    let session_id = picker.session_id;
    let selected_pack = picker.selected_pack;
    let selected_local_pack = picker
        .selected_local_pack_id
        .as_deref()
        .and_then(|id| local_packs.iter().find(|pack| pack.id() == id));
    let custom_tab_selected = picker.custom_tab_selected && selected_local_pack.is_none();
    let active_pack = buddies_state.controller.active_pack();
    let active_local_pack_id = buddies_state
        .controller
        .active_local_pack_id()
        .map(str::to_string);
    let active_workspace_custom_id = buddies_state
        .controller
        .active_custom_buddy_id()
        .map(str::to_string);
    let session_custom_buddy_id = buddies_state
        .controller
        .custom_character_override_id(session_id)
        .map(str::to_string)
        .or_else(|| {
            (!buddies_state.controller.has_sprite_override(session_id))
                .then(|| active_workspace_custom_id.clone())
                .flatten()
        })
        .or_else(|| {
            (!buddies_state.controller.has_sprite_override(session_id))
                .then(|| {
                    buddies_state
                        .controller
                        .project_buddies(controller, now_ms)
                        .into_iter()
                        .find(|view| view.session_id == session_id)
                        .and_then(|view| view.custom_buddy_id)
                })
                .flatten()
        });
    let has_override = buddies_state.controller.has_sprite_override(session_id);
    let has_any_overrides = has_any_live_sprite_overrides(controller, &buddies_state.controller);
    let session_title = controller
        .session(session_id)
        .map_or_else(|| session_id.to_string(), |session| session.title.clone());
    let detected_agent = controller
        .session(session_id)
        .map_or(DetectedAgentKind::Shell, |session| session.detected_agent);
    let active_icon =
        active_builtin_icon_for_session(controller, &buddies_state.controller, session_id);
    let has_custom_sprite = active_icon.is_none();
    let reset_label = if active_local_pack_id.is_some() {
        "Pack Default"
    } else {
        buddy_picker_reset_label(active_pack)
    };

    let mut pack_tabs = div()
        .flex()
        .flex_wrap()
        .items_center()
        .p_0p5()
        .gap_0p5()
        .rounded_md()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle));
    for pack in IconPackId::ALL {
        let is_tab_active =
            !custom_tab_selected && selected_local_pack.is_none() && pack == selected_pack;
        pack_tabs = pack_tabs.child(
            div()
                .id(SharedString::from(format!(
                    "buddy-picker-pack-tab-{}",
                    pack.slug()
                )))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .bg(if is_tab_active {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_window)
                })
                .when(!is_tab_active, |el| {
                    el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                })
                .text_xs()
                .font_weight(if is_tab_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_tab_active {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_secondary)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.select_buddy_picker_pack(pack, cx);
                    }),
                )
                .child(pack.label()),
        );
    }
    for local_pack in local_packs {
        let pack_id = local_pack.id().to_string();
        let pack_label = local_pack.label().to_string();
        let is_tab_active =
            selected_local_pack.is_some_and(|selected| selected.id() == local_pack.id());
        let pack_id_for_click = pack_id.clone();
        pack_tabs = pack_tabs.child(
            div()
                .id(SharedString::from(format!(
                    "buddy-picker-local-pack-tab-{pack_id}"
                )))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .bg(if is_tab_active {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_window)
                })
                .when(!is_tab_active, |el| {
                    el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                })
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .font_weight(if is_tab_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_tab_active {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_secondary)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.select_buddy_picker_local_pack(&pack_id_for_click, cx);
                    }),
                )
                .child(pack_label),
        );
    }
    let custom_tab_label = if custom_buddies.is_empty() {
        "Custom".to_string()
    } else {
        format!("Custom ({})", custom_buddies.len())
    };
    pack_tabs = pack_tabs.child(
        div()
            .id("buddy-picker-pack-tab-custom")
            .px_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .bg(if custom_tab_selected {
                rgb(colors.bg_surface_active)
            } else {
                rgb(colors.bg_window)
            })
            .when(!custom_tab_selected, |el| {
                el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            })
            .text_xs()
            .font_weight(if custom_tab_selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if custom_tab_selected {
                rgb(colors.text_primary)
            } else {
                rgb(colors.text_secondary)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.select_buddy_picker_custom_tab(cx);
                }),
            )
            .child(custom_tab_label),
    );

    let pack_bar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_1p5()
        .child(pack_tabs)
        .when_some(selected_local_pack, |el, local_pack| {
            let local_pack_id = local_pack.id().to_string();
            let show_use_for_all =
                active_local_pack_id.as_deref() != Some(local_pack.id()) || has_any_overrides;
            el.child(if show_use_for_all {
                div()
                    .id("buddy-picker-set-active-local-pack")
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_accent))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .text_size(px(BUDDY_META_FONT_PX))
                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.apply_local_pack_to_all(&local_pack_id, cx);
                        }),
                    )
                    .child("Use for All")
                    .into_any_element()
            } else {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_size(px(BUDDY_META_FONT_PX))
                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                    .text_color(rgb(colors.text_muted))
                    .child("Active pack")
                    .into_any_element()
            })
        })
        .when(!custom_tab_selected && selected_local_pack.is_none(), |el| {
            el.child(
                if buddy_picker_show_use_for_all(selected_pack, active_pack, has_any_overrides)
                    || active_workspace_custom_id.is_some()
                    || active_local_pack_id.is_some()
                {
                    div()
                        .id("buddy-picker-set-active-pack")
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_size(px(BUDDY_META_FONT_PX))
                        .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.apply_icon_pack_to_all(selected_pack, cx);
                            }),
                        )
                        .child("Use for All")
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .text_size(px(BUDDY_META_FONT_PX))
                        .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                        .text_color(rgb(colors.text_muted))
                        .child("Active pack")
                        .into_any_element()
                },
            )
        });

    let mut grid = div().flex().flex_col().gap_1p5();
    if let Some(local_pack) = selected_local_pack {
        for chunk in local_pack.characters().chunks(BUDDY_PICKER_COLUMNS) {
            let mut row = div().w_full().flex().gap_1p5();
            for character in chunk {
                let id = character.id().to_string();
                let id_for_session = id.clone();
                let label = character.label().to_string();
                let is_selected = session_custom_buddy_id.as_deref() == Some(character.id());
                let preview_source = character
                    .preview_frame_at(BuddyPose::Typing, now_ms)
                    .and_then(|grid| buddies_state.sprites.custom_image(grid).ok())
                    .map(ImageSource::Render);
                let sprite_element = match preview_source {
                    Some(source) => img(source)
                        .size(px(BUDDY_SPRITE_LOGICAL_PX))
                        .into_any_element(),
                    None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
                };
                row = row.child(
                    div()
                        .id(SharedString::from(format!("buddy-picker-pack-char-{id}")))
                        .flex_1()
                        .min_w_0()
                        .px_1()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .border_1()
                        .border_color(if is_selected {
                            rgb(colors.border_accent)
                        } else {
                            rgb(colors.border_subtle)
                        })
                        .bg(if is_selected {
                            rgb(colors.bg_surface_active)
                        } else {
                            rgb(colors.bg_surface)
                        })
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.apply_buddy_picker_sprite(
                                    session_id,
                                    BuddySpriteCommand::CustomBuddy {
                                        id: id_for_session.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .child(sprite_element)
                        .child(
                            div()
                                .max_w_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(BUDDY_META_FONT_PX))
                                .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                                .font_weight(if is_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_selected {
                                    rgb(colors.text_primary)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .child(label),
                        ),
                );
            }
            for _ in chunk.len()..BUDDY_PICKER_COLUMNS {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
    } else if custom_tab_selected {
        if custom_buddies.is_empty() {
            grid = grid.child(
                div()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(colors.bg_window))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("No custom Buddies saved yet. Create one via MCP `create_buddy_sprite` or `owo-mux ctl buddies create`."),
            );
        } else {
            for chunk in custom_buddies.chunks(BUDDY_PICKER_COLUMNS) {
                let mut row = div().w_full().flex().gap_1p5();
                for character in chunk {
                    let id = character.id().to_string();
                    let id_for_session = id.clone();
                    let id_for_all = id.clone();
                    let label = character.label().to_string();
                    let is_selected = session_custom_buddy_id.as_deref() == Some(character.id());
                    let is_all_active =
                        active_workspace_custom_id.as_deref() == Some(character.id());
                    let preview_source = character
                        .preview_frame_at(BuddyPose::Typing, now_ms)
                        .and_then(|grid| buddies_state.sprites.custom_image(grid).ok())
                        .map(ImageSource::Render);
                    let sprite_element = match preview_source {
                        Some(source) => img(source)
                            .size(px(BUDDY_SPRITE_LOGICAL_PX))
                            .into_any_element(),
                        None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
                    };
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("buddy-picker-custom-{id}")))
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .py_1p5()
                            .rounded_md()
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .border_1()
                            .border_color(if is_selected {
                                rgb(colors.border_accent)
                            } else {
                                rgb(colors.border_subtle)
                            })
                            .bg(if is_selected {
                                rgb(colors.bg_surface_active)
                            } else {
                                rgb(colors.bg_surface)
                            })
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.apply_buddy_picker_sprite(
                                        session_id,
                                        BuddySpriteCommand::CustomBuddy {
                                            id: id_for_session.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .child(sprite_element)
                            .child(
                                div()
                                    .max_w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(BUDDY_META_FONT_PX))
                                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                                    .font_weight(if is_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_selected {
                                        rgb(colors.text_primary)
                                    } else {
                                        rgb(colors.text_secondary)
                                    })
                                    .child(label),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("buddy-picker-custom-all-{id}")))
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(if is_all_active {
                                        rgb(colors.accent_primary)
                                    } else {
                                        rgb(colors.bg_window)
                                    })
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .text_size(px(BUDDY_META_FONT_PX))
                                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                                    .text_color(if is_all_active {
                                        rgb(colors.text_primary)
                                    } else {
                                        rgb(colors.text_muted)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            shell.apply_custom_buddy_to_all(&id_for_all, window, cx);
                                        }),
                                    )
                                    .child(if is_all_active { "All ✓" } else { "All" }),
                            ),
                    );
                }
                for _ in chunk.len()..BUDDY_PICKER_COLUMNS {
                    row = row.child(div().flex_1().min_w_0());
                }
                grid = grid.child(row);
            }
        }
    } else {
        if selected_pack == IconPackId::Agent {
        if active_pack == IconPackId::Agent {
            let is_auto_active = !has_override;
            let auto_icon = BuddyIconId::Agent(detected_agent);
            let auto_frame = frame_index_for_icon_at(auto_icon, BuddyPose::Typing, now_ms);
            let auto_sprite = resolve_icon_sprite_source(
                auto_icon,
                BuddyPose::Typing,
                auto_frame,
                &mut buddies_state.sprites,
            );
            let auto_sprite_el = match auto_sprite {
                Some(source) => img(source)
                    .size(px(BUDDY_SPRITE_LOGICAL_PX))
                    .into_any_element(),
                None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
            };
            grid = grid.child(
                div()
                    .id("buddy-picker-option-agent-auto-detect")
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_1()
                    .border_color(if is_auto_active {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_auto_active {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.apply_buddy_picker_sprite(
                                session_id,
                                BuddySpriteCommand::Clear,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(auto_sprite_el)
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(if is_auto_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_auto_active {
                                        rgb(colors.text_primary)
                                    } else {
                                        rgb(colors.text_secondary)
                                    })
                                    .child("Auto (Detect)"),
                            )
                            .child(
                                div()
                                    .text_size(px(BUDDY_META_FONT_PX))
                                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("Live · {}", detected_agent.label())),
                            ),
                    ),
            );
        } else {
            grid = grid.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(colors.bg_window))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_size(px(BUDDY_META_FONT_PX))
                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                    .text_color(rgb(colors.text_muted))
                    .child("Select \"Use for All\" above for live Auto (Detect), or pin an icon below."),
            );
        }
    }
    for chunk in selected_pack.icons().chunks(BUDDY_PICKER_COLUMNS) {
        let mut row = div().w_full().flex().gap_1p5();
        for &icon in chunk {
            let is_selected = if selected_pack == IconPackId::Agent {
                has_override && active_icon == Some(icon)
            } else {
                active_icon == Some(icon)
            };
            let frame_index = frame_index_for_icon_at(icon, BuddyPose::Typing, now_ms);
            let sprite_source = resolve_icon_sprite_source(
                icon,
                BuddyPose::Typing,
                frame_index,
                &mut buddies_state.sprites,
            );
            let sprite_element = match sprite_source {
                Some(source) => img(source)
                    .size(px(BUDDY_SPRITE_LOGICAL_PX))
                    .into_any_element(),
                None => div().size(px(BUDDY_SPRITE_LOGICAL_PX)).into_any_element(),
            };
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "buddy-picker-option-{}-{}",
                        icon.pack().slug(),
                        icon.slug()
                    )))
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .border_1()
                    .border_color(if is_selected {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .bg(if is_selected {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.apply_buddy_picker_sprite(
                                session_id,
                                BuddySpriteCommand::Icon(icon),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(sprite_element)
                    .child(
                        div()
                            .max_w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(BUDDY_META_FONT_PX))
                            .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_selected {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_secondary)
                            })
                            .child(icon.label()),
                    ),
            );
        }
        for _ in chunk.len()..BUDDY_PICKER_COLUMNS {
            row = row.child(div().flex_1().min_w_0());
        }
        grid = grid.child(row);
    }
    }

    div()
        .id("buddy-character-picker")
        .occlude()
        .absolute()
        .left(px(anchor.left_px))
        .top(px(anchor.top_px))
        .w(px(anchor.width_px))
        .max_h(px(anchor.max_height_px))
        .overflow_y_scroll()
        .p_3()
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_2()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("buddy-picker-header-title")
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.handle_easter_egg_header_click(cx);
                                    }),
                                )
                                .child("Choose Character"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(if has_custom_sprite {
                                    format!("{session_title} · Custom sprite active")
                                } else {
                                    session_title
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .when(has_override, |el| {
                            el.child(
                                div()
                                    .id("reset-buddy-pack-default")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(colors.bg_surface))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .hover(|style| {
                                        style
                                            .bg(rgb(colors.bg_surface_hover))
                                            .border_color(rgb(colors.border_accent))
                                    })
                                    .text_size(px(BUDDY_META_FONT_PX))
                                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            shell.apply_buddy_picker_sprite(
                                                session_id,
                                                BuddySpriteCommand::Clear,
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(reset_label),
                            )
                        })
                        .child(
                            div()
                                .id("close-buddy-character-picker")
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface))
                                        .text_color(rgb(colors.text_primary))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.dismiss_buddy_character_picker(window, cx);
                                    }),
                                )
                                .child("×"),
                        ),
                ),
        )
        .child(pack_bar)
        .child(grid)
}

/// Action triggered by clicking one of the Left Sessions Sidebar footer keybinding buttons (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarFooterAction {
    /// Toggles the multi-Host System Monitor modal (`⌘S`).
    ToggleSystemMonitor,
    /// Toggles the 4-column Tickets Kanban Board modal (`⌘B`).
    ToggleTicketsKanban,
    /// Refreshes all Sessions, Tickets, and forces a terminal redraw (`⌘R`).
    ReloadAll,
}

/// Static UI copy, element identifiers, and click action for one Left Sidebar footer control (`PROG-051`, `RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SidebarFooterControlSpec {
    /// Stable GPUI element identifier for the Expanded footer button.
    expanded_id: &'static str,
    /// Stable GPUI element identifier for the Condensed icon footer button.
    condensed_id: &'static str,
    /// Primary text label displayed in the Expanded footer button.
    label: &'static str,
    /// Compact macOS shortcut hint displayed beneath `label` in the Expanded footer button.
    shortcut_label: &'static str,
    /// Compact glyph displayed inside the Condensed square footer button.
    condensed_glyph: &'static str,
    /// Hover tooltip copy shown on both Expanded and Condensed buttons.
    tooltip: &'static str,
    /// Shell action dispatched on left click.
    action: SidebarFooterAction,
}

/// Single source of truth for the Expanded and Condensed Left Sidebar bottom keybinding dock (`System`, `Board`, `Reload`).
const SIDEBAR_FOOTER_CONTROLS: [SidebarFooterControlSpec; 3] = [
    SidebarFooterControlSpec {
        expanded_id: "sidebar-system-monitor",
        condensed_id: "condensed-system-monitor",
        label: "System",
        shortcut_label: "⌘S",
        condensed_glyph: "◈",
        tooltip: "System Monitor (⌘S)",
        action: SidebarFooterAction::ToggleSystemMonitor,
    },
    SidebarFooterControlSpec {
        expanded_id: "sidebar-kanban-board",
        condensed_id: "condensed-kanban-board",
        label: "Board",
        shortcut_label: "⌘B",
        condensed_glyph: "▦",
        tooltip: "Kanban Board (⌘B)",
        action: SidebarFooterAction::ToggleTicketsKanban,
    },
    SidebarFooterControlSpec {
        expanded_id: "sidebar-reload-all",
        condensed_id: "condensed-reload-all",
        label: "Reload",
        shortcut_label: "⌘R",
        condensed_glyph: "↻",
        tooltip: "Reload (⌘R)",
        action: SidebarFooterAction::ReloadAll,
    },
];

/// Dispatches a clicked Left Sidebar footer control action to `shell` (`RULE-027`).
fn dispatch_sidebar_footer_action(
    shell: &mut CockpitShell,
    action: SidebarFooterAction,
    window: &mut gpui::Window,
    cx: &mut Context<CockpitShell>,
) {
    match action {
        SidebarFooterAction::ToggleSystemMonitor => shell.toggle_system_monitor(window, cx),
        SidebarFooterAction::ToggleTicketsKanban => shell.toggle_tickets_kanban(window, cx),
        SidebarFooterAction::ReloadAll => shell.refresh_all_and_redraw_terminal(cx),
    }
}

/// Renders the Expanded Left Sidebar bottom footer keybinding dock (`System ⌘S`, `Board ⌘B`, `Reload ⌘R`).
pub(super) fn render_sidebar_footer_controls(
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let mut row = div()
        .flex_shrink_0()
        .px_2p5()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5();

    for control in SIDEBAR_FOOTER_CONTROLS {
        let action = control.action;
        row = row.child(
            div()
                .id(control.expanded_id)
                .flex_1()
                .min_w_0()
                .px_1p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_0p5()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .tooltip(simple_tooltip_builder(control.tooltip, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        dispatch_sidebar_footer_action(shell, action, window, cx);
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(control.label),
                )
                .child(
                    div()
                        .text_size(px(theme::SIDEBAR_META_FONT_PX))
                        .line_height(px(theme::SIDEBAR_META_LINE_HEIGHT_PX))
                        .text_color(rgb(colors.text_muted))
                        .child(control.shortcut_label),
                ),
        );
    }

    row
}

/// Formats the hover tooltip for the Condensed rail unread attention badge (`"{N} waiting — click to jump"`).
fn condensed_unread_attention_tooltip(unread_count: usize) -> String {
    format!("{unread_count} waiting — click to jump")
}

/// Computes the WCAG-contrasting foreground text color for the Condensed unread attention badge.
fn condensed_unread_attention_text_color(colors: ThemeColors) -> u32 {
    theme::contrasting_foreground_for_bg(colors.status_attention)
}

/// Renders compact icon-only footer controls for the 60 px Condensed Sessions rail:
/// optional unread attention jump badge and stacked `System (⌘S)`, `Board (⌘B)`, and `Reload (⌘R)` icon buttons.
pub(super) fn render_condensed_sidebar_footer_controls(
    controller: &CockpitController,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let unread_count = controller.unread_attention_count();

    let mut stack = div()
        .flex_shrink_0()
        .w_full()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .when(unread_count > 0, |el| {
            el.child(
                div()
                    .id("condensed-unread-attention-badge")
                    .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(colors.status_attention))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(condensed_unread_attention_text_color(colors)))
                    .hover(|style| style.opacity(CONDENSED_BADGE_HOVER_OPACITY))
                    .tooltip(simple_tooltip_builder(
                        condensed_unread_attention_tooltip(unread_count),
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.jump_next_attention_session(window, cx);
                        }),
                    )
                    .child(format!("{unread_count}")),
            )
        });

    for control in SIDEBAR_FOOTER_CONTROLS {
        let action = control.action;
        stack = stack.child(
            div()
                .id(control.condensed_id)
                .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .tooltip(simple_tooltip_builder(control.tooltip, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        dispatch_sidebar_footer_action(shell, action, window, cx);
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(control.condensed_glyph),
                ),
        );
    }

    stack
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        BuddyIconId, BuddyPose, BuddySpecies, BuddySpriteCommand, CockpitController,
        DetectedAgentKind, Host, HostId, IconPackId, PanelSlot, SessionStatus, StandardBuddy,
        TYPING_FRAME_DURATION_MS, ThemeColors, ThemePreset,
    };

    use super::{
        BUDDY_PICKER_ESTIMATED_HEIGHT_PX, BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX,
        BUDDY_PICKER_WIDTH_PX, BuddiesSliverState, BuddyCharacterPickerState,
        BuddyCharacterPickerViewport, SIDEBAR_FOOTER_CONTROLS, SIDEBAR_POPOVER_EDGE_MARGIN_PX,
        SIDEBAR_POPOVER_HORIZONTAL_GAP_PX, SidebarFooterAction, active_builtin_icon_for_session,
        apply_buddy_picker_sprite, buddy_character_picker_anchor, buddy_picker_reset_label,
        buddy_picker_show_use_for_all, condensed_unread_attention_text_color,
        condensed_unread_attention_tooltip, has_any_live_sprite_overrides,
        select_buddy_picker_pack, should_poll_inline_buddies, toggle_buddy_character_picker,
    };
    use crate::theme;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Compact desktop window width in logical pixels (must fit the full un-clamped popover beside the Sidebar).
    const COMPACT_WINDOW_WIDTH_PX: f32 = 800.0;
    /// Narrow tiled window width in logical pixels where the popover must shift left without shrinking.
    const NARROW_WINDOW_WIDTH_PX: f32 = 520.0;
    /// Very narrow window width in logical pixels where the popover must both shift left and shrink width.
    const TINY_WINDOW_WIDTH_PX: f32 = 320.0;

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

        assert!(!should_poll_inline_buddies(&controller, true, false));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, None, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS
        ));

        let session_id =
            controller.create_session(&HostId::new("local"), "zsh".to_string(), None)?;
        assert!(should_poll_inline_buddies(&controller, true, false));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, None, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS - 1
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS
        ));

        assert!(
            controller
                .set_panel_visible(PanelSlot::Sidebar, false)
                .is_err()
        );
        assert!(controller.is_panel_visible(PanelSlot::Sidebar));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true, false));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 2
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 3
        ));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, true)?;
        assert!(!should_poll_inline_buddies(&controller, false, false));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            false,
            None,
            TYPING_FRAME_DURATION_MS * 4
        ));

        assert!(should_poll_inline_buddies(&controller, true, false));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 6
        ));

        buddies
            .controller
            .set_custom_sprite(session_id, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 6
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 7
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 8
        ));

        buddies
            .controller
            .set_note(session_id, Some("fixing #29".to_string()))?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 8
        ));
        buddies
            .controller
            .set_species_override(session_id, BuddySpecies::Clack);
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 8
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 9
        ));

        controller.close_session(session_id)?;
        assert!(!should_poll_inline_buddies(&controller, true, false));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 10
        ));
        Ok(())
    }

    #[test]
    fn condensed_unread_attention_badge_uses_wcag_contrasting_foreground_for_custom_colors() {
        let light_attention = ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0xFDE047));
        assert_eq!(
            condensed_unread_attention_text_color(light_attention),
            theme::contrasting_foreground_for_bg(light_attention.status_attention)
        );
        assert_eq!(
            condensed_unread_attention_text_color(light_attention),
            0x0F172A
        );

        let dark_attention = ThemeColors::resolve(ThemePreset::Midnight, Some(0x1E3A8A));
        assert_eq!(
            condensed_unread_attention_text_color(dark_attention),
            theme::contrasting_foreground_for_bg(dark_attention.status_attention)
        );
        assert_eq!(
            condensed_unread_attention_text_color(dark_attention),
            0xFFFFFF
        );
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
    fn sidebar_footer_exposes_system_board_and_reload_controls_without_ambient_or_hide_panel_chrome()
    {
        let labels: Vec<&str> = SIDEBAR_FOOTER_CONTROLS.iter().map(|c| c.label).collect();
        let shortcuts: Vec<&str> = SIDEBAR_FOOTER_CONTROLS
            .iter()
            .map(|c| c.shortcut_label)
            .collect();
        let actions: Vec<SidebarFooterAction> =
            SIDEBAR_FOOTER_CONTROLS.iter().map(|c| c.action).collect();

        assert_eq!(labels, vec!["System", "Board", "Reload"]);
        assert_eq!(shortcuts, vec!["⌘S", "⌘B", "⌘R"]);
        assert_eq!(
            actions,
            vec![
                SidebarFooterAction::ToggleSystemMonitor,
                SidebarFooterAction::ToggleTicketsKanban,
                SidebarFooterAction::ReloadAll,
            ]
        );

        assert_eq!(
            SIDEBAR_FOOTER_CONTROLS[0].expanded_id,
            "sidebar-system-monitor"
        );
        assert_eq!(
            SIDEBAR_FOOTER_CONTROLS[0].condensed_id,
            "condensed-system-monitor"
        );
        assert_eq!(SIDEBAR_FOOTER_CONTROLS[0].tooltip, "System Monitor (⌘S)");

        assert_eq!(
            SIDEBAR_FOOTER_CONTROLS[1].expanded_id,
            "sidebar-kanban-board"
        );
        assert_eq!(
            SIDEBAR_FOOTER_CONTROLS[1].condensed_id,
            "condensed-kanban-board"
        );
        assert_eq!(SIDEBAR_FOOTER_CONTROLS[1].tooltip, "Kanban Board (⌘B)");

        assert_eq!(SIDEBAR_FOOTER_CONTROLS[2].expanded_id, "sidebar-reload-all");
        assert_eq!(
            SIDEBAR_FOOTER_CONTROLS[2].condensed_id,
            "condensed-reload-all"
        );
        assert_eq!(SIDEBAR_FOOTER_CONTROLS[2].condensed_glyph, "↻");
        assert_eq!(SIDEBAR_FOOTER_CONTROLS[2].tooltip, "Reload (⌘R)");

        for control in SIDEBAR_FOOTER_CONTROLS {
            assert!(!control.condensed_glyph.is_empty());
            assert!(!control.label.contains("Ambient"));
            assert!(!control.label.contains("Hide Panel"));
            assert!(!control.label.contains("Show Panel"));
        }
    }

    #[test]
    fn next_frame_deadline_returns_none_when_occluded_hidden_or_empty_and_exact_boundary_when_active()
    -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let buddies = BuddiesSliverState::new();

        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, true, None, 100),
            None
        );

        let running_id =
            controller.create_session(&HostId::new("local"), "active run".to_string(), None)?;
        controller.set_session_status(running_id, SessionStatus::Running)?;

        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, false, None, 100),
            None
        );

        let visible_deadline = buddies.next_frame_deadline_ms(&controller, true, None, 100);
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
        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, true, None, 100),
            None
        );
        let picker = Some(BuddyCharacterPickerState {
            session_id: running_id,
            anchor_y_px: 120.0,
            selected_pack: IconPackId::OwOStandard,
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });
        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, true, picker.as_ref(), 100),
            Some(TYPING_FRAME_DURATION_MS)
        );
        Ok(())
    }

    #[test]
    fn buddy_character_picker_anchors_beside_sidebar_and_clamps_both_axes() {
        let preferred_left = theme::SIDEBAR_WIDTH_PX + SIDEBAR_POPOVER_HORIZONTAL_GAP_PX;
        let margin = SIDEBAR_POPOVER_EDGE_MARGIN_PX;
        let default_viewport = BuddyCharacterPickerViewport {
            width_px: theme::DEFAULT_WINDOW_WIDTH_PX,
            height_px: theme::DEFAULT_WINDOW_HEIGHT_PX,
            sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
            ambient_visible: false,
            artifact_right_inset_px: 0.0,
        };

        let condensed_left = theme::SIDEBAR_CONDENSED_WIDTH_PX + SIDEBAR_POPOVER_HORIZONTAL_GAP_PX;
        let condensed_picker = buddy_character_picker_anchor(
            120.0,
            BuddyCharacterPickerViewport {
                sidebar_width_px: theme::SIDEBAR_CONDENSED_WIDTH_PX,
                ..default_viewport
            },
        );
        assert_eq!(condensed_picker.left_px, condensed_left);
        assert_eq!(condensed_picker.left_px, 68.0);
        assert_eq!(condensed_picker.width_px, BUDDY_PICKER_WIDTH_PX);

        let condensed_clamp_boundary = condensed_left + BUDDY_PICKER_WIDTH_PX + margin;
        let condensed_at_boundary = buddy_character_picker_anchor(
            120.0,
            BuddyCharacterPickerViewport {
                width_px: condensed_clamp_boundary,
                sidebar_width_px: theme::SIDEBAR_CONDENSED_WIDTH_PX,
                ..default_viewport
            },
        );
        assert_eq!(condensed_at_boundary.left_px, condensed_left);
        assert_eq!(condensed_at_boundary.width_px, BUDDY_PICKER_WIDTH_PX);

        let condensed_just_below = buddy_character_picker_anchor(
            120.0,
            BuddyCharacterPickerViewport {
                width_px: condensed_clamp_boundary - 1.0,
                sidebar_width_px: theme::SIDEBAR_CONDENSED_WIDTH_PX,
                ..default_viewport
            },
        );
        assert_eq!(condensed_just_below.left_px, condensed_left - 1.0);
        assert_eq!(condensed_just_below.width_px, BUDDY_PICKER_WIDTH_PX);

        for invalid_sidebar in [f32::NAN, -10.0] {
            let sanitized_picker = buddy_character_picker_anchor(
                120.0,
                BuddyCharacterPickerViewport {
                    sidebar_width_px: invalid_sidebar,
                    ..default_viewport
                },
            );
            assert_eq!(sanitized_picker.left_px, SIDEBAR_POPOVER_HORIZONTAL_GAP_PX);
            assert_eq!(sanitized_picker.width_px, BUDDY_PICKER_WIDTH_PX);
        }

        let top_boundary_y = margin + BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX;
        let top_exact = buddy_character_picker_anchor(top_boundary_y, default_viewport);
        assert_eq!(top_exact.left_px, preferred_left);
        assert_eq!(top_exact.top_px, margin);
        assert_eq!(top_exact.width_px, BUDDY_PICKER_WIDTH_PX);
        assert_eq!(
            top_exact.max_height_px,
            theme::DEFAULT_WINDOW_HEIGHT_PX - 2.0 * margin
        );

        let top_above = buddy_character_picker_anchor(top_boundary_y + 1.0, default_viewport);
        assert_eq!(top_above.top_px, margin + 1.0);
        assert_eq!(
            top_above.max_height_px,
            theme::DEFAULT_WINDOW_HEIGHT_PX - (margin + 1.0) - margin
        );

        let top_below = buddy_character_picker_anchor(top_boundary_y - 1.0, default_viewport);
        assert_eq!(top_below.top_px, margin);

        let max_top = theme::DEFAULT_WINDOW_HEIGHT_PX - BUDDY_PICKER_ESTIMATED_HEIGHT_PX - margin;
        let bottom_boundary_y = max_top + BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX;
        let bottom_exact = buddy_character_picker_anchor(bottom_boundary_y, default_viewport);
        assert_eq!(bottom_exact.top_px, max_top);
        assert_eq!(bottom_exact.max_height_px, BUDDY_PICKER_ESTIMATED_HEIGHT_PX);
        assert_eq!(
            bottom_exact.top_px + bottom_exact.max_height_px + margin,
            theme::DEFAULT_WINDOW_HEIGHT_PX
        );

        let bottom_past = buddy_character_picker_anchor(bottom_boundary_y + 1.0, default_viewport);
        assert_eq!(bottom_past.top_px, max_top);
        assert_eq!(bottom_past.max_height_px, BUDDY_PICKER_ESTIMATED_HEIGHT_PX);

        let ambient_viewport = BuddyCharacterPickerViewport {
            ambient_visible: true,
            ..default_viewport
        };
        let ambient_top = buddy_character_picker_anchor(10.0, ambient_viewport);
        assert_eq!(ambient_top.top_px, theme::AMBIENT_SLIVER_HEIGHT_PX + margin);

        let artifact_viewport = BuddyCharacterPickerViewport {
            width_px: COMPACT_WINDOW_WIDTH_PX,
            height_px: theme::DEFAULT_WINDOW_HEIGHT_PX,
            sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
            ambient_visible: false,
            artifact_right_inset_px: theme::ARTIFACT_PANEL_WIDTH_PX,
        };
        let artifact_anchor = buddy_character_picker_anchor(120.0, artifact_viewport);
        assert!(
            artifact_anchor.left_px + artifact_anchor.width_px + margin
                <= COMPACT_WINDOW_WIDTH_PX - theme::ARTIFACT_PANEL_WIDTH_PX
        );

        let narrow_viewport = BuddyCharacterPickerViewport {
            width_px: NARROW_WINDOW_WIDTH_PX,
            height_px: 600.0,
            sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
            ambient_visible: false,
            artifact_right_inset_px: 0.0,
        };
        let narrow_anchor = buddy_character_picker_anchor(120.0, narrow_viewport);
        assert_eq!(narrow_anchor.width_px, BUDDY_PICKER_WIDTH_PX);
        assert_eq!(
            narrow_anchor.left_px,
            NARROW_WINDOW_WIDTH_PX - BUDDY_PICKER_WIDTH_PX - margin
        );

        let short_boundary_h = BUDDY_PICKER_ESTIMATED_HEIGHT_PX + 2.0 * margin;
        let short_exact = buddy_character_picker_anchor(
            120.0,
            BuddyCharacterPickerViewport {
                width_px: theme::DEFAULT_WINDOW_WIDTH_PX,
                height_px: short_boundary_h,
                sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
                ambient_visible: false,
                artifact_right_inset_px: 0.0,
            },
        );
        assert_eq!(short_exact.top_px, margin);
        assert_eq!(short_exact.max_height_px, BUDDY_PICKER_ESTIMATED_HEIGHT_PX);

        let short_below = buddy_character_picker_anchor(
            120.0,
            BuddyCharacterPickerViewport {
                width_px: TINY_WINDOW_WIDTH_PX,
                height_px: short_boundary_h - 1.0,
                sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
                ambient_visible: false,
                artifact_right_inset_px: 0.0,
            },
        );
        assert_eq!(short_below.left_px, margin);
        assert_eq!(short_below.width_px, TINY_WINDOW_WIDTH_PX - 2.0 * margin);
        assert_eq!(short_below.top_px, margin);
        assert_eq!(
            short_below.max_height_px,
            BUDDY_PICKER_ESTIMATED_HEIGHT_PX - 1.0
        );

        let tiny_positive = buddy_character_picker_anchor(
            4.0,
            BuddyCharacterPickerViewport {
                width_px: 12.0,
                height_px: 12.0,
                sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
                ambient_visible: false,
                artifact_right_inset_px: 0.0,
            },
        );
        assert_eq!(tiny_positive.left_px, 0.0);
        assert_eq!(tiny_positive.width_px, 12.0);
        assert!(tiny_positive.top_px + tiny_positive.max_height_px <= 12.0);

        let nan_anchor = buddy_character_picker_anchor(
            f32::NAN,
            BuddyCharacterPickerViewport {
                width_px: f32::NAN,
                height_px: f32::INFINITY,
                sidebar_width_px: theme::SIDEBAR_WIDTH_PX,
                ambient_visible: false,
                artifact_right_inset_px: f32::NAN,
            },
        );
        assert_eq!(nan_anchor.left_px, preferred_left);
        assert_eq!(nan_anchor.top_px, margin);
        assert_eq!(nan_anchor.width_px, BUDDY_PICKER_WIDTH_PX);
        assert_eq!(nan_anchor.max_height_px, BUDDY_PICKER_ESTIMATED_HEIGHT_PX);
    }

    #[test]
    fn condensed_footer_tooltips_include_waiting_count_and_footer_shortcuts() {
        assert_eq!(
            condensed_unread_attention_tooltip(3),
            "3 waiting — click to jump"
        );
        let tooltips: Vec<&str> = SIDEBAR_FOOTER_CONTROLS.iter().map(|c| c.tooltip).collect();
        assert_eq!(
            tooltips,
            vec!["System Monitor (⌘S)", "Kanban Board (⌘B)", "Reload (⌘R)"]
        );
        assert_eq!(SIDEBAR_FOOTER_CONTROLS[2].condensed_glyph, "↻");
    }

    #[test]
    fn buddy_character_picker_state_transitions_and_all_8_characters_selection() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();
        let s1 = controller.create_session(&HostId::new("local"), "one".to_string(), None)?;
        let s2 = controller.create_session(&HostId::new("devbox"), "two".to_string(), None)?;

        assert_eq!(BuddySpecies::ALL.len(), 8);
        let mut picker: Option<BuddyCharacterPickerState> = None;

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            140.0,
            IconPackId::OwOStandard
        ));
        assert_eq!(
            picker,
            Some(BuddyCharacterPickerState {
                session_id: s1,
                anchor_y_px: 140.0,
                selected_pack: IconPackId::OwOStandard,
                custom_tab_selected: false,
                selected_local_pack_id: None,
            })
        );

        assert!(!toggle_buddy_character_picker(
            &mut picker,
            s1,
            140.0,
            IconPackId::OwOStandard
        ));
        assert_eq!(picker, None);

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            120.0,
            IconPackId::OwOStandard
        ));
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s2,
            220.0,
            IconPackId::Agent
        ));
        assert_eq!(
            picker,
            Some(BuddyCharacterPickerState {
                session_id: s2,
                anchor_y_px: 220.0,
                selected_pack: IconPackId::Agent,
                custom_tab_selected: false,
                selected_local_pack_id: None,
            })
        );

        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::OwOStandard(BuddySpecies::Pincer))
        );
        buddies
            .controller
            .set_custom_sprite(s1, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            None
        );

        for &species in &BuddySpecies::ALL {
            let icon = BuddyIconId::OwOStandard(species);
            assert!(toggle_buddy_character_picker(
                &mut picker,
                s1,
                160.0,
                IconPackId::OwOStandard
            ));
            apply_buddy_picker_sprite(
                &controller,
                &mut buddies.controller,
                &mut picker,
                s1,
                BuddySpriteCommand::Icon(icon),
            )?;
            assert_eq!(picker, None);
            assert_eq!(
                active_builtin_icon_for_session(&controller, &buddies.controller, s1),
                Some(icon)
            );
            let projected = buddies.controller.project_buddies(&controller, 0);
            assert_eq!(projected[0].species, species);
            assert_eq!(projected[0].custom_sprite, None);
            assert!(!species.label().is_empty());

            let frame_index = owo_mux_core::frame_index_at(species, BuddyPose::Typing, 250);
            let image = buddies
                .sprites
                .builtin_image(species, BuddyPose::Typing, frame_index)?;
            assert_eq!(image.frame_count(), 1);
            assert_eq!(
                image.size(0),
                gpui::size(gpui::DevicePixels(64), gpui::DevicePixels(64))
            );
            assert_eq!(image.as_bytes(0).map(<[u8]>::len), Some(64 * 64 * 4));
        }

        let icon_before_error =
            active_builtin_icon_for_session(&controller, &buddies.controller, s1);
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            160.0,
            IconPackId::OwOStandard
        ));
        let missing_id = owo_mux_core::SessionId::new(999);
        let err = apply_buddy_picker_sprite(
            &controller,
            &mut buddies.controller,
            &mut picker,
            missing_id,
            BuddySpriteCommand::Icon(BuddyIconId::OwOStandard(BuddySpecies::Wisp)),
        );
        assert_eq!(
            err.err(),
            Some(owo_mux_core::ControlError::Core(
                owo_mux_core::CoreError::UnknownSession(missing_id)
            ))
        );
        assert_eq!(picker, None);
        assert!(!buddies.controller.has_customization(missing_id));
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            icon_before_error
        );
        Ok(())
    }

    #[test]
    fn buddy_character_picker_selection_persists_all_8_owo_characters_across_restart() -> TestResult
    {
        for &species in &BuddySpecies::ALL {
            let terminal_size = owo_mux_core::TerminalSize::new(80, 24, 8, 16)?;
            let mut runtime = owo_mux_core::CockpitRuntime::new(
                Host::local(HostId::new("local"), "Local"),
                owo_mux_core::SimSessionBackend::new(),
                terminal_size,
                |size| Ok(owo_mux_core::SimTerminalBackend::new(size)),
            );
            let mut buddies = BuddiesSliverState::new();
            let s1 = runtime.spawn_local_session("dev".to_string(), None)?;
            let mut picker = Some(BuddyCharacterPickerState {
                session_id: s1,
                anchor_y_px: 100.0,
                selected_pack: IconPackId::OwOStandard,
                custom_tab_selected: false,
                selected_local_pack_id: None,
            });
            apply_buddy_picker_sprite(
                runtime.controller(),
                &mut buddies.controller,
                &mut picker,
                s1,
                BuddySpriteCommand::Icon(BuddyIconId::OwOStandard(species)),
            )?;

            let persisted = owo_mux_core::capture_persisted_sessions(
                runtime.controller(),
                &buddies.controller,
                &[],
                |_| None,
            );
            let encoded = owo_mux_core::serialize_sessions_state(&persisted);
            let decoded = owo_mux_core::parse_sessions_state(&encoded)?;
            assert_eq!(decoded.sessions.len(), 1);
            assert_eq!(decoded.sessions[0].buddy_species, Some(species));

            let mut restored_runtime = owo_mux_core::CockpitRuntime::new(
                Host::local(HostId::new("local"), "Local"),
                owo_mux_core::SimSessionBackend::new(),
                terminal_size,
                |size| Ok(owo_mux_core::SimTerminalBackend::new(size)),
            );
            let mut restored_buddies = BuddiesSliverState::new();
            let restored_id = restored_runtime.spawn_local_session("dev".to_string(), None)?;
            owo_mux_core::apply_restored_session_metadata(
                &mut restored_runtime,
                &mut restored_buddies.controller,
                restored_id,
                &decoded.sessions[0],
            )?;
            assert_eq!(
                active_builtin_icon_for_session(
                    restored_runtime.controller(),
                    &restored_buddies.controller,
                    restored_id
                ),
                Some(BuddyIconId::OwOStandard(species))
            );
        }
        Ok(())
    }

    #[test]
    fn buddy_character_picker_animates_while_open_and_pauses_when_hidden_or_inactive() -> TestResult
    {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();
        let session_id =
            controller.create_session(&HostId::new("local"), "zsh".to_string(), None)?;
        let picker = Some(BuddyCharacterPickerState {
            session_id,
            anchor_y_px: 120.0,
            selected_pack: IconPackId::OwOStandard,
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });

        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true, false));
        assert!(should_poll_inline_buddies(&controller, true, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, picker.as_ref(), 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker.as_ref(),
            TYPING_FRAME_DURATION_MS - 1
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker.as_ref(),
            TYPING_FRAME_DURATION_MS
        ));

        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            false,
            picker.as_ref(),
            TYPING_FRAME_DURATION_MS * 2
        ));

        assert!(
            controller
                .set_panel_visible(PanelSlot::Sidebar, false)
                .is_err()
        );
        controller.set_panel_visible(PanelSlot::BuddiesSliver, true)?;
        buddies
            .controller
            .set_custom_sprite(session_id, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker.as_ref(),
            TYPING_FRAME_DURATION_MS * 3
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker.as_ref(),
            TYPING_FRAME_DURATION_MS * 4
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 5
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            None,
            TYPING_FRAME_DURATION_MS * 6
        ));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        let stale_picker = Some(BuddyCharacterPickerState {
            session_id: owo_mux_core::SessionId::new(999),
            anchor_y_px: 120.0,
            selected_pack: IconPackId::OwOStandard,
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            stale_picker.as_ref(),
            TYPING_FRAME_DURATION_MS * 7
        ));
        Ok(())
    }

    #[test]
    fn multi_pack_picker_switches_tabs_selects_standard_companions_resets_pack_default_and_persists()
    -> TestResult {
        let terminal_size = owo_mux_core::TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = owo_mux_core::CockpitRuntime::new(
            Host::local(HostId::new("local"), "Local"),
            owo_mux_core::SimSessionBackend::new(),
            terminal_size,
            |size| Ok(owo_mux_core::SimTerminalBackend::new(size)),
        );
        let mut buddies = BuddiesSliverState::new();
        let s1 = runtime.spawn_local_session("dev-1".into(), None)?;
        let s2 = runtime.spawn_local_session("dev-2".into(), None)?;

        let mut picker: Option<BuddyCharacterPickerState> = None;
        assert!(!select_buddy_picker_pack(&mut picker, IconPackId::Agent));

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::OwOStandard
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            runtime.controller(),
            true,
            picker.as_ref(),
            0
        ));
        assert!(!select_buddy_picker_pack(
            &mut picker,
            IconPackId::OwOStandard
        ));
        assert!(select_buddy_picker_pack(&mut picker, IconPackId::Agent));
        assert_eq!(
            picker.as_ref().map(|p| p.selected_pack),
            Some(IconPackId::Agent)
        );
        assert!(buddies.poll_frame_changed_if_visible(
            runtime.controller(),
            true,
            picker.as_ref(),
            0
        ));
        picker = None;

        for &companion in &StandardBuddy::ALL {
            let icon = BuddyIconId::OwOStandard(companion);
            assert!(toggle_buddy_character_picker(
                &mut picker,
                s1,
                100.0,
                IconPackId::OwOStandard
            ));
            apply_buddy_picker_sprite(
                runtime.controller(),
                &mut buddies.controller,
                &mut picker,
                s1,
                BuddySpriteCommand::Icon(icon),
            )?;
            assert_eq!(picker, None);
            assert!(buddies.controller.has_sprite_override(s1));
            assert_eq!(
                active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
                Some(icon)
            );
            assert_eq!(
                active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1)
                    .and_then(BuddyIconId::as_owo_standard),
                Some(companion)
            );
            let frame_index = owo_mux_core::frame_index_for_icon_at(icon, BuddyPose::Typing, 250);
            let image = buddies
                .sprites
                .icon_image(icon, BuddyPose::Typing, frame_index)?;
            assert_eq!(
                image.size(0),
                gpui::size(gpui::DevicePixels(64), gpui::DevicePixels(64))
            );
        }

        let persisted = owo_mux_core::capture_persisted_sessions(
            runtime.controller(),
            &buddies.controller,
            &[],
            |_| None,
        );
        let decoded = owo_mux_core::parse_sessions_state(&owo_mux_core::serialize_sessions_state(
            &persisted,
        ))?;
        assert_eq!(
            decoded.sessions[0].buddy_icon,
            Some(BuddyIconId::OwOStandard(StandardBuddy::Wisp))
        );
        assert_eq!(decoded.sessions[0].buddy_species, Some(StandardBuddy::Wisp));

        let mut restored_runtime = owo_mux_core::CockpitRuntime::new(
            Host::local(HostId::new("local"), "Local"),
            owo_mux_core::SimSessionBackend::new(),
            terminal_size,
            |size| Ok(owo_mux_core::SimTerminalBackend::new(size)),
        );
        let mut restored_buddies = BuddiesSliverState::new();
        let restored_s1 = restored_runtime.spawn_local_session("dev-1".into(), None)?;
        owo_mux_core::apply_restored_session_metadata(
            &mut restored_runtime,
            &mut restored_buddies.controller,
            restored_s1,
            &decoded.sessions[0],
        )?;
        assert_eq!(
            active_builtin_icon_for_session(
                restored_runtime.controller(),
                &restored_buddies.controller,
                restored_s1
            ),
            Some(BuddyIconId::OwOStandard(StandardBuddy::Wisp))
        );

        buddies.controller.set_active_pack(IconPackId::OwOStandard);
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s2),
            Some(BuddyIconId::OwOStandard(StandardBuddy::OwoBot))
        );
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
            Some(BuddyIconId::OwOStandard(StandardBuddy::Wisp))
        );

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::OwOStandard
        ));
        apply_buddy_picker_sprite(
            runtime.controller(),
            &mut buddies.controller,
            &mut picker,
            s1,
            BuddySpriteCommand::Clear,
        )?;
        assert_eq!(picker, None);
        assert!(!buddies.controller.has_sprite_override(s1));
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
            Some(BuddyIconId::OwOStandard(StandardBuddy::Pincer))
        );

        let missing_id = owo_mux_core::SessionId::new(999);
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::OwOStandard
        ));
        assert_eq!(
            apply_buddy_picker_sprite(
                runtime.controller(),
                &mut buddies.controller,
                &mut picker,
                missing_id,
                BuddySpriteCommand::Clear,
            )
            .err(),
            Some(owo_mux_core::ControlError::Core(
                owo_mux_core::CoreError::UnknownSession(missing_id)
            ))
        );
        assert_eq!(picker, None);

        buddies.controller.set_active_pack(IconPackId::Agent);
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
            Some(BuddyIconId::Agent(DetectedAgentKind::Shell))
        );
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s2),
            Some(BuddyIconId::Agent(DetectedAgentKind::Shell))
        );
        Ok(())
    }

    #[test]
    fn agent_pack_picker_auto_detect_label_pin_and_unpin_return_to_live_detection()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(buddy_picker_reset_label(IconPackId::Agent), "Auto (Detect)");
        assert_eq!(
            buddy_picker_reset_label(IconPackId::OwOStandard),
            "Pack Default"
        );

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let s1 = controller.create_session(&HostId::new("local"), "agent-dev".into(), None)?;
        controller.set_session_detected_agent(s1, DetectedAgentKind::ClaudeCode)?;

        let mut buddies = BuddiesSliverState::new();
        buddies.controller.set_active_pack(IconPackId::Agent);
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::Agent(DetectedAgentKind::ClaudeCode))
        );

        let mut picker = None;
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            120.0,
            IconPackId::Agent
        ));
        apply_buddy_picker_sprite(
            &controller,
            &mut buddies.controller,
            &mut picker,
            s1,
            BuddySpriteCommand::Icon(BuddyIconId::Agent(DetectedAgentKind::Codex)),
        )?;
        assert_eq!(picker, None);
        assert!(buddies.controller.has_sprite_override(s1));
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::Agent(DetectedAgentKind::Codex))
        );

        controller.set_session_detected_agent(s1, DetectedAgentKind::GeminiAntigravity)?;
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::Agent(DetectedAgentKind::Codex))
        );

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            120.0,
            IconPackId::Agent
        ));
        apply_buddy_picker_sprite(
            &controller,
            &mut buddies.controller,
            &mut picker,
            s1,
            BuddySpriteCommand::Clear,
        )?;
        assert!(!buddies.controller.has_sprite_override(s1));
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::Agent(DetectedAgentKind::GeminiAntigravity))
        );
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
            buddies.next_frame_deadline_ms_with_kanban(&controller, true, None, false, 100),
            None
        );
        assert!(!buddies.poll_frame_changed_if_visible_with_kanban(
            &controller,
            true,
            None,
            false,
            100,
        ));

        let expected = buddies.controller.next_frame_deadline_ms(&controller, 100);
        assert!(expected.is_some());
        assert_eq!(
            buddies.next_frame_deadline_ms_with_kanban(&controller, true, None, true, 100),
            expected
        );
        assert!(buddies.poll_frame_changed_if_visible_with_kanban(
            &controller,
            true,
            None,
            true,
            100,
        ));

        assert_eq!(
            buddies.next_frame_deadline_ms_with_kanban(&controller, false, None, true, 100),
            None
        );
        assert!(!buddies.poll_frame_changed_if_visible_with_kanban(
            &controller,
            false,
            None,
            true,
            250,
        ));
        Ok(())
    }

    #[test]
    fn owo_standard_picker_shows_all_8_characters_and_use_for_all_visibility_tracks_overrides() {
        let icons = IconPackId::OwOStandard.icons();
        assert_eq!(icons.len(), 8);
        assert_eq!(icons[0], BuddyIconId::OwOStandard(StandardBuddy::Pincer));

        let strip = crate::settings_window::pack_preview_strip(IconPackId::OwOStandard);
        assert_eq!(strip.icons.len(), 8);
        assert_eq!(strip.overflow_count, 0);

        assert!(buddy_picker_show_use_for_all(
            IconPackId::Agent,
            IconPackId::OwOStandard,
            false
        ));
        assert!(buddy_picker_show_use_for_all(
            IconPackId::Agent,
            IconPackId::OwOStandard,
            true
        ));
        assert!(buddy_picker_show_use_for_all(
            IconPackId::OwOStandard,
            IconPackId::OwOStandard,
            true
        ));
        assert!(!buddy_picker_show_use_for_all(
            IconPackId::OwOStandard,
            IconPackId::OwOStandard,
            false
        ));
    }

    #[test]
    fn has_any_live_sprite_overrides_ignores_closed_unpruned_sessions() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
        let mut buddies = BuddiesSliverState::new();
        assert!(!has_any_live_sprite_overrides(
            &controller,
            &buddies.controller
        ));

        buddies
            .controller
            .set_species_override(s1, BuddySpecies::Spark);
        assert!(has_any_live_sprite_overrides(
            &controller,
            &buddies.controller
        ));

        controller.close_session(s1)?;
        assert!(!has_any_live_sprite_overrides(
            &controller,
            &buddies.controller
        ));
        Ok(())
    }

    #[test]
    fn picker_supports_custom_tab_switching_and_custom_character_assignment() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let s1 = controller.create_session(&HostId::new("local"), "custom".into(), None)?;
        let mut buddies = BuddiesSliverState::new();
        let mut picker: Option<BuddyCharacterPickerState> = None;

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            120.0,
            IconPackId::OwOStandard,
        ));
        assert!(super::select_buddy_picker_custom_tab(&mut picker));
        assert!(
            picker
                .as_ref()
                .is_some_and(|state| state.custom_tab_selected)
        );
        assert!(select_buddy_picker_pack(&mut picker, IconPackId::Agent));
        assert!(
            picker
                .as_ref()
                .is_some_and(|state| !state.custom_tab_selected)
        );

        let grid = owo_mux_core::CustomSpriteGrid::new(2, 2, vec![255; 16])?;
        let character = std::sync::Arc::new(owo_mux_core::CustomBuddyCharacter::new(
            "pixel_fox".into(),
            "Pixel Fox".into(),
            vec![grid],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ));
        buddies
            .controller
            .set_custom_character_override(s1, std::sync::Arc::clone(&character));
        assert_eq!(
            buddies
                .controller
                .project_buddies(&controller, 0)
                .into_iter()
                .find(|view| view.session_id == s1)
                .and_then(|view| view.custom_buddy_id),
            Some("pixel_fox".into())
        );

        assert!(super::select_buddy_picker_local_pack(
            &mut picker,
            "retro-pack"
        ));
        assert!(!super::select_buddy_picker_local_pack(
            &mut picker,
            "retro-pack"
        ));
        assert_eq!(
            picker
                .as_ref()
                .and_then(|state| state.selected_local_pack_id.as_deref()),
            Some("retro-pack")
        );
        assert!(
            picker
                .as_ref()
                .is_some_and(|state| !state.custom_tab_selected)
        );
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, picker.as_ref(), 0));
        assert!(select_buddy_picker_pack(&mut picker, IconPackId::OwOStandard));
        assert_eq!(
            picker
                .as_ref()
                .and_then(|state| state.selected_local_pack_id.as_deref()),
            None
        );
        Ok(())
    }
}
