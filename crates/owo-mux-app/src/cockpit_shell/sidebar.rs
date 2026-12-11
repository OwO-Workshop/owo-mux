use super::*;

/// Decodes a validated custom Buddy PNG frame into tightly packed RGBA8 bytes via `buddy_sprites::decode_rgba_png` (`RULE-027`).
pub(super) fn decode_custom_buddy_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let buf = decode_rgba_png(bytes).map_err(|err| err.to_string())?;
    Ok((buf.width, buf.height, buf.rgba))
}

/// Decodes all visible local Buddy sprite packs in `packs` under `easter_egg_unlocked`, logging corrupt packs without failing startup (`RULE-025`).
pub(super) fn decode_visible_local_buddy_packs(
    packs: &BTreeMap<String, LocalBuddyPackAsset>,
    easter_egg_unlocked: bool,
) -> Vec<Arc<LocalBuddyPack>> {
    let mut decoded = Vec::new();
    for pack_asset in packs
        .values()
        .filter(|pack| !pack.hidden || easter_egg_unlocked)
    {
        match pack_asset.to_pack(decode_pack_strip_png) {
            Ok(pack) => decoded.push(pack),
            Err(err) => {
                eprintln!(
                    "owo-mux failed to decode local buddy pack `{}`: {err}",
                    pack_asset.id
                );
            }
        }
    }
    decoded
}

/// Resolves a Buddy character ID against standalone custom Buddies and unlocked local Buddy packs (`RULE-027`).
pub(super) fn resolve_buddy_character_by_id(
    custom_buddies: &BTreeMap<String, Arc<CustomBuddyCharacter>>,
    local_packs: &[Arc<LocalBuddyPack>],
    id: &str,
) -> Option<Arc<CustomBuddyCharacter>> {
    if let Some(character) = custom_buddies.get(id) {
        return Some(Arc::clone(character));
    }
    for pack in local_packs {
        if let Some(character) = pack.character_by_id(id) {
            return Some(Arc::clone(character));
        }
    }
    None
}

/// Monotonic millisecond timestamp pinned in `sim_mode` so breathing outlines render at peak brightness (`1_200 ms`).
pub(super) const SIM_BREATHING_NOW_MS: u64 = crate::theme::CMD_B_BREATH_PERIOD_MS / 2;

/// Returns the next 20 Hz sidebar breathing deadline strictly while at least one Session needs attention or is recording (`0 Hz` otherwise, `RULE-024`).
pub(super) const fn sidebar_breathing_next_deadline_ms(
    now_ms: u64,
    _right_drawer_hidden: bool,
    any_session_needs_attention: bool,
) -> Option<u64> {
    if any_session_needs_attention {
        Some(now_ms.saturating_add(crate::theme::BREATHING_FRAME_INTERVAL_MS))
    } else {
        None
    }
}

/// Maps any `LayoutPreset` to `SidebarMode::Expanded` (condensed sidebar mode is removed).
pub(super) const fn sidebar_mode_for_layout_preset(_preset: LayoutPreset) -> SidebarMode {
    SidebarMode::Expanded
}

/// Applies `next_mode` to `runtime` and updates `sidebar_mode` atomically (`PROG-064`, `RULE-027`).
///
/// Ensures `PanelSlot::Sidebar` stays visible before mutating `sidebar_mode`. Returns `Ok(true)` when `sidebar_mode` changed.
pub(super) fn apply_sidebar_mode_transition<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    sidebar_mode: &mut SidebarMode,
    next_mode: SidebarMode,
) -> Result<bool, CoreError> {
    let previous = *sidebar_mode;
    if !runtime.controller().is_panel_visible(PanelSlot::Sidebar) {
        runtime.set_panel_visible(PanelSlot::Sidebar, true)?;
    }
    *sidebar_mode = next_mode;
    Ok(previous != next_mode)
}

/// Resets runtime panel visibility to `LayoutPreset::Default` and expands `sidebar_mode` (`RULE-027`).
pub(super) fn apply_default_layout_reset<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    sidebar_mode: &mut SidebarMode,
) -> Result<JsonValue, ControlError> {
    let layout =
        apply_layout_to_runtime(runtime, Some(LayoutPreset::Default), None, None, None, None)?;
    apply_sidebar_mode_transition(runtime, sidebar_mode, SidebarMode::Expanded)?;
    Ok(layout)
}

/// Dismisses incompatible Sidebar overlays after a `SidebarMode` transition (`RULE-027`):
/// always clears `sidebar_context_menu` (anchored to stale pixel coordinates) and closes `sidebar_rename`
/// outside `Expanded`.
pub(super) fn dismiss_sidebar_overlays_for_mode(
    mode: SidebarMode,
    sidebar_rename: &mut Option<InlineSidebarRename>,
    sidebar_context_menu: &mut Option<(SidebarContextMenuTarget, Point<Pixels>)>,
) {
    *sidebar_context_menu = None;
    match mode {
        SidebarMode::Condensed => {
            *sidebar_rename = None;
        }
        SidebarMode::Expanded => {}
    }
}

/// Keyboard routing outcome while the floating Buddy character picker is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BuddyPickerKeyOutcome {
    /// Unmodified `Escape` dismissed the picker and consumed the keystroke.
    Dismissed,
    /// A non-`Cmd` keystroke was swallowed so obscured terminal PTYs never receive stray typing.
    Consumed,
    /// No picker was open or a `Cmd` shortcut was pressed; continue normal shell shortcut routing.
    PassThrough,
}

/// Routes keyboard input while a floating picker popover (`runbook_popover`) is open:
/// dismisses on unmodified `Escape`, lets `Cmd` shortcuts pass through, and consumes other keys so they never leak to a PTY (`RULE-027`).
pub(super) fn route_floating_picker_key(
    is_open: bool,
    key: &str,
    modifiers: KeyModifiers,
) -> BuddyPickerKeyOutcome {
    if !is_open || modifiers.platform {
        return BuddyPickerKeyOutcome::PassThrough;
    }
    if !modifiers.control && !modifiers.alt && !modifiers.shift && key == "escape" {
        BuddyPickerKeyOutcome::Dismissed
    } else {
        BuddyPickerKeyOutcome::Consumed
    }
}

/// Steady selection-drag autoscroll cadence, matching Ghostty and Alacritty's ~15 ms selection-scroll timer.
/// Hold duration (`600 ms`) required on a Sidebar Session or Folder `×` button before closing (`#678`).
pub(super) const CLOSE_BUTTON_HOLD_DURATION: Duration = Duration::from_millis(600);

/// Target of a Sidebar `×` hold-to-close gesture (`#457`, `#529`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloseHoldTarget {
    Session(SessionId),
    Folder(String),
}

/// Active press-and-hold state on a Sidebar Session or Folder `×` button (`#457`, `#529`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CloseButtonHoldState {
    pub(super) target: CloseHoldTarget,
    pub(super) started_at: Instant,
    pub(super) generation: u64,
}

impl CloseButtonHoldState {
    pub(super) fn new(target: CloseHoldTarget, started_at: Instant, generation: u64) -> Self {
        Self {
            target,
            started_at,
            generation,
        }
    }

    pub(super) fn progress_at(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let raw =
            (elapsed.as_secs_f32() / CLOSE_BUTTON_HOLD_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        CLOSE_BUTTON_HOLD_INITIAL_FILL + (1.0 - CLOSE_BUTTON_HOLD_INITIAL_FILL) * raw
    }

    pub(super) fn is_complete_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= CLOSE_BUTTON_HOLD_DURATION
    }
}

/// Initial visual fill fraction shown immediately on `MouseDown` so users see the hold-to-close affordance.
pub(super) const CLOSE_BUTTON_HOLD_INITIAL_FILL: f32 = 0.5;

/// Double-click window for short clicks on the Sidebar `×` button to trigger the "Hold to close" toast.
pub(super) const CLOSE_BUTTON_DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(600);

/// Records a short click on a Sidebar `×` button and returns `true` when it completes
/// a double-click within `CLOSE_BUTTON_DOUBLE_CLICK_WINDOW` (resetting the tracker so triple-clicks don't spam).
pub(super) fn record_close_button_short_click(
    last_short_click: &mut Option<(CloseHoldTarget, Instant)>,
    target: CloseHoldTarget,
    now: Instant,
) -> bool {
    let is_double_click = last_short_click
        .as_ref()
        .is_some_and(|(prev_target, prev_at)| {
            *prev_target == target
                && now.saturating_duration_since(*prev_at) <= CLOSE_BUTTON_DOUBLE_CLICK_WINDOW
        });
    if is_double_click {
        *last_short_click = None;
        true
    } else {
        *last_short_click = Some((target, now));
        false
    }
}

/// Frame-tick outcome for an active Sidebar `×` press-and-hold gesture (`#457`, `#529`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CloseButtonHoldTick {
    Idle,
    Holding,
    Complete(CloseHoldTarget),
    Cancelled,
}

/// Release outcome for `MouseUp(Left)` on a Sidebar `×` button (`#457`, `#529`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CloseButtonHoldRelease {
    Ignored,
    ShortClick(CloseHoldTarget),
    Completed(CloseHoldTarget),
}

pub(super) fn tick_close_button_hold(
    hold: &mut Option<CloseButtonHoldState>,
    generation: u64,
    can_continue: bool,
    target_exists: impl FnOnce(&CloseHoldTarget) -> bool,
    now: Instant,
) -> CloseButtonHoldTick {
    let Some(active) = hold.as_ref() else {
        return CloseButtonHoldTick::Idle;
    };
    if active.generation != generation {
        return CloseButtonHoldTick::Idle;
    }
    if !can_continue || !target_exists(&active.target) {
        *hold = None;
        return CloseButtonHoldTick::Cancelled;
    }
    if active.is_complete_at(now) {
        let Some(completed) = hold.take() else {
            return CloseButtonHoldTick::Idle;
        };
        return CloseButtonHoldTick::Complete(completed.target);
    }
    CloseButtonHoldTick::Holding
}

pub(super) fn release_close_button_hold(
    hold: &mut Option<CloseButtonHoldState>,
    target: &CloseHoldTarget,
    now: Instant,
) -> CloseButtonHoldRelease {
    let Some(active) = hold.as_ref() else {
        return CloseButtonHoldRelease::Ignored;
    };
    if active.target != *target {
        return CloseButtonHoldRelease::Ignored;
    }
    let Some(released) = hold.take() else {
        return CloseButtonHoldRelease::Ignored;
    };
    if released.is_complete_at(now) {
        CloseButtonHoldRelease::Completed(released.target)
    } else {
        CloseButtonHoldRelease::ShortClick(released.target)
    }
}

