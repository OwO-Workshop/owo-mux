use code_buddy_core::{
    BuddyIconId, BuddyPose, BuddySpriteCommand, BuddyStateController, BuddyViewState,
    CockpitController, ControlError, DetectedAgentKind, IconPackId, PanelSlot, RightDrawerTab,
    SessionId, TYPING_FRAME_DURATION_MS, ThemeColors, apply_buddy_sprite_command,
    frame_index_for_icon_at,
};
use gpui::{
    Context, FontWeight, ImageSource, MouseButton, SharedString, div, img, prelude::*, px, rgb,
};

use crate::buddy_sprites::{BUDDY_SPRITE_LOGICAL_PX, BuddySpriteAtlas};
use crate::cockpit_shell::CockpitShell;
use crate::panels::{AmbientFooterProps, simple_tooltip_builder};
use crate::theme;

/// Number of character columns in the floating Buddy character picker grid (4 columns lay out all 8 Fitness Frenzy and Code Buddy Standard characters across 2 compact rows).
const BUDDY_PICKER_COLUMNS: usize = 4;
/// Width in logical pixels of the floating Buddy character picker (fits 4 animated Buddy columns comfortably).
const BUDDY_PICKER_WIDTH_PX: f32 = 344.0;
/// Conservative logical height in pixels of the multi-pack Buddy character picker (3 pack tabs + wrap headroom + up to 4 rows of 4 sprites for future packs).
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
/// Logical width in pixels of the miniature split-pane icon inside the Condensed Right Drawer footer toggle (14 px mirrors a 14:10 desktop window proportion while fitting cleanly inside the 44 px pill).
const CONDENSED_DRAWER_ICON_WIDTH_PX: f32 = 14.0;
/// Logical height in pixels of the miniature split-pane icon inside the Condensed Right Drawer footer toggle (10 px aligns with adjacent `text_xs` glyphs so stacked footer controls share a uniform row height).
const CONDENSED_DRAWER_ICON_HEIGHT_PX: f32 = 10.0;
/// Logical width in pixels of the right pane segment inside the miniature split-pane drawer icon (5 px shows an approximate one-third right drawer with a crisp 1 px divider and 3 px fill at 1×/2×).
const CONDENSED_DRAWER_ICON_PANE_WIDTH_PX: f32 = 5.0;
/// Hover opacity applied to the Condensed unread attention pill so GPUI 0.2.2 refreshes tooltip dismissal on mouse-leave.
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
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BuddyCharacterPickerState {
    /// Target Session whose Buddy character will be updated on selection.
    pub(crate) session_id: SessionId,
    /// Window-relative vertical click coordinate in logical pixels used to align the popover beside the clicked row.
    pub(crate) anchor_y_px: f32,
    /// Currently browsed Icon Pack tab inside the picker popover.
    pub(crate) selected_pack: IconPackId,
}

