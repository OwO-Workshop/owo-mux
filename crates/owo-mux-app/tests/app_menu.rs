//! App menu bar and startup settings tests for the OwO Mux desktop shell.

use gpui::{MenuItem, OsAction, SystemMenuType};
use owo_mux_app::{
    APP_DISPLAY_NAME, LaunchWorkspacePresetAction, apply_startup_app_settings, build_app_menus,
    build_app_menus_with_workspaces,
};
use owo_mux_core::{
    AppSettings, BuddyIconId, BuddyStateController, CockpitRuntime, DefaultSidebarMode, Host,
    HostId, IconPackId, NotificationSettings, PanelSlot, SimSessionBackend, SimTerminalBackend,
    StandardBuddy, TerminalSize, ThemeColors, ThemePreset, WORKSPACE_PRESET_SCHEMA_VERSION,
    WorkspacePreset,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn macos_application_menu_includes_settings_services_and_separators() {
    assert_eq!(APP_DISPLAY_NAME, "OwO Mux");

    let menus = build_app_menus();
    assert_eq!(menus.len(), 3);
    let app_menu = &menus[0];
    assert_eq!(app_menu.name.as_ref(), "OwO Mux");
    assert_eq!(app_menu.items.len(), 11);

    assert!(matches!(
        &app_menu.items[0],
        MenuItem::Action { name, .. } if name.as_ref() == "Settings…"
    ));
    assert!(matches!(&app_menu.items[1], MenuItem::Separator));
    assert!(matches!(
        &app_menu.items[2],
        MenuItem::Action { name, .. } if name.as_ref() == "Command Palette…"
    ));
    assert!(matches!(
        &app_menu.items[3],
        MenuItem::Submenu(sub) if sub.name.as_ref() == "Workspaces" && sub.items.len() == 2
    ));
    assert!(matches!(
        &app_menu.items[4],
        MenuItem::Action { name, .. } if name.as_ref() == "Tickets Kanban Board"
    ));
    assert!(matches!(
        &app_menu.items[5],
        MenuItem::Action { name, .. } if name.as_ref() == "System Monitor"
    ));
    assert!(matches!(
        &app_menu.items[6],
        MenuItem::Action { name, .. } if name.as_ref() == "Reset Panel Layout"
    ));
    assert!(matches!(&app_menu.items[7], MenuItem::Separator));
    assert!(matches!(
        &app_menu.items[8],
        MenuItem::SystemMenu(os_menu)
            if os_menu.name.as_ref() == "Services"
                && os_menu.menu_type == SystemMenuType::Services
    ));
    assert!(matches!(&app_menu.items[9], MenuItem::Separator));
    assert!(matches!(
        &app_menu.items[10],
        MenuItem::Action { name, .. } if name.as_ref() == "Quit OwO Mux"
    ));

    let file_menu = &menus[1];
    assert_eq!(file_menu.name.as_ref(), "File");
    assert_eq!(file_menu.items.len(), 1);
    assert!(matches!(
        &file_menu.items[0],
        MenuItem::Submenu(sub) if sub.name.as_ref() == "Open Workspace" && sub.items.len() == 2
    ));

    let edit_menu = &menus[2];
    assert_eq!(edit_menu.name.as_ref(), "Edit");
    assert_eq!(edit_menu.items.len(), 8);
    assert!(matches!(
        &edit_menu.items[0],
        MenuItem::Action { name, os_action: Some(OsAction::Undo), .. } if name.as_ref() == "Undo"
    ));
    assert!(matches!(
        &edit_menu.items[1],
        MenuItem::Action { name, os_action: Some(OsAction::Redo), .. } if name.as_ref() == "Redo"
    ));
    assert!(matches!(&edit_menu.items[2], MenuItem::Separator));
    assert!(matches!(
        &edit_menu.items[3],
        MenuItem::Action { name, os_action: Some(OsAction::Cut), .. } if name.as_ref() == "Cut"
    ));
    assert!(matches!(
        &edit_menu.items[4],
        MenuItem::Action { name, os_action: Some(OsAction::Copy), .. } if name.as_ref() == "Copy"
    ));
    assert!(matches!(
        &edit_menu.items[5],
        MenuItem::Action { name, os_action: Some(OsAction::Paste), .. } if name.as_ref() == "Paste"
    ));
    assert!(matches!(&edit_menu.items[6], MenuItem::Separator));
    assert!(matches!(
        &edit_menu.items[7],
        MenuItem::Action { name, os_action: Some(OsAction::SelectAll), .. } if name.as_ref() == "Select All"
    ));
}

#[test]
fn build_app_menus_with_workspaces_populates_presets_and_manage_actions() -> TestResult {
    let presets = vec![
        WorkspacePreset {
            slug: "default".into(),
            schema_version: WORKSPACE_PRESET_SCHEMA_VERSION,
            label: "Default Workspace".into(),
            include: vec![],
            sessions: vec![],
        },
        WorkspacePreset {
            slug: "owo-work".into(),
            schema_version: WORKSPACE_PRESET_SCHEMA_VERSION,
            label: "OwO Work".into(),
            include: vec![],
            sessions: vec![],
        },
    ];

    let menus = build_app_menus_with_workspaces(&presets);
    assert_eq!(menus.len(), 3);
    assert_eq!(menus[0].name.as_ref(), "OwO Mux");
    assert_eq!(menus[1].name.as_ref(), "File");
    assert_eq!(menus[2].name.as_ref(), "Edit");

    let MenuItem::Submenu(workspaces) = &menus[0].items[3] else {
        return Err("expected Workspaces submenu at index 3".into());
    };
    assert_eq!(workspaces.name.as_ref(), "Workspaces");
    assert_eq!(workspaces.items.len(), 5);

    let MenuItem::Submenu(open_workspace) = &menus[1].items[0] else {
        return Err("expected Open Workspace submenu at File menu index 0".into());
    };
    assert_eq!(open_workspace.name.as_ref(), "Open Workspace");
    assert_eq!(open_workspace.items.len(), 5);

    for submenu in [workspaces, open_workspace] {
        match &submenu.items[0] {
            MenuItem::Action { name, action, .. } => {
                assert_eq!(name.as_ref(), "Default Workspace");
                assert!(action.partial_eq(&LaunchWorkspacePresetAction {
                    slug: "default".into(),
                }));
            }
            _ => return Err("expected preset action at index 0".into()),
        }
        match &submenu.items[1] {
            MenuItem::Action { name, action, .. } => {
                assert_eq!(name.as_ref(), "OwO Work");
                assert!(action.partial_eq(&LaunchWorkspacePresetAction {
                    slug: "owo-work".into(),
                }));
            }
            _ => return Err("expected preset action at index 1".into()),
        }
        assert!(matches!(&submenu.items[2], MenuItem::Separator));
        assert!(matches!(
            &submenu.items[3],
            MenuItem::Action { name, .. } if name.as_ref() == "Save Current Workspace"
        ));
        assert!(matches!(
            &submenu.items[4],
            MenuItem::Action { name, .. } if name.as_ref() == "Manage Workspaces & History…"
        ));
    }
    Ok(())
}

#[test]
fn startup_app_settings_applies_pack_theme_inline_buddies_and_sidebar_mode() -> TestResult {
    let local_host = Host::local(HostId::new("local"), "Local");
    let mut runtime = CockpitRuntime::new(
        local_host,
        SimSessionBackend::new(),
        TerminalSize::new_clamped(80, 24, 8, 18),
        |size| Ok(SimTerminalBackend::new(size)),
    );
    let mut buddies = BuddyStateController::new();

    let custom_settings = AppSettings {
        icon_pack: IconPackId::Agent,
        theme_preset: ThemePreset::MonochromeDark,
        attention_color: Some(0x22D3EE),
        show_inline_buddies: false,
        default_sidebar_mode: DefaultSidebarMode::Condensed,
        terminal_font_size_px: 16,
        dangerously_skip_permissions: false,
        confirm_close_session: false,
        keep_alive_enabled: true,
        debug_mode: true,
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        easter_egg_packs_unlocked: false,
        hide_uninstalled_addons: false,
        control_tile_hidden: false,
        speak_tab_mode: owo_mux_core::SpeakTabMode::Auto,
        speak_transcripts_tab: false,
        terminal: owo_mux_core::TerminalSettings::default(),
    };
    let (preset, colors) =
        apply_startup_app_settings(&mut runtime, &mut buddies, &custom_settings)?;

    assert_eq!(buddies.active_pack(), IconPackId::Agent);
    assert_eq!(preset, ThemePreset::MonochromeDark);
    assert_eq!(
        colors,
        ThemeColors::resolve(ThemePreset::MonochromeDark, Some(0x22D3EE))
    );
    assert_eq!(colors.status_attention, 0x22D3EE);
    assert_eq!(
        colors.status_error,
        ThemeColors::from_preset(ThemePreset::MonochromeDark).status_error
    );
    assert!(
        !runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver)
    );
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert!(runtime.debug_mode());
    assert!(runtime.controller().debug_mode());

    let expanded_settings = AppSettings {
        icon_pack: IconPackId::OwOStandard,
        theme_preset: ThemePreset::MonochromeLight,
        attention_color: None,
        show_inline_buddies: true,
        default_sidebar_mode: DefaultSidebarMode::Expanded,
        terminal_font_size_px: 13,
        dangerously_skip_permissions: true,
        confirm_close_session: true,
        keep_alive_enabled: false,
        debug_mode: false,
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        easter_egg_packs_unlocked: false,
        hide_uninstalled_addons: false,
        control_tile_hidden: false,
        speak_tab_mode: owo_mux_core::SpeakTabMode::Auto,
        speak_transcripts_tab: false,
        terminal: owo_mux_core::TerminalSettings::default(),
    };
    let (preset2, colors2) =
        apply_startup_app_settings(&mut runtime, &mut buddies, &expanded_settings)?;
    assert_eq!(buddies.active_pack(), IconPackId::OwOStandard);
    assert_eq!(preset2, ThemePreset::MonochromeLight);
    assert_eq!(
        colors2,
        ThemeColors::from_preset(ThemePreset::MonochromeLight)
    );

    assert!(
        runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver)
    );
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert!(!runtime.debug_mode());
    assert!(!runtime.controller().debug_mode());

    let session_id =
        runtime.spawn_session(&HostId::new("local"), "Work".into(), None, Vec::new(), None)?;
    buddies.set_icon_override(session_id, BuddyIconId::OwOStandard(StandardBuddy::Spark));
    buddies.set_note(session_id, Some("ship #107".into()))?;
    assert!(buddies.has_sprite_override(session_id));

    buddies.clear_all_sprite_overrides();
    assert!(!buddies.has_sprite_override(session_id));
    assert_eq!(buddies.note_override(session_id), Some("ship #107"));
    Ok(())
}