pub(super) fn cancel_close_button_hold(
    hold: &mut Option<CloseButtonHoldState>,
    target: Option<&CloseHoldTarget>,
) -> bool {
    match (hold.as_ref(), target) {
        (Some(active), Some(expected)) if active.target == *expected => {
            *hold = None;
            true
        }
        (Some(_), None) => {
            *hold = None;
            true
        }
        _ => false,
    }
}

/// Arms one `CVDisplayLink`-aligned frame for an active Sidebar `×` hold, re-arming strictly while held (0 Hz idle).
pub(super) fn arm_close_button_hold_frame(
    window: &mut Window,
    entity: gpui::WeakEntity<CockpitShell>,
    generation: u64,
) {
    window.on_next_frame(move |window, cx| {
        if matches!(
            entity.update(cx, |shell, cx| {
                shell.close_button_hold_frame(generation, window, cx)
            }),
            Ok(true)
        ) {
            arm_close_button_hold_frame(window, entity, generation);
        }
    });
}

/// Cancels an armed or active Sidebar Session or Folder drag on unmodified `Escape`, returning `true` when consumed.
pub(super) fn handle_sidebar_drag_escape_key(
    sidebar_drag: &mut Option<SessionDragReorderState>,
    key: &str,
    modifiers: KeyModifiers,
) -> bool {
    if sidebar_drag.is_some()
        && !modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key == "escape"
    {
        *sidebar_drag = None;
        true
    } else {
        false
    }
}

/// Maximum number of secondary configured/installed `[agents.*]` profiles listed in the right-click Sessions panel menu (`PROG-051`).
pub(super) const MAX_CONTEXT_MENU_EXTRA_AGENTS: usize = 6;

/// Action executed when the user clicks an item in the floating Left Sessions Sidebar context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidebarContextMenuAction {
    /// Spawns a new interactive login shell Session on the active/default Host.
    CreateSession,
    /// Spawns a new coding agent Session from `[agents.<profile_id>]`, optionally placed directly into `folder_id`.
    CreateAgent {
        /// Canonical `[agents.<id>]` profile identifier to launch.
        profile_id: String,
        /// Optional destination folder identifier (`None` spawns at root).
        folder_id: Option<String>,
    },
    /// Creates a new empty Sidebar folder and opens inline rename on it.
    CreateFolder,
    /// Spawns a new Session directly inside the specified folder.
    CreateSessionInFolder(String),
    /// Opens inline rename on the specified folder.
    RenameFolder(String),
    /// Toggles collapsed state of the specified folder.
    ToggleFolderCollapsed(String),
    /// Deletes the folder and moves all its Sessions back to root without closing them.
    UngroupFolder(String),
    /// Opens inline rename on the specified Session.
    RenameSession(SessionId),
    /// Creates a new folder containing the specified Session and opens inline rename on it.
    CreateFolderWithSession(SessionId),
    /// Moves the specified Session into a target folder (`Some`) or back to root (`None`).
    MoveSessionToFolder(SessionId, Option<String>),
    /// Closes the specified Session (honoring `confirm_close_session`).
    CloseSession(SessionId),
    /// Opens a new Unified Browser session (`about:blank`) from the `+` launcher picker (`#698`).
    NewBrowser,
    /// Opens an OwO product WebView surface from the `+` launcher picker (`#698`).
    OpenUiSurface(OwOUiSurface),
    /// Launches a named multi-tool suite from the `+` launcher picker (`#698`).
    LaunchSuite(String),
}

/// Pure view-model entry rendered inside the floating Left Sessions Sidebar context menu (`RULE-024`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidebarContextMenuEntry {
    /// Horizontal separator between menu action groups.
    Divider,
    /// Clickable menu row bound to a typed `SidebarContextMenuAction`.
    Action {
        /// Stable GPUI element id prefix for this menu item.
        id: &'static str,
        /// Human-readable menu item label.
        label: String,
        /// Renders label in `status_error` red for destructive actions like `Close Session`.
        destructive: bool,
        /// Action executed on left click.
        action: SidebarContextMenuAction,
    },
}

/// Collects additional configured custom or installed built-in `[agents.*]` profiles (excluding `default_agent_id` and `zsh`)
/// for the right-click Sessions panel menu, bounded by `MAX_CONTEXT_MENU_EXTRA_AGENTS` (`RULE-024`).
pub(super) fn collect_secondary_context_menu_agents(
    agents: &AgentRegistry,
    default_agent_id: &str,
    installed_agents: &HashSet<String>,
) -> Vec<String> {
    let mut extra = Vec::new();
    for profile in agents.profiles() {
        if profile.id.eq_ignore_ascii_case(default_agent_id)
            || profile.id.eq_ignore_ascii_case(DEFAULT_AGENT_FALLBACK)
        {
            continue;
        }
        let is_installed = installed_agents
            .iter()
            .any(|installed| installed.eq_ignore_ascii_case(&profile.id));
        if agents.is_custom(&profile.id) || is_installed {
            extra.push(profile.id.clone());
            if extra.len() >= MAX_CONTEXT_MENU_EXTRA_AGENTS {
                break;
            }
        }
    }
    extra
}

/// Appends configured Suites and OwO quick-open tool sections shared by `QuickOpenLauncher` and `PanelBackground` (`RULE-024`).
fn append_quick_open_suite_and_tool_entries(
    entries: &mut Vec<SidebarContextMenuEntry>,
    suites: Vec<owo_mux_core::SuiteDefinition>,
) {
    if !suites.is_empty() {
        entries.push(SidebarContextMenuEntry::Divider);
        for suite in suites {
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-launcher-suite",
                label: format!("Launch Suite: {}", suite.label),
                destructive: false,
                action: SidebarContextMenuAction::LaunchSuite(suite.slug),
            });
        }
    }
    if !owo_mux_core::OWO_QUICK_OPEN_TOOLS.is_empty() {
        entries.push(SidebarContextMenuEntry::Divider);
        for tool in owo_mux_core::OWO_QUICK_OPEN_TOOLS {
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-launcher-tool",
                label: format!("Open {}", tool.label),
                destructive: false,
                action: SidebarContextMenuAction::OpenUiSurface(tool.surface),
            });
        }
    }
}

/// Projects the menu items for a right-click on Sidebar empty space, a Folder header, or a Session row (`RULE-024`).
pub(super) fn build_sidebar_context_menu_entries(
    target: &SidebarContextMenuTarget,
    controller: &CockpitController,
    agents: &AgentRegistry,
    default_agent_id: &str,
    installed_agents: &HashSet<String>,
) -> Vec<SidebarContextMenuEntry> {
    let resolved_default_agent = agents
        .resolve_profile(default_agent_id)
        .map_or(DEFAULT_AGENT_FALLBACK, |profile| profile.id.as_str());
    match target {
        SidebarContextMenuTarget::QuickOpenLauncher => {
            let mut entries = vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-launcher-new-terminal",
                    label: "New Terminal (⌘N)".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateSession,
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-launcher-new-browser",
                    label: "New Browser".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::NewBrowser,
                },
            ];
            let suites_config = super::coupled_driver::load_active_suites_config();
            append_quick_open_suite_and_tool_entries(&mut entries, suites_config.suites);
            entries
        }
        SidebarContextMenuTarget::PanelBackground => {
            let mut entries = vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-folder",
                    label: "New Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateFolder,
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-agent",
                    label: format!("New Agent ({resolved_default_agent})"),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateAgent {
                        profile_id: resolved_default_agent.to_string(),
                        folder_id: None,
                    },
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-create-session",
                    label: "New Session (Shell)".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateSession,
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-launcher-new-browser",
                    label: "New Browser".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::NewBrowser,
                },
            ];
            let extra_agents = collect_secondary_context_menu_agents(
                agents,
                resolved_default_agent,
                installed_agents,
            );
            if !extra_agents.is_empty() {
                entries.push(SidebarContextMenuEntry::Divider);
                for profile_id in extra_agents {
                    entries.push(SidebarContextMenuEntry::Action {
                        id: "sidebar-context-new-agent-profile",
                        label: format!("New Agent: {profile_id}"),
                        destructive: false,
                        action: SidebarContextMenuAction::CreateAgent {
                            profile_id,
                            folder_id: None,
                        },
                    });
                }
            }
            let suites_config = super::coupled_driver::load_active_suites_config();
            append_quick_open_suite_and_tool_entries(&mut entries, suites_config.suites);
            entries
        }
        SidebarContextMenuTarget::Folder(folder_id) => {
            let Some(folder) = controller.folder(folder_id) else {
                return Vec::new();
            };
            let toggle_label = if folder.collapsed {
                "Expand Folder"
            } else {
                "Collapse Folder"
            };
            vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-agent-in-folder",
                    label: format!("New Agent in Folder ({resolved_default_agent})"),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateAgent {
                        profile_id: resolved_default_agent.to_string(),
                        folder_id: Some(folder.id.clone()),
                    },
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-create-session-in-folder",
                    label: "New Session in Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateSessionInFolder(folder.id.clone()),
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-rename-folder",
                    label: "Rename Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::RenameFolder(folder.id.clone()),
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-toggle-folder",
                    label: toggle_label.into(),
                    destructive: false,
                    action: SidebarContextMenuAction::ToggleFolderCollapsed(folder.id.clone()),
                },
                SidebarContextMenuEntry::Divider,
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-ungroup-folder",
                    label: "Delete Folder (Keep Sessions)".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::UngroupFolder(folder.id.clone()),
                },
            ]
        }
        SidebarContextMenuTarget::Session(session_id) => {
            let Some(session) = controller.session(*session_id) else {
                return Vec::new();
            };
            let current_folder_id = session.folder_id.as_deref();
            let mut entries = vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-rename",
                    label: "Rename".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::RenameSession(*session_id),
                },
                SidebarContextMenuEntry::Divider,
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-folder-with-session",
                    label: "New Folder with Session".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateFolderWithSession(*session_id),
                },
            ];

            for folder in controller.folders() {
                if current_folder_id != Some(folder.id.as_str()) {
                    entries.push(SidebarContextMenuEntry::Action {
                        id: "sidebar-context-move-to-folder",
                        label: format!("Move to {}", folder.name),
                        destructive: false,
                        action: SidebarContextMenuAction::MoveSessionToFolder(
                            *session_id,
                            Some(folder.id.clone()),
                        ),
                    });
                }
            }
            if current_folder_id.is_some() {
                entries.push(SidebarContextMenuEntry::Action {
                    id: "sidebar-context-remove-from-folder",
                    label: "Remove from Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::MoveSessionToFolder(*session_id, None),
                });
            }
            entries.push(SidebarContextMenuEntry::Divider);
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-new-agent",
                label: format!("New Agent ({resolved_default_agent})"),
                destructive: false,
                action: SidebarContextMenuAction::CreateAgent {
                    profile_id: resolved_default_agent.to_string(),
                    folder_id: None,
                },
            });
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-create-session",
                label: "New Session (Shell)".into(),
                destructive: false,
                action: SidebarContextMenuAction::CreateSession,
            });
            entries.push(SidebarContextMenuEntry::Divider);
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-close",
                label: "Close Session".into(),
                destructive: true,
                action: SidebarContextMenuAction::CloseSession(*session_id),
            });
            entries
        }
    }
}