/// Toggles the Buddy character picker for `session_id`: closes if already targeting `session_id`, otherwise opens or switches target on `initial_pack`.
pub(crate) fn toggle_buddy_character_picker(
    picker: &mut Option<BuddyCharacterPickerState>,
    session_id: SessionId,
    anchor_y_px: f32,
    initial_pack: IconPackId,
) -> bool {
    if picker.is_some_and(|state| state.session_id == session_id) {
        *picker = None;
        false
    } else {
        *picker = Some(BuddyCharacterPickerState {
            session_id,
            anchor_y_px,
            selected_pack: initial_pack,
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
    if state.selected_pack == pack {
        return false;
    }
    state.selected_pack = pack;
    true
}

/// Returns the per-session override reset button label matching `active_pack`.
pub(crate) const fn buddy_picker_reset_label(active_pack: IconPackId) -> &'static str {
    match active_pack {
        IconPackId::Agent => "Auto (Detect)",
        IconPackId::FitnessFrenzy | IconPackId::CodeBuddyStandard => "Pack Default",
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
        picker: Option<BuddyCharacterPickerState>,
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
        picker: Option<BuddyCharacterPickerState>,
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
            signature = signature
                .wrapping_mul(BUDDY_PICKER_SIGNATURE_MIX)
                .wrapping_add(active_picker.selected_pack.index() as u64);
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
        picker: Option<BuddyCharacterPickerState>,
        now_ms: u64,
    ) -> Option<u64> {
        self.next_frame_deadline_ms_with_kanban(cockpit, window_is_active, picker, false, now_ms)
    }

    /// Returns the exact next Buddy animation frame boundary including open Kanban linked-Session Buddies, or `None` when idle/occluded.
    pub(crate) fn next_frame_deadline_ms_with_kanban(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        picker: Option<BuddyCharacterPickerState>,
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
            "code-buddy failed to build built-in buddy sprite for {}: {err}",
            icon.wire_id()
        );
        return None;
    }
    match sprite_atlas.icon_image(icon, pose, frame_index) {
        Ok(render_image) => Some(ImageSource::Render(render_image)),
        Err(err) => {
            eprintln!(
                "code-buddy failed to build built-in buddy sprite for {}: {err}",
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
                    "code-buddy failed to build custom buddy sprite for {}: {err}",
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
    picker: BuddyCharacterPickerState,
    now_ms: u64,
    viewport: BuddyCharacterPickerViewport,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let anchor = buddy_character_picker_anchor(picker.anchor_y_px, viewport);
    let session_id = picker.session_id;
    let selected_pack = picker.selected_pack;
    let active_pack = buddies_state.controller.active_pack();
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
    let reset_label = buddy_picker_reset_label(active_pack);

    let mut pack_tabs = div()
        .flex()
        .items_center()
        .p_0p5()
        .gap_0p5()
        .rounded_md()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle));
    for pack in IconPackId::ALL {
        let is_tab_active = pack == selected_pack;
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

    let pack_bar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_1p5()
        .child(pack_tabs)
        .child(
            if buddy_picker_show_use_for_all(selected_pack, active_pack, has_any_overrides) {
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
        );

    let mut grid = div().flex().flex_col().gap_1p5();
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
                            .truncate()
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
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("Choose Character"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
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

/// Formats the contextual Left Sidebar footer label reflecting the right drawer's open or last-active tab.
pub(crate) const fn right_drawer_footer_label(
    active: Option<RightDrawerTab>,
    last: RightDrawerTab,
) -> &'static str {
    match active {
        Some(RightDrawerTab::Tickets) => "Hide Panel (Tickets)",
        Some(RightDrawerTab::Artifact) => "Hide Panel (Artifacts)",
        None => match last {
            RightDrawerTab::Tickets => "Show Panel (Tickets)",
            RightDrawerTab::Artifact => "Show Panel (Artifacts)",
        },
    }
}

/// Renders the compact Left Sidebar footer toolbar holding the ambient sliver toggle and right-drawer toggle.
pub(super) fn render_sidebar_footer_controls(
    controller: &CockpitController,
    ambient_props: AmbientFooterProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let active_right_tab = controller.active_right_drawer_tab();
    let last_right_tab = controller.last_right_drawer_tab();
    let drawer_open = active_right_tab.is_some();
    let drawer_button_label = right_drawer_footer_label(active_right_tab, last_right_tab);
    let ambient_label = if ambient_props.visible {
        format!("Ambient · {}", ambient_props.preset.label())
    } else {
        "Ambient Sliver".to_string()
    };
    let ambient_dot_color = if ambient_props.visible {
        colors.status_running
    } else {
        colors.status_stopped
    };

    div()
        .flex_shrink_0()
        .px_2p5()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .id("toggle-ambient-sliver")
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .bg(if ambient_props.visible {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(if ambient_props.visible {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_ambient_sliver(window, cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(theme::KEEP_ALIVE_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(ambient_dot_color)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ambient_props.visible {
                                    rgb(colors.text_primary)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .child(ambient_label),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("⌘⇧V"),
                ),
        )
        .child(
            div()
                .id("toggle-right-drawer")
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(if drawer_open {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_right_drawer(window, cx);
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(drawer_button_label),
                ),
        )
}

/// Formats the hover tooltip for the Condensed rail unread attention badge (`"{N} waiting — click to jump"`).
fn condensed_unread_attention_tooltip(unread_count: usize) -> String {
    format!("{unread_count} waiting — click to jump")
}

/// Formats the hover tooltip for the Condensed rail Ambient Sliver icon toggle including active preset and `(⌘⇧V)`.
fn condensed_ambient_tooltip(ambient_props: AmbientFooterProps) -> String {
    if ambient_props.visible {
        format!("Ambient · {} (⌘⇧V)", ambient_props.preset.label())
    } else {
        format!("Ambient Sliver · {} (⌘⇧V)", ambient_props.preset.label())
    }
}

/// Computes the WCAG-contrasting foreground text color for the Condensed unread attention pill.
fn condensed_unread_attention_text_color(colors: ThemeColors) -> u32 {
    theme::contrasting_foreground_for_bg(colors.status_attention)
}

/// Renders compact icon-only footer controls for the 60 px Condensed Sessions rail:
/// optional unread attention jump badge, Ambient Sliver toggle, and Right Drawer split-pane toggle.
pub(super) fn render_condensed_sidebar_footer_controls(
    controller: &CockpitController,
    ambient_props: AmbientFooterProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let unread_count = controller.unread_attention_count();
    let active_right_tab = controller.active_right_drawer_tab();
    let last_right_tab = controller.last_right_drawer_tab();
    let drawer_open = active_right_tab.is_some();
    let drawer_button_label = right_drawer_footer_label(active_right_tab, last_right_tab);
    let drawer_tooltip = format!("{drawer_button_label} (⌘B)");
    let ambient_dot_color = if ambient_props.visible {
        colors.status_running
    } else {
        colors.status_stopped
    };
    let ambient_tooltip = condensed_ambient_tooltip(ambient_props);

    div()
        .flex_shrink_0()
        .w_full()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .items_center()
        .gap_1p5()
        .when(unread_count > 0, |el| {
            el.child(
                div()
                    .id("condensed-unread-attention-badge")
                    .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                    .py_0p5()
                    .rounded_full()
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
        })
        .child(
            div()
                .id("condensed-toggle-ambient-sliver")
                .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .bg(if ambient_props.visible {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(if ambient_props.visible {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .tooltip(simple_tooltip_builder(ambient_tooltip, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_ambient_sliver(window, cx);
                    }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(theme::KEEP_ALIVE_STATUS_DOT_PX))
                        .rounded_full()
                        .bg(rgb(ambient_dot_color)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if ambient_props.visible {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .child("✦"),
                ),
        )
        .child(
            div()
                .id("condensed-toggle-right-drawer")
                .w(px(theme::SIDEBAR_CONDENSED_TILE_SIZE_PX))
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(if drawer_open {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(if drawer_open {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .tooltip(simple_tooltip_builder(drawer_tooltip, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_right_drawer(window, cx);
                    }),
                )
                .child(
                    div()
                        .w(px(CONDENSED_DRAWER_ICON_WIDTH_PX))
                        .h(px(CONDENSED_DRAWER_ICON_HEIGHT_PX))
                        .rounded_sm()
                        .border_1()
                        .border_color(if drawer_open {
                            rgb(colors.border_accent)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .flex()
                        .flex_row()
                        .overflow_hidden()
                        .child(div().flex_1().h_full())
                        .child(
                            div()
                                .w(px(CONDENSED_DRAWER_ICON_PANE_WIDTH_PX))
                                .h_full()
                                .border_l_1()
                                .border_color(if drawer_open {
                                    rgb(colors.border_accent)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .when(drawer_open, |el| el.bg(rgb(colors.border_accent))),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use code_buddy_core::{
        BuddyIconId, BuddyPose, BuddySpecies, BuddySpriteCommand, CockpitController,
        DetectedAgentKind, Host, HostId, IconPackId, PanelSlot, RightDrawerTab, SessionStatus,
        StandardBuddy, TYPING_FRAME_DURATION_MS, ThemeColors, ThemePreset,
    };

    use super::{
        BUDDY_PICKER_ESTIMATED_HEIGHT_PX, BUDDY_PICKER_VERTICAL_ALIGN_OFFSET_PX,
        BUDDY_PICKER_WIDTH_PX, BuddiesSliverState, BuddyCharacterPickerState,
        BuddyCharacterPickerViewport, SIDEBAR_POPOVER_EDGE_MARGIN_PX,
        SIDEBAR_POPOVER_HORIZONTAL_GAP_PX, active_builtin_icon_for_session,
        apply_buddy_picker_sprite, buddy_character_picker_anchor, buddy_picker_reset_label,
        buddy_picker_show_use_for_all, condensed_ambient_tooltip,
        condensed_unread_attention_text_color, condensed_unread_attention_tooltip,
        has_any_live_sprite_overrides, right_drawer_footer_label, select_buddy_picker_pack,
        should_poll_inline_buddies, toggle_buddy_character_picker,
    };
    use crate::panels::AmbientFooterProps;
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
        let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
        controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini"))?;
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

        let session_id = controller.create_session(&HostId::new("mbp"), "zsh".to_string(), None)?;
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
            .set_species_override(session_id, BuddySpecies::LilCoach);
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
            controller.create_session(&HostId::new("mbp"), "local run".to_string(), None)?;
        let attention_id =
            controller.create_session(&HostId::new("mini"), "remote attn".to_string(), None)?;
        let stopped_id =
            controller.create_session(&HostId::new("mbp"), "stopped".to_string(), None)?;
        let error_id =
            controller.create_session(&HostId::new("mini"), "errored".to_string(), None)?;

        controller.set_session_status(running_id, SessionStatus::Running)?;
        controller.set_session_status(attention_id, SessionStatus::NeedsAttention)?;
        controller.set_session_status(stopped_id, SessionStatus::Stopped)?;
        controller.set_session_status(error_id, SessionStatus::Error)?;

        buddies
            .controller
            .set_species_override(attention_id, BuddySpecies::LilCoach);
        buddies
            .controller
            .set_note(attention_id, Some("review PR".to_string()))?;

        let views = buddies.controller.project_buddies(&controller, 250);
        assert_eq!(views.len(), 4);
        assert_eq!(views[0].pose, BuddyPose::Typing);
        assert_eq!(views[0].lid_safe_badge, None);
        assert_eq!(views[1].pose, BuddyPose::Waving);
        assert_eq!(views[1].species, BuddySpecies::LilCoach);
        assert_eq!(views[1].note.as_deref(), Some("review PR"));
        assert_eq!(views[1].lid_safe_badge.as_deref(), Some("Lid-safe (mini)"));
        assert_eq!(views[2].pose, BuddyPose::Snoozing);
        assert_eq!(views[3].pose, BuddyPose::Alarmed);
        assert_eq!(views[3].lid_safe_badge.as_deref(), Some("Lid-safe (mini)"));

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
    fn right_drawer_footer_label_reflects_open_and_collapsed_last_tab() {
        assert_eq!(
            right_drawer_footer_label(Some(RightDrawerTab::Tickets), RightDrawerTab::Tickets),
            "Hide Panel (Tickets)"
        );
        assert_eq!(
            right_drawer_footer_label(Some(RightDrawerTab::Artifact), RightDrawerTab::Artifact),
            "Hide Panel (Artifacts)"
        );
        assert_eq!(
            right_drawer_footer_label(None, RightDrawerTab::Tickets),
            "Show Panel (Tickets)"
        );
        assert_eq!(
            right_drawer_footer_label(None, RightDrawerTab::Artifact),
            "Show Panel (Artifacts)"
        );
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
            controller.create_session(&HostId::new("mbp"), "active run".to_string(), None)?;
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
            selected_pack: IconPackId::FitnessFrenzy,
        });
        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, true, picker, 100),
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
    fn condensed_footer_tooltips_include_waiting_count_preset_and_shortcuts() {
        assert_eq!(
            condensed_unread_attention_tooltip(3),
            "3 waiting — click to jump"
        );
        let visible_tip = condensed_ambient_tooltip(AmbientFooterProps {
            visible: true,
            preset: code_buddy_core::AmbientPreset::LiquidPlasma,
        });
        assert!(visible_tip.contains("Liquid Plasma"));
        assert!(visible_tip.contains("(⌘⇧V)"));
        let hidden_tip = condensed_ambient_tooltip(AmbientFooterProps {
            visible: false,
            preset: code_buddy_core::AmbientPreset::AuroraDrift,
        });
        assert!(hidden_tip.contains("Aurora Drift"));
        assert!(hidden_tip.contains("(⌘⇧V)"));
    }

    #[test]
    fn buddy_character_picker_state_transitions_and_all_13_species_selection() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();
        let s1 = controller.create_session(&HostId::new("mbp"), "one".to_string(), None)?;
        let s2 = controller.create_session(&HostId::new("mini"), "two".to_string(), None)?;

        assert_eq!(BuddySpecies::ALL.len(), 13);
        let mut picker: Option<BuddyCharacterPickerState> = None;

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            140.0,
            IconPackId::FitnessFrenzy
        ));
        assert_eq!(
            picker,
            Some(BuddyCharacterPickerState {
                session_id: s1,
                anchor_y_px: 140.0,
                selected_pack: IconPackId::FitnessFrenzy,
            })
        );

        assert!(!toggle_buddy_character_picker(
            &mut picker,
            s1,
            140.0,
            IconPackId::FitnessFrenzy
        ));
        assert_eq!(picker, None);

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            120.0,
            IconPackId::FitnessFrenzy
        ));
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s2,
            220.0,
            IconPackId::CodeBuddyStandard
        ));
        assert_eq!(
            picker,
            Some(BuddyCharacterPickerState {
                session_id: s2,
                anchor_y_px: 220.0,
                selected_pack: IconPackId::CodeBuddyStandard,
            })
        );

        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo))
        );
        buddies
            .controller
            .set_custom_sprite(s1, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert_eq!(
            active_builtin_icon_for_session(&controller, &buddies.controller, s1),
            None
        );

        for &species in &BuddySpecies::ALL {
            let icon = BuddyIconId::FitnessFrenzy(species);
            assert!(toggle_buddy_character_picker(
                &mut picker,
                s1,
                160.0,
                IconPackId::FitnessFrenzy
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

            let frame_index = code_buddy_core::frame_index_at(species, BuddyPose::Typing, 250);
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
            IconPackId::FitnessFrenzy
        ));
        let missing_id = code_buddy_core::SessionId::new(999);
        let err = apply_buddy_picker_sprite(
            &controller,
            &mut buddies.controller,
            &mut picker,
            missing_id,
            BuddySpriteCommand::Icon(BuddyIconId::FitnessFrenzy(BuddySpecies::Diamond)),
        );
        assert_eq!(
            err.err(),
            Some(code_buddy_core::ControlError::Core(
                code_buddy_core::CoreError::UnknownSession(missing_id)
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
    fn buddy_character_picker_selection_persists_all_13_species_across_restart() -> TestResult {
        for &species in &BuddySpecies::ALL {
            let terminal_size = code_buddy_core::TerminalSize::new(80, 24, 8, 16)?;
            let mut runtime = code_buddy_core::CockpitRuntime::new(
                Host::local(HostId::new("mbp"), "MacBook Pro"),
                code_buddy_core::SimSessionBackend::new(),
                terminal_size,
                |size| Ok(code_buddy_core::SimTerminalBackend::new(size)),
            );
            let mut buddies = BuddiesSliverState::new();
            let s1 = runtime.spawn_local_session("dev".to_string(), None)?;
            let mut picker = Some(BuddyCharacterPickerState {
                session_id: s1,
                anchor_y_px: 100.0,
                selected_pack: IconPackId::FitnessFrenzy,
            });
            apply_buddy_picker_sprite(
                runtime.controller(),
                &mut buddies.controller,
                &mut picker,
                s1,
                BuddySpriteCommand::Icon(BuddyIconId::FitnessFrenzy(species)),
            )?;

            let persisted = code_buddy_core::capture_persisted_sessions(
                runtime.controller(),
                &buddies.controller,
                &[],
                |_| None,
            );
            let encoded = code_buddy_core::serialize_sessions_state(&persisted);
            let decoded = code_buddy_core::parse_sessions_state(&encoded)?;
            assert_eq!(decoded.sessions.len(), 1);
            assert_eq!(decoded.sessions[0].buddy_species, Some(species));

            let mut restored_runtime = code_buddy_core::CockpitRuntime::new(
                Host::local(HostId::new("mbp"), "MacBook Pro"),
                code_buddy_core::SimSessionBackend::new(),
                terminal_size,
                |size| Ok(code_buddy_core::SimTerminalBackend::new(size)),
            );
            let mut restored_buddies = BuddiesSliverState::new();
            let restored_id = restored_runtime.spawn_local_session("dev".to_string(), None)?;
            code_buddy_core::apply_restored_session_metadata(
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
                Some(BuddyIconId::FitnessFrenzy(species))
            );
        }
        Ok(())
    }

    #[test]
    fn buddy_character_picker_animates_while_open_and_pauses_when_hidden_or_inactive() -> TestResult
    {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();
        let session_id = controller.create_session(&HostId::new("mbp"), "zsh".to_string(), None)?;
        let picker = Some(BuddyCharacterPickerState {
            session_id,
            anchor_y_px: 120.0,
            selected_pack: IconPackId::FitnessFrenzy,
        });

        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true, false));
        assert!(should_poll_inline_buddies(&controller, true, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, picker, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker,
            TYPING_FRAME_DURATION_MS - 1
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker,
            TYPING_FRAME_DURATION_MS
        ));

        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            false,
            picker,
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
            picker,
            TYPING_FRAME_DURATION_MS * 3
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            picker,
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
            session_id: code_buddy_core::SessionId::new(999),
            anchor_y_px: 120.0,
            selected_pack: IconPackId::FitnessFrenzy,
        });
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            stale_picker,
            TYPING_FRAME_DURATION_MS * 7
        ));
        Ok(())
    }

    #[test]
    fn multi_pack_picker_switches_tabs_selects_standard_companions_resets_pack_default_and_persists()
    -> TestResult {
        let terminal_size = code_buddy_core::TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = code_buddy_core::CockpitRuntime::new(
            Host::local(HostId::new("mbp"), "MacBook Pro"),
            code_buddy_core::SimSessionBackend::new(),
            terminal_size,
            |size| Ok(code_buddy_core::SimTerminalBackend::new(size)),
        );
        let mut buddies = BuddiesSliverState::new();
        let s1 = runtime.spawn_local_session("dev-1".into(), None)?;
        let s2 = runtime.spawn_local_session("dev-2".into(), None)?;

        let mut picker: Option<BuddyCharacterPickerState> = None;
        assert!(!select_buddy_picker_pack(
            &mut picker,
            IconPackId::CodeBuddyStandard
        ));

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::FitnessFrenzy
        ));
        assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, picker, 0));
        assert!(!select_buddy_picker_pack(
            &mut picker,
            IconPackId::FitnessFrenzy
        ));
        assert!(select_buddy_picker_pack(
            &mut picker,
            IconPackId::CodeBuddyStandard
        ));
        assert_eq!(
            picker.map(|p| p.selected_pack),
            Some(IconPackId::CodeBuddyStandard)
        );
        assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, picker, 0));
        picker = None;

        for &companion in &StandardBuddy::ALL {
            let icon = BuddyIconId::CodeBuddyStandard(companion);
            assert!(toggle_buddy_character_picker(
                &mut picker,
                s1,
                100.0,
                IconPackId::CodeBuddyStandard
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
                    .and_then(BuddyIconId::as_fitness_frenzy),
                None
            );
            let frame_index =
                code_buddy_core::frame_index_for_icon_at(icon, BuddyPose::Typing, 250);
            let image = buddies
                .sprites
                .icon_image(icon, BuddyPose::Typing, frame_index)?;
            assert_eq!(
                image.size(0),
                gpui::size(gpui::DevicePixels(64), gpui::DevicePixels(64))
            );
        }

        let persisted = code_buddy_core::capture_persisted_sessions(
            runtime.controller(),
            &buddies.controller,
            &[],
            |_| None,
        );
        let decoded = code_buddy_core::parse_sessions_state(
            &code_buddy_core::serialize_sessions_state(&persisted),
        )?;
        assert_eq!(
            decoded.sessions[0].buddy_icon,
            Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost))
        );
        assert_eq!(decoded.sessions[0].buddy_species, None);

        let mut restored_runtime = code_buddy_core::CockpitRuntime::new(
            Host::local(HostId::new("mbp"), "MacBook Pro"),
            code_buddy_core::SimSessionBackend::new(),
            terminal_size,
            |size| Ok(code_buddy_core::SimTerminalBackend::new(size)),
        );
        let mut restored_buddies = BuddiesSliverState::new();
        let restored_s1 = restored_runtime.spawn_local_session("dev-1".into(), None)?;
        code_buddy_core::apply_restored_session_metadata(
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
            Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost))
        );

        buddies
            .controller
            .set_active_pack(IconPackId::CodeBuddyStandard);
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s2),
            Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Pill))
        );
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
            Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost))
        );

        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::CodeBuddyStandard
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
            Some(BuddyIconId::CodeBuddyStandard(StandardBuddy::Squircle))
        );

        let missing_id = code_buddy_core::SessionId::new(999);
        assert!(toggle_buddy_character_picker(
            &mut picker,
            s1,
            100.0,
            IconPackId::CodeBuddyStandard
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
            Some(code_buddy_core::ControlError::Core(
                code_buddy_core::CoreError::UnknownSession(missing_id)
            ))
        );
        assert_eq!(picker, None);

        buddies
            .controller
            .set_active_pack(IconPackId::FitnessFrenzy);
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s1),
            Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Mumbo))
        );
        assert_eq!(
            active_builtin_icon_for_session(runtime.controller(), &buddies.controller, s2),
            Some(BuddyIconId::FitnessFrenzy(BuddySpecies::Crypto))
        );
        Ok(())
    }

    #[test]
    fn agent_pack_picker_auto_detect_label_pin_and_unpin_return_to_live_detection()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(buddy_picker_reset_label(IconPackId::Agent), "Auto (Detect)");
        assert_eq!(
            buddy_picker_reset_label(IconPackId::FitnessFrenzy),
            "Pack Default"
        );
        assert_eq!(
            buddy_picker_reset_label(IconPackId::CodeBuddyStandard),
            "Pack Default"
        );

        let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
        let s1 = controller.create_session(&HostId::new("mbp"), "agent-dev".into(), None)?;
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
    -> Result<(), code_buddy_core::CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
        let _s1 = controller.create_session(&HostId::new("mbp"), "Linked session".into(), None)?;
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
    fn fitness_frenzy_picker_shows_8_pets_only_and_use_for_all_visibility_tracks_overrides() {
        let icons = IconPackId::FitnessFrenzy.icons();
        assert_eq!(icons.len(), 8);
        for retired in [
            BuddySpecies::LilCoach,
            BuddySpecies::Bronze,
            BuddySpecies::Silver,
            BuddySpecies::Gold,
            BuddySpecies::Diamond,
        ] {
            assert!(!icons.contains(&BuddyIconId::FitnessFrenzy(retired)));
        }

        let strip = crate::settings_window::pack_preview_strip(IconPackId::FitnessFrenzy);
        assert_eq!(strip.icons.len(), 8);
        assert_eq!(strip.overflow_count, 0);

        assert!(buddy_picker_show_use_for_all(
            IconPackId::CodeBuddyStandard,
            IconPackId::FitnessFrenzy,
            false
        ));
        assert!(buddy_picker_show_use_for_all(
            IconPackId::CodeBuddyStandard,
            IconPackId::FitnessFrenzy,
            true
        ));
        assert!(buddy_picker_show_use_for_all(
            IconPackId::FitnessFrenzy,
            IconPackId::FitnessFrenzy,
            true
        ));
        assert!(!buddy_picker_show_use_for_all(
            IconPackId::FitnessFrenzy,
            IconPackId::FitnessFrenzy,
            false
        ));
    }

    #[test]
    fn has_any_live_sprite_overrides_ignores_closed_unpruned_sessions() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let s1 = controller.create_session(&HostId::new("mbp"), "one".into(), None)?;
        let mut buddies = BuddiesSliverState::new();
        assert!(!has_any_live_sprite_overrides(
            &controller,
            &buddies.controller
        ));

        buddies
            .controller
            .set_species_override(s1, BuddySpecies::Cake);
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
}