/// Estimates the floating Sidebar context menu height in logical pixels for viewport clamping (`RULE-027`).
#[cfg(test)]
pub(super) fn estimate_sidebar_context_menu_height(entries: &[SidebarContextMenuEntry]) -> f32 {
    let mut item_count = 0usize;
    let mut divider_count = 0usize;
    for entry in entries {
        match entry {
            SidebarContextMenuEntry::Divider => divider_count = divider_count.saturating_add(1),
            SidebarContextMenuEntry::Action { .. } => item_count = item_count.saturating_add(1),
        }
    }
    estimate_terminal_context_menu_height(item_count, divider_count)
}

/// Minimum logical width in pixels for polished Sidebar popovers so icons, labels, and right-aligned keyboard hints never truncate.
const SIDEBAR_POPOVER_MIN_WIDTH_PX: f32 = 228.0;
/// Logical height in pixels of one subtle uppercase section header row inside a Sidebar popover.
const SIDEBAR_POPOVER_SECTION_HEADER_HEIGHT_PX: f32 = 20.0;
/// Logical height in pixels of one action row inside a Sidebar popover.
const SIDEBAR_POPOVER_ACTION_ROW_HEIGHT_PX: f32 = 28.0;
/// Fixed horizontal slot width in logical pixels for leading action icons inside Sidebar popovers.
const SIDEBAR_POPOVER_ICON_SLOT_PX: f32 = 14.0;
/// Alpha channel byte (`0.68 * 255 ≈ 0xAD`) for Figma Level 3 Modal/Popover drop shadow (`0 20px 48px rgba(0, 0, 0, 0.68)`).
const POPOVER_LEVEL_3_SHADOW_RGBA: u32 = 0x0000_00AD;

/// Builds the Figma Level 3 Modal/Popover drop shadow (`0 20px 48px rgba(0, 0, 0, 0.68)`).
pub(super) fn popover_level_3_shadow() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::rgba(POPOVER_LEVEL_3_SHADOW_RGBA).into(),
        offset: gpui::point(px(0.0), px(20.0)),
        blur_radius: px(48.0),
        spread_radius: px(0.0),
    }]
}

/// Visual row projected for the Level 3 Sidebar popover (`QuickOpenLauncher` and right-click menus, `RULE-024`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidebarPopoverRow {
    /// Subtle uppercase section label grouping related popover actions.
    SectionHeader(&'static str),
    /// Horizontal hairline separating popover groups.
    Divider,
    /// Interactive popover row with leading icon, clean label, and optional right-aligned keyboard hint.
    Action {
        id: &'static str,
        icon: &'static str,
        label: String,
        shortcut: Option<&'static str>,
        destructive: bool,
        action: SidebarContextMenuAction,
    },
}

/// Maps a `SidebarContextMenuAction` to its compact leading icon glyph (`RULE-024`).
const fn sidebar_popover_action_icon(action: &SidebarContextMenuAction) -> &'static str {
    match action {
        SidebarContextMenuAction::CreateSession
        | SidebarContextMenuAction::CreateSessionInFolder(_) => "❯",
        SidebarContextMenuAction::NewBrowser => "◎",
        SidebarContextMenuAction::LaunchSuite(_) => "❖",
        SidebarContextMenuAction::OpenUiSurface(_) => "◈",
        SidebarContextMenuAction::CreateAgent { .. } => "✦",
        SidebarContextMenuAction::CreateFolder
        | SidebarContextMenuAction::CreateFolderWithSession(_)
        | SidebarContextMenuAction::MoveSessionToFolder(_, Some(_)) => "⊞",
        SidebarContextMenuAction::MoveSessionToFolder(_, None)
        | SidebarContextMenuAction::UngroupFolder(_) => "⊟",
        SidebarContextMenuAction::RenameSession(_)
        | SidebarContextMenuAction::RenameFolder(_) => "✎",
        SidebarContextMenuAction::ToggleFolderCollapsed(_) => "↕",
        SidebarContextMenuAction::CloseSession(_) => "×",
    }
}

/// Splits an inline shortcut suffix (such as `" (⌘N)"`) into a clean display label and right-aligned keyboard hint (`RULE-024`).
fn split_popover_label_and_shortcut(
    label: &str,
    action: &SidebarContextMenuAction,
) -> (String, Option<&'static str>) {
    if let Some(stripped) = label.strip_suffix(" (⌘N)") {
        return (stripped.to_string(), Some("⌘N"));
    }
    let shortcut = match action {
        SidebarContextMenuAction::CreateSession => Some("⌘N"),
        _ => None,
    };
    (label.to_string(), shortcut)
}

/// Resolves the subtle uppercase section header for `section_index` and `first_action` within `target` (`RULE-024`).
const fn sidebar_popover_section_title(
    target: &SidebarContextMenuTarget,
    section_index: usize,
    first_action: &SidebarContextMenuAction,
) -> Option<&'static str> {
    match (target, section_index, first_action) {
        (SidebarContextMenuTarget::QuickOpenLauncher, 0, _) => Some("CREATE"),
        (
            SidebarContextMenuTarget::QuickOpenLauncher,
            _,
            SidebarContextMenuAction::LaunchSuite(_),
        ) => Some("SUITES"),
        (
            SidebarContextMenuTarget::QuickOpenLauncher,
            _,
            SidebarContextMenuAction::OpenUiSurface(_),
        ) => Some("OWO TOOLS"),
        (SidebarContextMenuTarget::PanelBackground, 0, _) => Some("NEW"),
        (
            SidebarContextMenuTarget::PanelBackground,
            _,
            SidebarContextMenuAction::CreateAgent { .. },
        ) => Some("AGENTS"),
        (
            SidebarContextMenuTarget::PanelBackground,
            _,
            SidebarContextMenuAction::LaunchSuite(_),
        ) => Some("SUITES"),
        (
            SidebarContextMenuTarget::PanelBackground,
            _,
            SidebarContextMenuAction::OpenUiSurface(_),
        ) => Some("OWO TOOLS"),
        (SidebarContextMenuTarget::Folder(_), 0, _) => Some("FOLDER"),
        (SidebarContextMenuTarget::Session(_), 0, _) => Some("SESSION"),
        (SidebarContextMenuTarget::Session(_), 1, _) => Some("FOLDERS"),
        (SidebarContextMenuTarget::Session(_), 2, _) => Some("NEW"),
        _ => None,
    }
}

/// Projects raw `SidebarContextMenuEntry` items into structured Level 3 popover rows with section headers,
/// leading icons, and right-aligned keyboard hints (`RULE-024`).
pub(super) fn build_sidebar_popover_rows(
    target: &SidebarContextMenuTarget,
    entries: &[SidebarContextMenuEntry],
) -> Vec<SidebarPopoverRow> {
    let mut rows = Vec::with_capacity(entries.len().saturating_add(4));
    let mut section_index = 0usize;
    let mut section_header_pending = !entries.is_empty();

    for entry in entries {
        match entry {
            SidebarContextMenuEntry::Divider => {
                rows.push(SidebarPopoverRow::Divider);
                section_index = section_index.saturating_add(1);
                section_header_pending = true;
            }
            SidebarContextMenuEntry::Action {
                id,
                label,
                destructive,
                action,
            } => {
                if section_header_pending {
                    if let Some(title) =
                        sidebar_popover_section_title(target, section_index, action)
                    {
                        rows.push(SidebarPopoverRow::SectionHeader(title));
                    }
                    section_header_pending = false;
                }
                let (clean_label, shortcut) = split_popover_label_and_shortcut(label, action);
                rows.push(SidebarPopoverRow::Action {
                    id,
                    icon: sidebar_popover_action_icon(action),
                    label: clean_label,
                    shortcut,
                    destructive: *destructive,
                    action: action.clone(),
                });
            }
        }
    }

    rows
}

/// Estimates the rendered height in logical pixels of `rows` for viewport clamping (`RULE-024`).
pub(super) fn estimate_sidebar_popover_height(rows: &[SidebarPopoverRow]) -> f32 {
    let mut action_count = 0usize;
    let mut divider_count = 0usize;
    let mut section_header_count = 0usize;
    for row in rows {
        match row {
            SidebarPopoverRow::SectionHeader(_) => {
                section_header_count = section_header_count.saturating_add(1);
            }
            SidebarPopoverRow::Divider => divider_count = divider_count.saturating_add(1),
            SidebarPopoverRow::Action { .. } => action_count = action_count.saturating_add(1),
        }
    }
    let extra_row_padding = (SIDEBAR_POPOVER_ACTION_ROW_HEIGHT_PX
        - crate::theme::TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX)
        .max(0.0);
    estimate_terminal_context_menu_height(action_count, divider_count)
        + (action_count as f32) * extra_row_padding
        + (section_header_count as f32) * SIDEBAR_POPOVER_SECTION_HEADER_HEIGHT_PX
}

/// Returns `true` when `drag` still references a live, draggable Session or Folder in `controller` (`RULE-027`).
pub(super) fn is_sidebar_drag_valid(
    controller: &CockpitController,
    drag: &SessionDragReorderState,
) -> bool {
    match &drag.source {
        SidebarDragSource::Session(session_id) => {
            (count_sidebar_sessions(controller.sessions()) > 1 || !controller.folders().is_empty())
                && controller
                    .session(*session_id)
                    .is_some_and(|session| !session.is_helper)
        }
        SidebarDragSource::Folder(folder_id) => {
            controller.folders().len() > 1 && controller.folder(folder_id).is_some()
        }
    }
}

/// Resolves whether a sub-threshold Sidebar Session mouse-up should perform deferred external-app activation.
pub(super) fn deferred_external_app_activation_on_mouse_up(
    controller: &CockpitController,
    drag: Option<&SessionDragReorderState>,
) -> Option<SessionId> {
    let drag = drag?;
    if drag.is_dragging {
        return None;
    }
    let SidebarDragSource::Session(session_id) = drag.source else {
        return None;
    };
    if controller.active_session_id() != Some(session_id) {
        return None;
    }
    match resolve_focus_activation_action(controller, true) {
        FocusActivationAction::ActivateExternalApp(active_id) if active_id == session_id => {
            Some(active_id)
        }
        _ => None,
    }
}

/// Outcome returned by `commit_sidebar_drag_drop` when finalizing a Left Sessions Sidebar drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidebarDragCommitOutcome {
    /// Drag was sub-threshold (Session), canceled, or landed on a no-op slot with unchanged folder membership.
    NoOp,
    /// Reordered a Session or Folder, and/or moved a Session into or out of a folder.
    Moved,
    /// Grouped two root Sessions into a newly created folder (`folder_id`) so the shell can open inline rename on it.
    CreatedFolder(String),
    /// Folder press released below `SESSION_DRAG_THRESHOLD_PX`, so the shell should toggle `folder_id` collapsed/expanded.
    ToggleFolder(String),
}

/// Completes a Sidebar Session or Folder drag on mouse-up: clears `sidebar_drag`, applies `InsertBefore`,
/// `GroupWithSession`, `IntoFolder`, `InsertFolderBefore`, or sub-threshold `ToggleFolder`, and switches
/// Session persistence tracking to manual order on Session changes.
pub(super) fn commit_sidebar_drag_drop<S: SessionBackend, T: TerminalBackend>(
    sidebar_drag: &mut Option<SessionDragReorderState>,
    runtime: &mut CockpitRuntime<S, T>,
    live_saved_session_slots: &mut HashMap<SessionId, usize>,
    user_reordered_sessions: &mut bool,
) -> Result<SidebarDragCommitOutcome, CoreError> {
    let Some(drag) = sidebar_drag.take() else {
        return Ok(SidebarDragCommitOutcome::NoOp);
    };

    match drag.source.clone() {
        SidebarDragSource::Folder(dragged_folder_id) => {
            let folders = runtime.controller().folders();
            let folder_count = folders.len();
            let Some(current_source_index) = folders
                .iter()
                .position(|folder| folder.id == dragged_folder_id)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            if !drag.is_dragging {
                return Ok(SidebarDragCommitOutcome::ToggleFolder(dragged_folder_id));
            }
            let Some(SidebarDropTarget::InsertFolderBefore {
                folder_slot_index, ..
            }) = drag.active_drop_target()
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            let Some(target_index) =
                drop_slot_to_target_index(current_source_index, *folder_slot_index, folder_count)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            if runtime.reorder_folder(&dragged_folder_id, target_index)? {
                Ok(SidebarDragCommitOutcome::Moved)
            } else {
                Ok(SidebarDragCommitOutcome::NoOp)
            }
        }
        SidebarDragSource::Session(dragged_session_id) => {
            let Some(drop_target) = drag.active_drop_target().cloned() else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            let sessions = runtime.controller().sessions();
            let session_count = sessions.len();
            let Some(current_source_index) = sessions
                .iter()
                .position(|session| session.id == dragged_session_id)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };

            match drop_target {
                SidebarDropTarget::GroupWithSession(target_session_id) => {
                    if runtime.controller().session(target_session_id).is_none()
                        || target_session_id == dragged_session_id
                    {
                        return Ok(SidebarDragCommitOutcome::NoOp);
                    }
                    let folder = runtime.group_sessions_into_folder(
                        dragged_session_id,
                        target_session_id,
                        DEFAULT_NEW_FOLDER_NAME,
                    )?;
                    *user_reordered_sessions = true;
                    live_saved_session_slots.clear();
                    Ok(SidebarDragCommitOutcome::CreatedFolder(folder.id))
                }
                SidebarDropTarget::IntoFolder(folder_id) => {
                    if runtime.controller().folder(&folder_id).is_none() {
                        return Ok(SidebarDragCommitOutcome::NoOp);
                    }
                    let folder_changed =
                        runtime.set_session_folder(dragged_session_id, Some(&folder_id))?;
                    let expanded_changed = runtime.set_folder_collapsed(&folder_id, false)?;
                    if folder_changed || expanded_changed {
                        *user_reordered_sessions = true;
                        live_saved_session_slots.clear();
                        Ok(SidebarDragCommitOutcome::Moved)
                    } else {
                        Ok(SidebarDragCommitOutcome::NoOp)
                    }
                }
                SidebarDropTarget::InsertBefore {
                    session_slot_index,
                    target_folder_id,
                    ..
                } => {
                    let valid_target_folder = target_folder_id
                        .as_deref()
                        .filter(|folder_id| runtime.controller().folder(folder_id).is_some());
                    let folder_changed =
                        runtime.set_session_folder(dragged_session_id, valid_target_folder)?;
                    let order_changed = if let Some(target_index) = drop_slot_to_target_index(
                        current_source_index,
                        session_slot_index,
                        session_count,
                    ) {
                        runtime.reorder_session(dragged_session_id, target_index)?
                    } else {
                        false
                    };
                    if folder_changed || order_changed {
                        *user_reordered_sessions = true;
                        live_saved_session_slots.clear();
                        Ok(SidebarDragCommitOutcome::Moved)
                    } else {
                        Ok(SidebarDragCommitOutcome::NoOp)
                    }
                }
                SidebarDropTarget::InsertFolderBefore { .. } => Ok(SidebarDragCommitOutcome::NoOp),
            }
        }
    }
}

/// Switches the active workspace Icon Pack to `pack`, clears all live and pending-remote Buddy sprite
/// overrides so every Session flips to `pack` immediately, and keeps `app_settings` in sync.
///
/// Returns `true` when any pack, settings, or override state changed.
pub(super) fn apply_icon_pack_to_all_state(
    buddies: &mut owo_mux_core::BuddyStateController,
    app_settings: &mut AppSettings,
    pending_remote_sessions: &mut [(usize, PersistedSession)],
    pack: IconPackId,
) -> bool {
    let has_live_overrides = buddies.has_any_sprite_overrides();
    let has_pending_overrides = pending_remote_sessions.iter().any(|(_, session)| {
        session.buddy_icon.is_some()
            || session.buddy_species.is_some()
            || session.custom_buddy_id.is_some()
    });
    if buddies.active_pack() == pack
        && app_settings.icon_pack == pack
        && buddies.active_local_pack().is_none()
        && !has_live_overrides
        && !has_pending_overrides
    {
        return false;
    }
    buddies.set_active_pack(pack);
    buddies.clear_all_sprite_overrides();
    app_settings.icon_pack = pack;
    for (_, pending) in pending_remote_sessions {
        pending.buddy_icon = None;
        pending.buddy_species = None;
        pending.custom_buddy_id = None;
    }
    true
}

impl CockpitShell {
    /// Returns `false` because the Right Context Drawer is always visible (no `0 px` hidden state).
    pub(super) const fn is_right_drawer_hidden(&self) -> bool {
        false
    }

    pub(super) fn close_hold_target_exists(&self, target: &CloseHoldTarget) -> bool {
        match target {
            CloseHoldTarget::Session(id) => self.runtime.controller().session(*id).is_some(),
            CloseHoldTarget::Folder(id) => self.runtime.controller().folder(id).is_some(),
        }
    }

    pub(super) fn complete_close_hold_target(
        &mut self,
        target: CloseHoldTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            CloseHoldTarget::Session(session_id) => {
                if self.runtime.controller().session(session_id).is_some() {
                    let _ = self.close_session_inner(session_id, Some(window), true, cx);
                    cx.notify();
                } else {
                    self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                }
            }
            CloseHoldTarget::Folder(folder_id) => {
                if self.runtime.controller().folder(&folder_id).is_some() {
                    self.close_folder_by_id(&folder_id, window, cx);
                } else {
                    self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                }
            }
        }
    }

    /// Handles `MouseDown(Left)` on a Sidebar Session or Folder `×` button (`#457`, `#529`, `#678`).
    ///
    /// Closes immediately when `confirm_close_session` is disabled; otherwise starts a 600 ms hold
    /// that fills the centered crimson radial ring and sweeps crimson across the row before closing.
    pub(crate) fn begin_close_button_press(
        &mut self,
        target: CloseHoldTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app_settings.confirm_close_session {
            self.close_button_hold = None;
            self.complete_close_hold_target(target, window, cx);
            return;
        }
        if !self.close_hold_target_exists(&target) {
            return;
        }
        self.close_button_hold_generation = self.close_button_hold_generation.wrapping_add(1);
        let generation = self.close_button_hold_generation;
        self.close_button_hold = Some(CloseButtonHoldState::new(
            target,
            Instant::now(),
            generation,
        ));
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        arm_close_button_hold_frame(window, cx.entity().downgrade(), generation);
    }

    /// Handles `MouseUp(Left)` on a Sidebar Session or Folder `×` button (`#457`, `#529`).
    ///
    /// Returns `true` when an active hold for `target` was consumed so the caller only stops
    /// propagation for real close-button interactions (leaving unrelated terminal drags intact).
    pub(crate) fn finish_close_button_release(
        &mut self,
        target: &CloseHoldTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match release_close_button_hold(&mut self.close_button_hold, target, Instant::now()) {
            CloseButtonHoldRelease::Ignored => false,
            CloseButtonHoldRelease::ShortClick(released_target) => {
                let now = Instant::now();
                let toast_message = match &released_target {
                    CloseHoldTarget::Session(_) => "Hold × to close session",
                    CloseHoldTarget::Folder(_) => "Hold × to close folder",
                };
                if record_close_button_short_click(
                    &mut self.last_close_button_short_click,
                    released_target,
                    now,
                ) {
                    self.push_toast(ToastRequest::new(ToastKind::Info, toast_message), cx);
                }
                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                true
            }
            CloseButtonHoldRelease::Completed(completed_target) => {
                self.last_close_button_short_click = None;
                self.complete_close_hold_target(completed_target, window, cx);
                true
            }
        }
    }

    /// Cancels an active Sidebar `×` hold without closing or opening a confirmation modal (`#457`, `#529`).
    pub(crate) fn cancel_close_button_hold(
        &mut self,
        target: Option<&CloseHoldTarget>,
        cx: &mut Context<Self>,
    ) -> bool {
        if cancel_close_button_hold(&mut self.close_button_hold, target) {
            self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
            true
        } else {
            false
        }
    }

    /// Advances an active Sidebar `×` hold by one display frame; returns `true` while another frame is needed.
    pub(super) fn close_button_hold_frame(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let can_continue =
            self.window_is_active && window.is_window_active() && !self.has_open_modal_overlay();
        let controller = self.runtime.controller();
        match tick_close_button_hold(
            &mut self.close_button_hold,
            generation,
            can_continue,
            |target| match target {
                CloseHoldTarget::Session(id) => controller.session(*id).is_some(),
                CloseHoldTarget::Folder(id) => controller.folder(id).is_some(),
            },
            Instant::now(),
        ) {
            CloseButtonHoldTick::Idle => false,
            CloseButtonHoldTick::Holding => {
                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                true
            }
            CloseButtonHoldTick::Complete(target) => {
                self.last_close_button_short_click = None;
                self.complete_close_hold_target(target, window, cx);
                false
            }
            CloseButtonHoldTick::Cancelled => {
                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                false
            }
        }
    }

    /// Focuses `session_id` on single left mouse-down in the Left Sessions Sidebar (Expanded or Condensed)
    /// and arms a threshold-gated drag-reorder/drag-to-folder interaction when reordering or folders are available.
    ///
    /// External-app activation is deferred until sub-threshold mouse-up whenever drag is armed so raising
    /// an external macOS app does not deactivate OwO Mux and cancel the drag before pointer movement starts.
    pub(crate) fn handle_sidebar_session_mouse_down(
        &mut self,
        session_id: SessionId,
        source_index: usize,
        press_y_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drag_candidate = {
            let controller = self.runtime.controller();
            let sessions = controller.sessions();
            let can_drag = count_sidebar_sessions(sessions) > 1 || !controller.folders().is_empty();
            can_drag
                .then(|| {
                    sessions
                        .get(source_index)
                        .filter(|session| session.id == session_id && !session.is_helper)
                        .map(|_| source_index)
                        .or_else(|| {
                            sessions
                                .iter()
                                .position(|session| session.id == session_id && !session.is_helper)
                        })
                        .and_then(|resolved_index| {
                            SessionDragReorderState::begin(session_id, resolved_index, press_y_px)
                        })
                })
                .flatten()
        };
        let activate_external_app = drag_candidate.is_none();
        self.focus_session_by_id_with_activation(session_id, activate_external_app, window, cx);
        if let Some(drag) = drag_candidate {
            self.sidebar_drag = Some(drag);
            // Explicitly notify `SidebarPanelView` so an earlier `pending_scoped_shell_notify`
            // in the same tick cannot swallow the cached sidebar repaint.
            self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        }
    }

    /// Handles left mouse-down on a Sidebar folder header or Condensed folder tile.
    ///
    /// Ignores presses while that folder is currently inline-renaming, arms threshold-gated
    /// folder drag-reordering when multiple folders exist (deferring collapse/expand toggle to
    /// sub-threshold mouse-up), or toggles collapse immediately when only one folder exists.
    pub(crate) fn handle_sidebar_folder_mouse_down(
        &mut self,
        folder_id: &str,
        press_y_px: f32,
        cx: &mut Context<Self>,
    ) {
        let is_renaming_this_folder = self.sidebar_rename.as_ref().is_some_and(|rename| {
            matches!(
                rename.target(),
                SidebarRenameTarget::Folder(target_id) if target_id == folder_id
            )
        });
        if is_renaming_this_folder {
            return;
        }
        let folders = self.runtime.controller().folders();
        let Some(source_index) = folders.iter().position(|folder| folder.id == folder_id) else {
            return;
        };
        if folders.len() > 1
            && let Some(drag) =
                SessionDragReorderState::begin_folder(folder_id, source_index, press_y_px)
        {
            self.dismiss_transient_overlays(cx);
            self.sidebar_drag = Some(drag);
            self.notify_panels(
                PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        } else {
            self.toggle_folder_collapsed(folder_id, cx);
        }
    }

    /// Enters inline rename mode on `session_id`'s Sidebar row, auto-expanding a Condensed Sidebar first
    /// so the inline editor is visible and focusing the shell so all keystrokes stay out of the PTY.
    pub(crate) fn start_session_rename(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_title) = self
            .runtime
            .controller()
            .session(session_id)
            .map(|session| session.title.clone())
        else {
            return;
        };
        if self.sidebar_mode != SidebarMode::Expanded
            && !self.set_sidebar_mode(SidebarMode::Expanded, cx)
        {
            cx.notify();
            return;
        }
        self.dismiss_transient_overlays(cx);
        self.sidebar_rename = Some(InlineSidebarRename::for_session(session_id, &current_title));
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Enters inline rename mode on `folder_id`'s Sidebar header, auto-expanding a Condensed Sidebar first
    /// so the inline editor is visible and focusing the shell so all keystrokes stay out of the PTY.
    pub(crate) fn start_folder_rename(
        &mut self,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_name) = self
            .runtime
            .controller()
            .folder(folder_id)
            .map(|folder| folder.name.clone())
        else {
            return;
        };
        if self.sidebar_mode != SidebarMode::Expanded
            && !self.set_sidebar_mode(SidebarMode::Expanded, cx)
        {
            cx.notify();
            return;
        }
        self.dismiss_transient_overlays(cx);
        self.sidebar_rename = Some(InlineSidebarRename::for_folder(folder_id, &current_name));
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Creates a new Sidebar Session folder with `DEFAULT_NEW_FOLDER_NAME`, persists `sessions.json`, and opens inline rename on it.
    pub(crate) fn create_folder_and_start_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays(cx);
        match self.runtime.create_folder(DEFAULT_NEW_FOLDER_NAME) {
            Ok(folder) => {
                self.last_error = None;
                self.persist_sessions_now();
                self.sync_owod_live_state(self.elapsed_ms());
                self.start_folder_rename(&folder.id, window, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
                cx.notify();
            }
        }
    }

    /// Creates a new Sidebar Session folder containing `session_id`, persists `sessions.json`, and opens inline rename on it.
    pub(crate) fn create_folder_with_session_and_start_rename(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().session(session_id).is_none() {
            return;
        }
        self.dismiss_transient_overlays(cx);
        match self.runtime.create_folder(DEFAULT_NEW_FOLDER_NAME) {
            Ok(folder) => {
                if let Err(err) = self
                    .runtime
                    .set_session_folder(session_id, Some(&folder.id))
                {
                    self.set_last_error("cockpit.sidebar", err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.persist_sessions_now();
                self.sync_owod_live_state(self.elapsed_ms());
                self.start_folder_rename(&folder.id, window, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
                cx.notify();
            }
        }
    }

    /// Toggles the collapsed state of `folder_id` and persists `sessions.json`.
    pub(crate) fn toggle_folder_collapsed(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        self.dismiss_transient_overlays(cx);
        match self.runtime.toggle_folder_collapsed(folder_id) {
            Ok(_) => {
                self.last_error = None;
                self.persist_sessions_now();
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        cx.notify();
    }

    /// Moves `session_id` into `folder_id` (expanding that folder) or back to root (`None`) and persists `sessions.json`.
    pub(crate) fn move_session_to_folder(
        &mut self,
        session_id: SessionId,
        folder_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays(cx);
        match self.runtime.set_session_folder(session_id, folder_id) {
            Ok(changed) => {
                let expanded_changed = if let Some(target_folder_id) = folder_id {
                    match self.runtime.set_folder_collapsed(target_folder_id, false) {
                        Ok(expanded) => expanded,
                        Err(err) => {
                            eprintln!("owo-mux failed to expand folder {target_folder_id}: {err}");
                            false
                        }
                    }
                } else {
                    false
                };
                self.last_error = None;
                if changed || expanded_changed {
                    self.persist_sessions_now();
                    self.sync_owod_live_state(self.elapsed_ms());
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        cx.notify();
    }

    /// Deletes `folder_id` and moves all child Sessions back to root without closing any Session, then persists `sessions.json`.
    pub(crate) fn ungroup_folder(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        self.dismiss_transient_overlays(cx);
        match self.runtime.delete_folder(folder_id) {
            Ok(_) => {
                self.last_error = None;
                self.persist_sessions_now();
                self.sync_owod_live_state(self.elapsed_ms());
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        cx.notify();
    }

    /// Restores keyboard focus and clears full selection inside the active inline rename field when clicked.
    pub(crate) fn focus_inline_rename_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_center_terminal(window, cx);
        if let Some(rename) = self.sidebar_rename.as_mut()
            && rename.is_all_selected()
        {
            rename.move_end();
            cx.notify();
        }
    }

    /// Opens the floating right-click context menu anchored to `position` for `target` (`PanelBackground`, `Folder`, or `Session`).
    pub(crate) fn open_sidebar_context_menu(
        &mut self,
        target: SidebarContextMenuTarget,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_valid = match &target {
            SidebarContextMenuTarget::PanelBackground
            | SidebarContextMenuTarget::QuickOpenLauncher => true,
            SidebarContextMenuTarget::Session(session_id) => {
                self.runtime.controller().session(*session_id).is_some()
            }
            SidebarContextMenuTarget::Folder(folder_id) => {
                self.runtime.controller().folder(folder_id).is_some()
            }
        };
        if !target_valid {
            return;
        }
        self.dismiss_transient_overlays(cx);
        self.sidebar_context_menu = Some((target, position));
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Opens or toggles the floating Buddy character picker beside `session_id`'s Sidebar row.
    ///
    /// Resolves a standalone custom Buddy or unlocked local-pack character by ID (`RULE-027`).
    pub(super) fn resolve_custom_or_pack_character(
        &self,
        id: &str,
    ) -> Option<Arc<CustomBuddyCharacter>> {
        resolve_buddy_character_by_id(&self.custom_buddy_characters, &self.local_buddy_packs, id)
    }

    /// Applies an unlocked local Buddy pack workspace-wide to non-overridden Sessions without clearing overrides.
    pub(crate) fn set_active_local_pack(&mut self, pack_id: &str, cx: &mut Context<Self>) {
        let Some(pack) = self
            .local_buddy_packs
            .iter()
            .find(|pack| pack.id() == pack_id)
            .cloned()
        else {
            return;
        };
        if self.buddies.controller.active_local_pack_id() == Some(pack_id)
            && self.buddies.controller.active_custom_buddy().is_none()
        {
            return;
        }
        self.buddies.controller.set_active_local_pack(Some(pack));
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Applies an unlocked local Buddy pack workspace-wide and clears every per-Session sprite override.
    pub(crate) fn apply_local_pack_to_all(&mut self, pack_id: &str, cx: &mut Context<Self>) {
        let Some(pack) = self
            .local_buddy_packs
            .iter()
            .find(|pack| pack.id() == pack_id)
            .cloned()
        else {
            return;
        };
        self.buddies.controller.set_active_local_pack(Some(pack));
        self.buddies.controller.clear_all_sprite_overrides();
        for (_, pending) in &mut self.pending_remote_sessions {
            pending.buddy_icon = None;
            pending.buddy_species = None;
            pending.custom_buddy_id = None;
        }
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Switches the workspace-wide active Icon Pack live, immediately re-skinning all non-overridden Sessions.
    pub(crate) fn set_active_icon_pack(&mut self, pack: IconPackId, cx: &mut Context<Self>) {
        if self.buddies.controller.active_pack() == pack
            && self.app_settings.icon_pack == pack
            && self.buddies.controller.active_custom_buddy().is_none()
            && self.buddies.controller.active_local_pack().is_none()
        {
            return;
        }
        self.buddies.controller.set_active_pack(pack);
        self.app_settings.icon_pack = pack;
        self.persist_settings_now();
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Switches the workspace-wide active Icon Pack and clears every per-Session sprite override
    /// so all open Sessions immediately display `pack` while preserving custom Buddy notes.
    pub(crate) fn apply_icon_pack_to_all(&mut self, pack: IconPackId, cx: &mut Context<Self>) {
        let had_custom_workspace = self.buddies.controller.active_custom_buddy().is_some()
            || self.buddies.controller.active_local_pack().is_some();
        if !apply_icon_pack_to_all_state(
            &mut self.buddies.controller,
            &mut self.app_settings,
            &mut self.pending_remote_sessions,
            pack,
        ) && !had_custom_workspace
        {
            return;
        }
        if had_custom_workspace {
            self.buddies.controller.set_active_pack(pack);
            self.buddies.controller.clear_all_sprite_overrides();
        }
        self.persist_settings_now();
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Commits a non-blank manual Session or Folder rename (blank keeps the existing title), persists `sessions.json`, and returns focus to the terminal.
    pub(super) fn apply_inline_rename_outcome(
        &mut self,
        outcome: InlineSidebarRenameOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            InlineSidebarRenameOutcome::Continue => {}
            InlineSidebarRenameOutcome::Cancel => {
                self.sidebar_rename = None;
                self.focus_center_terminal(window, cx);
            }
            InlineSidebarRenameOutcome::Commit(SidebarRenameTarget::Session(session_id), title) => {
                self.sidebar_rename = None;
                match self.runtime.rename_session(session_id, title) {
                    Ok(()) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                        self.maybe_offer_agent_rename_sync_toast(session_id, cx);
                    }
                    Err(CoreError::EmptySessionTitle) => {}
                    Err(err) => {
                        self.set_last_error("cockpit.sidebar", err.to_string());
                    }
                }
                self.focus_center_terminal(window, cx);
            }
            InlineSidebarRenameOutcome::Commit(SidebarRenameTarget::Folder(folder_id), name) => {
                self.sidebar_rename = None;
                match self.runtime.rename_folder(&folder_id, name) {
                    Ok(()) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                    }
                    Err(CoreError::EmptyFolderName) => {}
                    Err(err) => {
                        self.set_last_error("cockpit.sidebar", err.to_string());
                    }
                }
                self.focus_center_terminal(window, cx);
            }
        }
        cx.notify();
    }

    /// Reconciles `WKWebView` visibility, active resize drag, Dispatch launcher state,
    /// stale Tickets auto-refresh on reveal, and deadline timer rescheduling after right-drawer changes.
    pub(super) fn sync_right_drawer_side_effects(&mut self, cx: &mut Context<Self>) {
        self.right_drawer_resize.end_drag();
        let no_context_override = self.active_context_override.is_none();
        let controller = self.runtime.controller();
        let tickets_visible =
            no_context_override && controller.is_panel_visible(PanelSlot::Tickets);
        let was_tickets_visible = self.tickets_was_visible;
        self.tickets_was_visible = tickets_visible;
        let artifacts_visible =
            no_context_override && controller.is_panel_visible(PanelSlot::Artifact);
        let was_artifacts_visible = self.artifacts_was_visible;
        self.artifacts_was_visible = artifacts_visible;
        let right_drawer_hidden = controller.active_right_drawer_tab().is_none();
        self.sync_modal_webview_occlusion();
        self.sync_terminal_drop_bridge_acceptance(cx);
        if right_drawer_hidden {
            self.dismiss_artifact_hover_preview_internal();
        }
        if !tickets_visible {
            self.tickets.cancel_dispatch();
            self.tickets.dismiss_runbook_popover();
        }
        if !was_tickets_visible && tickets_visible {
            self.sync_unprobed_session_repos(cx);
            self.maybe_auto_refresh_stale_tickets(cx);
        }
        if !was_artifacts_visible && artifacts_visible {
            self.reconcile_active_session_artifacts(false, cx);
        }
        if !right_drawer_hidden && !self.any_session_breathing() {
            self.sidebar_breathing_next_ms = None;
        }
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        self.reschedule_deadline_timer(cx);
    }

    /// Resolves the effective `SidebarMode` for `viewport_width_px`, auto-condensing when `< 824 px` and the Right Drawer is open.
    pub(super) fn effective_sidebar_mode_for_viewport(&self, viewport_width_px: f32) -> SidebarMode {
        let right_drawer_open = self.runtime.controller().active_right_drawer_tab().is_some();
        crate::theme::effective_sidebar_mode(self.sidebar_mode, viewport_width_px, right_drawer_open)
    }

    /// Returns the effective logical pixel width occupied by the Left Sessions Sidebar for `viewport_width_px`.
    pub(super) fn effective_sidebar_width_px(&self, viewport_width_px: f32) -> f32 {
        sidebar_width_px(self.effective_sidebar_mode_for_viewport(viewport_width_px))
    }

    /// Runs shared side effects after any `SidebarMode` change: dismisses incompatible overlays,
    /// invalidates the docked Artifact `WKWebView` host, persists `sessions.json`, and reschedules the deadline timer (`RULE-027`).
    pub(super) fn finish_sidebar_mode_change(&mut self, cx: &mut Context<Self>) {
        dismiss_sidebar_overlays_for_mode(
            self.sidebar_mode,
            &mut self.sidebar_rename,
            &mut self.sidebar_context_menu,
        );
        self.sidebar_drag = None;
        self.close_button_hold = None;
        let _ = self.dismiss_all_terminal_context_menus(cx);
        self.artifact_panel.invalidate_bounds();
        self.persist_sessions_now();
        self.reschedule_deadline_timer(cx);
    }

    /// Applies `SidebarMode::Expanded` via `apply_sidebar_mode_transition`, running shared side effects when the mode changed
    /// and recording any backend error in `last_error` (`RULE-027`). Returns `true` on success.
    pub(super) fn set_sidebar_mode(
        &mut self,
        _next_mode: SidebarMode,
        cx: &mut Context<Self>,
    ) -> bool {
        match apply_sidebar_mode_transition(
            &mut self.runtime,
            &mut self.sidebar_mode,
            SidebarMode::Expanded,
        ) {
            Ok(changed) => {
                self.last_error = None;
                if changed {
                    self.finish_sidebar_mode_change(cx);
                }
                true
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
                false
            }
        }
    }

    /// Ensures the Left Sidebar is `Expanded` and Right Drawer is visible (legacy `control.sock` compatibility).
    pub(super) fn cycle_panel_layout_panels_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let sidebar_ok = if self.sidebar_mode != SidebarMode::Expanded {
            self.set_sidebar_mode(SidebarMode::Expanded, cx)
        } else {
            true
        };
        if !sidebar_ok {
            cx.notify();
            return;
        }
        if self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_none()
        {
            self.toggle_right_drawer_inner(window, cx);
        } else {
            if let Some(window) = window {
                self.focus_center_terminal(window, cx);
            }
            cx.notify();
        }
    }

    /// Begins a right-drawer width drag on single-click or resets the drawer to its default width on double-click.
    pub(crate) fn handle_right_drawer_resize_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_tab = self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .unwrap_or_else(|| self.runtime.controller().last_right_drawer_tab());
        self.dismiss_transient_overlays(cx);
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.selection.end_drag());
        }

        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.effective_sidebar_width_px(viewport_width_px);
        match self.right_drawer_resize.handle_divider_mouse_down(
            active_tab,
            f32::from(event.position.x),
            event.click_count,
            viewport_width_px,
            sidebar_width_px,
        ) {
            ResizeDividerMouseDownOutcome::StartedDrag => {}
            ResizeDividerMouseDownOutcome::ResetToDefault => {
                self.artifact_panel.invalidate_bounds();
                self.focus_center_terminal(window, cx);
            }
            ResizeDividerMouseDownOutcome::Ignored => {
                self.artifact_panel.invalidate_bounds();
            }
        }
        cx.notify();
    }

    /// Ensures the unified right drawer is open on its last active tab (never hides to `0 px`).
    pub(super) fn toggle_right_drawer_inner(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_some()
        {
            if let Some(window) = window {
                self.focus_center_terminal(window, cx);
            }
            cx.notify();
            return;
        }
        if !self.effective_speak_transcripts_enabled() {
            self.runtime.reset_last_right_drawer_tab_if_transcripts();
        }
        match self.runtime.toggle_right_drawer() {
            Ok(active_tab) => {
                if active_tab.is_none()
                    && let Some(window) = window.as_deref_mut()
                {
                    self.focus_center_terminal(window, cx);
                }
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if active_tab == Some(RightDrawerTab::Transcripts)
                    && self.should_probe_speak_bridge()
                {
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                if active_tab != Some(RightDrawerTab::Artifact)
                    && let Some(window) = window
                {
                    self.focus_center_terminal(window, cx);
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        cx.notify();
    }

    /// Opens the unified right drawer on `tab` (`Tickets`, `Artifacts`, or `Dictation`), hiding sibling tabs cleanly.
    pub(crate) fn select_right_drawer_tab(
        &mut self,
        tab: RightDrawerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_override = None;
        let effective_tab =
            if tab == RightDrawerTab::Transcripts && !self.effective_speak_transcripts_enabled() {
                RightDrawerTab::Tickets
            } else {
                tab
            };
        match self.runtime.select_right_drawer_tab(effective_tab) {
            Ok(()) => {
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if effective_tab == RightDrawerTab::Transcripts && self.should_probe_speak_bridge()
                {
                    if self.transcripts_panel.status.is_none()
                        && self.transcripts_panel.security_error.is_none()
                        && !self.speak_fetch_in_flight
                    {
                        self.launch_owo_speak_and_repoll(cx);
                    }
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                if effective_tab != RightDrawerTab::Artifact
                    || self.helper_terminal_pane.read(cx).is_focused()
                {
                    self.focus_center_terminal(window, cx);
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        cx.notify();
    }

    /// Activates an item clicked in the Left Sidebar `MENUS` section.
    pub(crate) fn activate_sidebar_menu_target(
        &mut self,
        target: SidebarMenuTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays(cx);
        match target {
            SidebarMenuTarget::ActiveArtifact { path, title } => {
                if let Err(err) = self.center_webview.open_local_artifact(path, title) {
                    self.set_last_error("cockpit.sidebar", err.to_string());
                }
                self.sync_modal_webview_occlusion();
                self.sync_terminal_drop_bridge_acceptance(cx);
                self.notify_panels(
                    PanelDirtyMask::SIDEBAR
                        .union(PanelDirtyMask::TERMINAL)
                        .union(PanelDirtyMask::SHELL_CHROME),
                    cx,
                );
            }
            SidebarMenuTarget::ConfiguredApp { app_id } => {
                if let Err(err) = self.launch_or_focus_configured_app(&app_id, Some(window), cx) {
                    self.set_last_error("cockpit.sidebar", err.to_string());
                }
                cx.notify();
                return;
            }
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Closes and removes the ephemeral sidebar artifact tab matching `target`, returning to Terminal if it was active.
    pub(crate) fn close_sidebar_menu_tab(
        &mut self,
        target: SidebarMenuTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.center_webview.close_tab(&target) {
            self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
            self.sync_terminal_drop_bridge_acceptance(cx);
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Updates right-drawer width from a window-level capture pointer move while dragging the resize divider.
    pub(super) fn handle_resize_drag_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.effective_sidebar_width_px(viewport_width_px);
        let changed = self.right_drawer_resize.handle_mouse_move(
            f32::from(event.position.x),
            event.dragging(),
            viewport_width_px,
            sidebar_width_px,
        );
        if !self.right_drawer_resize.is_dragging() {
            self.artifact_panel.invalidate_bounds();
        }
        if changed {
            cx.notify();
        }
    }

    /// Updates an armed or active Sidebar Session or Folder drag from a capture or root pointer move,
    /// returning `true` when a drag interaction consumed the event.
    pub(super) fn handle_sidebar_drag_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut drag) = self.sidebar_drag.clone() else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.sidebar_drag = None;
            self.notify_panels(
                PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
            return true;
        }
        let controller = self.runtime.controller();
        let resolved = match &drag.source {
            SidebarDragSource::Session(session_id) => {
                let sessions = controller.sessions();
                let session_count = sessions.len();
                let can_drag =
                    count_sidebar_sessions(sessions) > 1 || !controller.folders().is_empty();
                can_drag
                    .then(|| {
                        sessions
                            .iter()
                            .position(|session| session.id == *session_id && !session.is_helper)
                            .map(|index| (index, session_count))
                    })
                    .flatten()
            }
            SidebarDragSource::Folder(folder_id) => {
                let folders = controller.folders();
                let folder_count = folders.len();
                (folder_count > 1)
                    .then(|| {
                        folders
                            .iter()
                            .position(|folder| folder.id == *folder_id)
                            .map(|index| (index, folder_count))
                    })
                    .flatten()
            }
        };
        let Some((current_source_index, item_count)) = resolved else {
            self.sidebar_drag = None;
            self.notify_panels(
                PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
            return true;
        };
        let previous_y_px = drag.current_y_px;
        drag.source_index = current_source_index;
        let spans = self.sidebar_item_spans.borrow();
        let visual_changed = drag.update_pointer(f32::from(event.position.y), &spans, item_count);
        drop(spans);
        let ghost_moved = drag.is_dragging && (drag.current_y_px - previous_y_px).abs() >= 1.0;
        let newly_armed_folder_expand = drag.sync_collapsed_folder_hover(
            |folder_id| {
                self.runtime
                    .controller()
                    .folder(folder_id)
                    .is_some_and(|folder| folder.collapsed)
            },
            Instant::now(),
        );
        self.sidebar_drag = Some(drag);
        if let Some((_, generation)) = newly_armed_folder_expand {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(crate::panels::FOLDER_DRAG_AUTO_EXPAND_DURATION)
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.try_auto_expand_hovered_folder(generation, Instant::now(), cx);
                });
            })
            .detach();
        }
        if visual_changed || ghost_moved {
            self.notify_panels(
                PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        true
    }

    /// Auto-expands a collapsed Sidebar folder when a drag has hovered over it for `400 ms` (`#678`).
    pub(crate) fn try_auto_expand_hovered_folder(
        &mut self,
        generation: u64,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let folder_to_expand = {
            let Some(drag) = self.sidebar_drag.as_mut() else {
                return false;
            };
            let controller = self.runtime.controller();
            drag.take_ready_auto_expand_folder(
                generation,
                |folder_id| controller.folder(folder_id).is_some_and(|f| f.collapsed),
                now,
            )
        };
        let Some(folder_id) = folder_to_expand else {
            return false;
        };
        self.toggle_folder_collapsed(&folder_id, cx);
        true
    }

    /// Finalizes an armed or active Sidebar Session or Folder drag on left mouse-up, committing any reorder,
    /// folder assignment, new-folder grouping, sub-threshold folder collapse toggle, or deferred external-app
    /// activation and persisting `sessions.json`; returns `true` when consumed.
    pub(super) fn handle_sidebar_drag_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != MouseButton::Left || self.sidebar_drag.is_none() {
            return false;
        }
        let deferred_external_activation = deferred_external_app_activation_on_mouse_up(
            self.runtime.controller(),
            self.sidebar_drag.as_ref(),
        );
        match commit_sidebar_drag_drop(
            &mut self.sidebar_drag,
            &mut self.runtime,
            &mut self.live_saved_session_slots,
            &mut self.user_reordered_sessions,
        ) {
            Ok(SidebarDragCommitOutcome::CreatedFolder(folder_id)) => {
                self.last_error = None;
                self.persist_sessions_now();
                if self.sidebar_mode == SidebarMode::Expanded {
                    self.start_folder_rename(&folder_id, window, cx);
                }
            }
            Ok(SidebarDragCommitOutcome::ToggleFolder(folder_id)) => {
                self.toggle_folder_collapsed(&folder_id, cx);
            }
            Ok(SidebarDragCommitOutcome::Moved) => {
                self.last_error = None;
                self.persist_sessions_now();
            }
            Ok(SidebarDragCommitOutcome::NoOp) => {
                if let Some(session_id) = deferred_external_activation {
                    self.activate_external_app_for_session(session_id);
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.sidebar", err.to_string());
            }
        }
        self.notify_panels(
            PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        true
    }

    /// Renders the floating right-click context menu for Sidebar background, Folder headers, or Session rows.
    pub(super) fn render_sidebar_context_menu(
        &self,
        target: SidebarContextMenuTarget,
        click_position: Point<Pixels>,
        viewport_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = self.theme_colors;
        let default_agent = self.tickets.resolved_default_agent();
        let entries = build_sidebar_context_menu_entries(
            &target,
            self.runtime.controller(),
            &self.tickets.config.agents,
            &default_agent,
            &self.tickets.installed_agents,
        );
        let popover_rows = build_sidebar_popover_rows(&target, &entries);
        let menu_width_px = SIDEBAR_CONTEXT_MENU_WIDTH_PX.max(SIDEBAR_POPOVER_MIN_WIDTH_PX);
        let max_menu_height_px = (f32::from(viewport_size.height) - 24.0).max(160.0);
        let menu_height_px =
            estimate_sidebar_popover_height(&popover_rows).min(max_menu_height_px);
        let (menu_x, menu_y) = clamp_menu_origin(
            f32::from(click_position.x),
            f32::from(click_position.y),
            menu_width_px,
            menu_height_px,
            f32::from(viewport_size.width),
            f32::from(viewport_size.height),
        );
        let _ = click_position;

        let mut menu = div()
            .id("sidebar-context-menu")
            .occlude()
            .absolute()
            .left(px(menu_x))
            .top(px(menu_y))
            .w(px(menu_width_px))
            .max_h(px(max_menu_height_px))
            .overflow_y_scroll()
            .p_1()
            .rounded_lg()
            .bg(rgb(colors.bg_panel))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .shadow(popover_level_3_shadow())
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Middle, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            });

        for (entry_index, row) in popover_rows.into_iter().enumerate() {
            match row {
                SidebarPopoverRow::SectionHeader(title) => {
                    menu = menu.child(
                        div()
                            .px_2()
                            .pt_1p5()
                            .pb_0p5()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text_muted))
                            .child(title),
                    );
                }
                SidebarPopoverRow::Divider => {
                    menu = menu.child(div().h_px().mx_1().my_1().bg(rgb(colors.border_subtle)));
                }
                SidebarPopoverRow::Action {
                    id,
                    icon,
                    label,
                    shortcut,
                    destructive,
                    action,
                } => {
                    let text_color = if destructive {
                        colors.status_error
                    } else {
                        colors.text_primary
                    };
                    let icon_color = if destructive {
                        colors.status_error
                    } else {
                        colors.text_muted
                    };
                    let element_id = gpui::SharedString::from(format!("{id}-{entry_index}"));
                    menu = menu.child(
                        div()
                            .id(element_id)
                            .px_2()
                            .py_1()
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(text_color))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.sidebar_context_menu = None;
                                    match &action {
                                        SidebarContextMenuAction::CreateSession => {
                                            shell.spawn_new_session_on_active_or_default_host(
                                                window, cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CreateAgent {
                                            profile_id,
                                            folder_id,
                                        } => {
                                            shell.spawn_new_agent_session(
                                                profile_id,
                                                folder_id.as_deref(),
                                                window,
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CreateFolder => {
                                            shell.create_folder_and_start_rename(window, cx);
                                        }
                                        SidebarContextMenuAction::CreateSessionInFolder(
                                            folder_id,
                                        ) => {
                                            shell
                                                .spawn_new_session_in_folder(folder_id, window, cx);
                                        }
                                        SidebarContextMenuAction::RenameFolder(folder_id) => {
                                            shell.start_folder_rename(folder_id, window, cx);
                                        }
                                        SidebarContextMenuAction::ToggleFolderCollapsed(
                                            folder_id,
                                        ) => {
                                            shell.toggle_folder_collapsed(folder_id, cx);
                                        }
                                        SidebarContextMenuAction::UngroupFolder(folder_id) => {
                                            shell.ungroup_folder(folder_id, cx);
                                        }
                                        SidebarContextMenuAction::RenameSession(session_id) => {
                                            shell.start_session_rename(*session_id, window, cx);
                                        }
                                        SidebarContextMenuAction::CreateFolderWithSession(
                                            session_id,
                                        ) => {
                                            shell.create_folder_with_session_and_start_rename(
                                                *session_id,
                                                window,
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::MoveSessionToFolder(
                                            session_id,
                                            folder_id,
                                        ) => {
                                            shell.move_session_to_folder(
                                                *session_id,
                                                folder_id.as_deref(),
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CloseSession(session_id) => {
                                            shell.close_session_by_id(*session_id, window, cx);
                                        }
                                        SidebarContextMenuAction::NewBrowser => {
                                            if let Err(err) = shell.browser_navigate_url(
                                                "about:blank".to_string(),
                                                Some("Browser".to_string()),
                                                cx,
                                            ) {
                                                shell.set_last_error(
                                                    "cockpit.sidebar",
                                                    err.to_string(),
                                                );
                                            }
                                            cx.notify();
                                        }
                                        SidebarContextMenuAction::OpenUiSurface(surface) => {
                                            if let Err(err) = shell.open_ui_webview_session(
                                                OwOUiWebViewTarget {
                                                    surface: *surface,
                                                    path: None,
                                                },
                                                Some(&mut *window),
                                                cx,
                                            ) {
                                                shell.set_last_error(
                                                    "cockpit.sidebar",
                                                    err.to_string(),
                                                );
                                            }
                                            shell.focus_center_terminal(window, cx);
                                            cx.notify();
                                        }
                                        SidebarContextMenuAction::LaunchSuite(slug) => {
                                            if let Err(err) = shell.open_suite_inner(
                                                slug,
                                                None,
                                                None,
                                                Some(window),
                                                cx,
                                            ) {
                                                shell.set_last_error(
                                                    "cockpit.sidebar",
                                                    err.to_string(),
                                                );
                                                cx.notify();
                                            }
                                        }
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .w(px(SIDEBAR_POPOVER_ICON_SLOT_PX))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.0))
                                            .text_color(rgb(icon_color))
                                            .child(icon),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .child(label),
                                    ),
                            )
                            .when_some(shortcut, |el, hint| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(owo_mux_core::DEFAULT_TERMINAL_FONT_FAMILY)
                                        .text_size(px(10.0))
                                        .text_color(rgb(colors.text_muted))
                                        .child(hint),
                                )
                            }),
                    );
                }
            }
        }

        menu
    }

    /// Marks every clearable user Session so the upcoming `Clear All` / `Close All` batch kills
    /// its underlying local or remote `tmux` pane/session instead of merely detaching it.
    pub(super) fn mark_clearable_sessions_force_kill_tmux(&mut self) {
        let user_session_ids = clearable_user_session_ids(self.runtime.controller());
        let backend = self.runtime.session_backend_mut();
        for session_id in user_session_ids {
            backend.mark_force_kill_on_close(session_id);
        }
    }
}

#[cfg(test)]
mod popover_tests {
    use super::*;

    #[test]
    fn quick_open_popover_projects_section_headers_icons_and_right_aligned_shortcuts() {
        let controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::QuickOpenLauncher,
            &controller,
            AgentRegistry::builtin_ref(),
            "claude",
            &HashSet::new(),
        );
        let rows = build_sidebar_popover_rows(&SidebarContextMenuTarget::QuickOpenLauncher, &entries);

        assert_eq!(rows.first(), Some(&SidebarPopoverRow::SectionHeader("CREATE")));
        assert!(rows.contains(&SidebarPopoverRow::SectionHeader("SUITES")));
        assert!(rows.contains(&SidebarPopoverRow::SectionHeader("OWO TOOLS")));
        assert!(rows.iter().any(|row| matches!(
            row,
            SidebarPopoverRow::Action {
                label,
                shortcut: Some("⌘N"),
                icon: "❯",
                action: SidebarContextMenuAction::CreateSession,
                ..
            } if label == "New Terminal"
        )));
        assert!(estimate_sidebar_popover_height(&rows) > estimate_sidebar_context_menu_height(&entries));
        let shadows = popover_level_3_shadow();
        assert_eq!(shadows.len(), 1);
        assert_eq!(f32::from(shadows[0].offset.y), 20.0);
        assert_eq!(f32::from(shadows[0].blur_radius), 48.0);
    }

    #[test]
    fn panel_background_popover_includes_quick_open_options_accurate_headers_and_clamps_cleanly() {
        let controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let active_suites = super::super::coupled_driver::load_active_suites_config().suites;

        // Without secondary agents: NEW, (SUITES if configured), OWO TOOLS — never AGENTS.
        let entries_no_extra = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::PanelBackground,
            &controller,
            AgentRegistry::builtin_ref(),
            "claude",
            &HashSet::new(),
        );
        assert!(entries_no_extra.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::NewBrowser,
                ..
            } if label == "New Browser"
        )));
        for suite in &active_suites {
            let expected = format!("Launch Suite: {}", suite.label);
            assert!(
                entries_no_extra.iter().any(|entry| matches!(
                    entry,
                    SidebarContextMenuEntry::Action {
                        label,
                        action: SidebarContextMenuAction::LaunchSuite(slug),
                        ..
                    } if label == &expected && slug == &suite.slug
                )),
                "missing suite `{expected}` in PanelBackground menu"
            );
        }
        for tool in owo_mux_core::OWO_QUICK_OPEN_TOOLS {
            let expected = format!("Open {}", tool.label);
            assert!(
                entries_no_extra.iter().any(|entry| matches!(
                    entry,
                    SidebarContextMenuEntry::Action {
                        label,
                        action: SidebarContextMenuAction::OpenUiSurface(surface),
                        ..
                    } if label == &expected && *surface == tool.surface
                )),
                "missing OwO tool `{expected}` in PanelBackground menu"
            );
        }

        let rows_no_extra = build_sidebar_popover_rows(
            &SidebarContextMenuTarget::PanelBackground,
            &entries_no_extra,
        );
        let headers_no_extra: Vec<&str> = rows_no_extra
            .iter()
            .filter_map(|row| match row {
                SidebarPopoverRow::SectionHeader(title) => Some(*title),
                _ => None,
            })
            .collect();
        let expected_headers_no_extra = if active_suites.is_empty() {
            vec!["NEW", "OWO TOOLS"]
        } else {
            vec!["NEW", "SUITES", "OWO TOOLS"]
        };
        assert_eq!(headers_no_extra, expected_headers_no_extra);
        assert!(
            !rows_no_extra
                .windows(2)
                .any(|pair| matches!(pair, [SidebarPopoverRow::Divider, SidebarPopoverRow::Divider])),
            "unexpected consecutive dividers in PanelBackground popover"
        );

        // With secondary agents: NEW, AGENTS, (SUITES if configured), OWO TOOLS.
        let installed = HashSet::from(["claude".to_string(), "codex".to_string()]);
        let entries_with_extra = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::PanelBackground,
            &controller,
            AgentRegistry::builtin_ref(),
            "claude",
            &installed,
        );
        let rows_with_extra = build_sidebar_popover_rows(
            &SidebarContextMenuTarget::PanelBackground,
            &entries_with_extra,
        );
        let headers_with_extra: Vec<&str> = rows_with_extra
            .iter()
            .filter_map(|row| match row {
                SidebarPopoverRow::SectionHeader(title) => Some(*title),
                _ => None,
            })
            .collect();
        let expected_headers_with_extra = if active_suites.is_empty() {
            vec!["NEW", "AGENTS", "OWO TOOLS"]
        } else {
            vec!["NEW", "AGENTS", "SUITES", "OWO TOOLS"]
        };
        assert_eq!(headers_with_extra, expected_headers_with_extra);

        // Empty-suites edge case: shared helper omits SUITES divider and section headers stay accurate.
        let mut entries_without_suites = vec![SidebarContextMenuEntry::Action {
            id: "sidebar-context-new-folder",
            label: "New Folder".into(),
            destructive: false,
            action: SidebarContextMenuAction::CreateFolder,
        }];
        append_quick_open_suite_and_tool_entries(&mut entries_without_suites, Vec::new());
        let rows_without_suites = build_sidebar_popover_rows(
            &SidebarContextMenuTarget::PanelBackground,
            &entries_without_suites,
        );
        let headers_without_suites: Vec<&str> = rows_without_suites
            .iter()
            .filter_map(|row| match row {
                SidebarPopoverRow::SectionHeader(title) => Some(*title),
                _ => None,
            })
            .collect();
        assert_eq!(headers_without_suites, vec!["NEW", "OWO TOOLS"]);
        assert!(
            !rows_without_suites
                .windows(2)
                .any(|pair| matches!(pair, [SidebarPopoverRow::Divider, SidebarPopoverRow::Divider])),
            "unexpected consecutive dividers when suites are empty"
        );

        entries_without_suites[0] = SidebarContextMenuEntry::Action {
            id: "sidebar-launcher-new-terminal",
            label: "New Terminal (⌘N)".into(),
            destructive: false,
            action: SidebarContextMenuAction::CreateSession,
        };
        let quick_open_rows_without_suites = build_sidebar_popover_rows(
            &SidebarContextMenuTarget::QuickOpenLauncher,
            &entries_without_suites,
        );
        let quick_open_headers_without_suites: Vec<&str> = quick_open_rows_without_suites
            .iter()
            .filter_map(|row| match row {
                SidebarPopoverRow::SectionHeader(title) => Some(*title),
                _ => None,
            })
            .collect();
        assert_eq!(quick_open_headers_without_suites, vec!["CREATE", "OWO TOOLS"]);

        // Viewport clamping for the taller PanelBackground popover.
        let estimated_height = estimate_sidebar_popover_height(&rows_with_extra);
        assert!(estimated_height > estimate_sidebar_context_menu_height(&entries_with_extra));
        for viewport_h in [720.0_f32, 480.0_f32] {
            let max_menu_h = (viewport_h - 24.0).max(160.0);
            let clamped_h = estimated_height.min(max_menu_h);
            let menu_w = SIDEBAR_CONTEXT_MENU_WIDTH_PX.max(SIDEBAR_POPOVER_MIN_WIDTH_PX);
            let (x, y) = clamp_menu_origin(40.0, viewport_h - 20.0, menu_w, clamped_h, 1280.0, viewport_h);
            assert!(x >= 8.0 && x + menu_w <= 1280.0 - 8.0);
            assert!(y >= 8.0 && y + clamped_h <= viewport_h - 8.0);
        }
    }
}
