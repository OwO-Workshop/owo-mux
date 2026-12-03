use gpui::{MenuItem, SystemMenuType};
use owo_mux_app::settings_window::{
    ATTENTION_COLOR_SWATCHES, AddRemoteHostField, AddRemoteHostFormState,
    SETTINGS_PREVIEW_MAX_ICONS, SETTINGS_WINDOW_HEIGHT_PX, SETTINGS_WINDOW_WIDTH_PX,
    SettingsSnapshot, SettingsWindowKeyAction, ToastColorHexEditor, apply_startup_app_settings,
    pack_preview_strip, resolve_settings_window_key, settings_ambient_preset_button_id,
};
use owo_mux_app::{APP_DISPLAY_NAME, SETTINGS_WINDOW_TITLE, build_app_menus};
use owo_mux_core::{
    AmbientPreset, AppSettings, BuddyIconId, BuddyStateController, CockpitRuntime,
    DEFAULT_TMUX_SESSION_NAME, DefaultSidebarMode, Host, HostId, IconPackId, KeyModifiers,
    NotificationSettings, PanelSlot, SimSessionBackend, SimTerminalBackend, StandardBuddy,
    TerminalSize, ThemeColors, ThemePreset, ToastKind,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Returns `KeyModifiers` with all flags cleared.
fn no_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: false,
        shift: false,
        platform: false,
    }
}

/// Returns `KeyModifiers` with only macOS Command (`platform`) pressed.
fn cmd_only() -> KeyModifiers {
    KeyModifiers {
        platform: true,
        ..no_mods()
    }
}

#[test]
fn settings_window_key_handler_closes_on_plain_escape_and_cmd_w_only() {
    assert_eq!(
        resolve_settings_window_key("escape", no_mods()),
        SettingsWindowKeyAction::Close
    );
    assert_eq!(
        resolve_settings_window_key("w", cmd_only()),
        SettingsWindowKeyAction::Close
    );
    assert_eq!(
        resolve_settings_window_key("W", cmd_only()),
        SettingsWindowKeyAction::Close
    );

    assert_eq!(
        resolve_settings_window_key(
            "escape",
            KeyModifiers {
                shift: true,
                ..no_mods()
            }
        ),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key("escape", cmd_only()),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key("w", no_mods()),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key(
            "w",
            KeyModifiers {
                control: true,
                ..no_mods()
            }
        ),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key(
            "w",
            KeyModifiers {
                shift: true,
                ..cmd_only()
            }
        ),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key(
            "w",
            KeyModifiers {
                alt: true,
                ..cmd_only()
            }
        ),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key(",", cmd_only()),
        SettingsWindowKeyAction::Ignore
    );
    assert_eq!(
        resolve_settings_window_key("q", cmd_only()),
        SettingsWindowKeyAction::Ignore
    );
}

#[test]
fn pack_preview_strip_dynamically_covers_every_registered_icon_pack() {
    assert_eq!(SETTINGS_WINDOW_WIDTH_PX, 520.0);
    assert_eq!(SETTINGS_WINDOW_HEIGHT_PX, 480.0);

    for pack in IconPackId::ALL {
        let all_icons = pack.icons();
        let strip = pack_preview_strip(pack);
        assert!(!strip.icons.is_empty());
        assert!(strip.icons.len() <= SETTINGS_PREVIEW_MAX_ICONS);
        assert_eq!(strip.icons.len() + strip.overflow_count, all_icons.len());
        assert_eq!(strip.icons, &all_icons[..strip.icons.len()]);
    }
}

#[test]
fn macos_application_menu_includes_settings_services_and_separators() {
    assert_eq!(APP_DISPLAY_NAME, "OwO Mux");
    assert_eq!(SETTINGS_WINDOW_TITLE, "OwO Mux Settings");

    let menus = build_app_menus();
    assert_eq!(menus.len(), 1);
    let app_menu = &menus[0];
    assert_eq!(app_menu.name.as_ref(), "OwO Mux");
    assert_eq!(app_menu.items.len(), 10);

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
        MenuItem::Action { name, .. } if name.as_ref() == "Tickets Kanban Board"
    ));
    assert!(matches!(
        &app_menu.items[4],
        MenuItem::Action { name, .. } if name.as_ref() == "System Monitor"
    ));
    assert!(matches!(
        &app_menu.items[5],
        MenuItem::Action { name, .. } if name.as_ref() == "Reset Panel Layout"
    ));
    assert!(matches!(&app_menu.items[6], MenuItem::Separator));
    assert!(matches!(
        &app_menu.items[7],
        MenuItem::SystemMenu(os_menu)
            if os_menu.name.as_ref() == "Services"
                && os_menu.menu_type == SystemMenuType::Services
    ));
    assert!(matches!(&app_menu.items[8], MenuItem::Separator));
    assert!(matches!(
        &app_menu.items[9],
        MenuItem::Action { name, .. } if name.as_ref() == "Quit OwO Mux"
    ));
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
        icon_pack: IconPackId::CodeBuddyStandard,
        theme_preset: ThemePreset::MonochromeDark,
        attention_color: Some(0x22D3EE),
        show_inline_buddies: false,
        default_sidebar_mode: DefaultSidebarMode::Condensed,
        terminal_font_size_px: 16,
        dangerously_skip_permissions: false,
        confirm_close_session: false,
        keep_alive_enabled: true,
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
    };
    let (preset, colors) =
        apply_startup_app_settings(&mut runtime, &mut buddies, &custom_settings)?;

    assert_eq!(buddies.active_pack(), IconPackId::CodeBuddyStandard);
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

    let expanded_settings = AppSettings {
        icon_pack: IconPackId::FitnessFrenzy,
        theme_preset: ThemePreset::MonochromeLight,
        attention_color: None,
        show_inline_buddies: true,
        default_sidebar_mode: DefaultSidebarMode::Expanded,
        terminal_font_size_px: 13,
        dangerously_skip_permissions: true,
        confirm_close_session: true,
        keep_alive_enabled: false,
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
    };
    let (preset2, colors2) =
        apply_startup_app_settings(&mut runtime, &mut buddies, &expanded_settings)?;
    assert_eq!(buddies.active_pack(), IconPackId::FitnessFrenzy);
    assert_eq!(preset2, ThemePreset::MonochromeLight);
    assert_eq!(
        colors2,
        ThemeColors::from_preset(ThemePreset::MonochromeLight)
    );

    assert_eq!(ATTENTION_COLOR_SWATCHES[0].color, None);
    assert!(ATTENTION_COLOR_SWATCHES.len() >= 7);
    let mut seen_slugs = std::collections::HashSet::new();
    for swatch in ATTENTION_COLOR_SWATCHES {
        assert!(!swatch.slug.is_empty());
        assert!(!swatch.label.is_empty());
        assert!(seen_slugs.insert(swatch.slug));
    }
    assert!(
        runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver)
    );
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));

    let session_id =
        runtime.spawn_session(&HostId::new("local"), "Work".into(), None, Vec::new(), None)?;
    buddies.set_icon_override(
        session_id,
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Orbit),
    );
    buddies.set_note(session_id, Some("ship #107".into()))?;
    assert!(buddies.has_sprite_override(session_id));

    buddies.clear_all_sprite_overrides();
    assert!(!buddies.has_sprite_override(session_id));
    assert_eq!(buddies.note_override(session_id), Some("ship #107"));
    Ok(())
}

#[test]
fn add_remote_host_form_state_edits_cycles_fields_and_builds_validated_config() -> TestResult {
    let mut form = AddRemoteHostFormState::new();
    assert_eq!(form.active_field(), AddRemoteHostField::HostId);

    assert!(form.build_remote_host_config().is_err());

    form.insert_text("devbox");
    assert_eq!(form.field_value(AddRemoteHostField::HostId), "devbox");

    form.focus_next_field();
    assert_eq!(form.active_field(), AddRemoteHostField::Label);
    form.insert_text("Dev Box");

    form.focus_next_field();
    assert_eq!(form.active_field(), AddRemoteHostField::SshAlias);
    form.insert_text("devbox-ssh");

    form.focus_next_field();
    assert_eq!(form.active_field(), AddRemoteHostField::TmuxSession);
    form.insert_text("work-mux");

    form.focus_next_field();
    assert_eq!(
        form.active_field(),
        AddRemoteHostField::DefaultWorkingDirectory
    );
    form.insert_text("/workspace");

    form.focus_next_field();
    assert_eq!(form.active_field(), AddRemoteHostField::HostId);
    form.focus_previous_field();
    assert_eq!(
        form.active_field(),
        AddRemoteHostField::DefaultWorkingDirectory
    );

    let cfg = form.build_remote_host_config()?;
    assert_eq!(cfg.id, HostId::new("devbox"));
    assert_eq!(cfg.label, "Dev Box");
    assert_eq!(cfg.ssh_alias, "devbox-ssh");
    assert_eq!(cfg.tmux_session, "work-mux");
    assert_eq!(cfg.default_working_directory.as_deref(), Some("/workspace"));

    let mut minimal = AddRemoteHostFormState::new();
    minimal.set_active_field(AddRemoteHostField::HostId);
    minimal.insert_text("studio");
    minimal.set_active_field(AddRemoteHostField::SshAlias);
    minimal.insert_text("studio");
    let minimal_cfg = minimal.build_remote_host_config()?;
    assert_eq!(minimal_cfg.id, HostId::new("studio"));
    assert_eq!(minimal_cfg.label, "studio");
    assert_eq!(minimal_cfg.ssh_alias, "studio");
    assert_eq!(minimal_cfg.tmux_session, DEFAULT_TMUX_SESSION_NAME);
    assert_eq!(minimal_cfg.default_working_directory, None);

    minimal.set_active_field(AddRemoteHostField::SshAlias);
    minimal.backspace();
    assert_eq!(minimal.field_value(AddRemoteHostField::SshAlias), "studi");
    minimal.clear_active_field();
    assert_eq!(minimal.field_value(AddRemoteHostField::SshAlias), "");
    assert!(minimal.build_remote_host_config().is_err());

    minimal.insert_text("-oProxyCommand=bad");
    assert!(minimal.build_remote_host_config().is_err());

    Ok(())
}

#[test]
fn settings_ambient_bar_snapshot_and_preset_ids_cover_all_presets_including_aquarium_and_space() {
    let mut ids = std::collections::HashSet::new();
    for preset in AmbientPreset::ALL {
        let id = settings_ambient_preset_button_id(preset);
        assert!(!id.is_empty());
        assert!(
            ids.insert(id),
            "duplicate Settings ambient preset button id `{id}`"
        );
    }
    assert_eq!(ids.len(), AmbientPreset::ALL.len());
    assert_eq!(
        settings_ambient_preset_button_id(AmbientPreset::Aquarium),
        "settings-ambient-preset-aquarium"
    );
    assert_eq!(
        settings_ambient_preset_button_id(AmbientPreset::Space),
        "settings-ambient-preset-space"
    );

    let hidden_aquarium = SettingsSnapshot {
        icon_pack: IconPackId::FitnessFrenzy,
        theme_preset: ThemePreset::Midnight,
        custom_palette_id: None,
        custom_palettes: Vec::new(),
        attention_color: None,
        theme_colors: ThemeColors::from_preset(ThemePreset::Midnight),
        show_inline_buddies: true,
        default_sidebar_mode: DefaultSidebarMode::Expanded,
        terminal_font_size_px: 13,
        ambient_visible: false,
        ambient_preset: AmbientPreset::Aquarium,
        custom_ambient_id: None,
        custom_ambients: Vec::new(),
        dangerously_skip_permissions: false,
        confirm_close_session: true,
        keep_alive_enabled: true,
        keep_alive_headline: "Active — Clamshell Mode supported (AC + external display)",
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        session_override_count: 0,
        hosts: Vec::new(),
    };
    let visible_aquarium = SettingsSnapshot {
        ambient_visible: true,
        ..hidden_aquarium.clone()
    };
    let visible_space = SettingsSnapshot {
        ambient_preset: AmbientPreset::Space,
        ..visible_aquarium.clone()
    };

    assert_ne!(hidden_aquarium, visible_aquarium);
    assert_ne!(visible_aquarium, visible_space);
}

#[test]
fn toast_color_hex_editor_filters_input_validates_hex_and_clears_to_theme_default() {
    let mut editor = ToastColorHexEditor::new(ToastKind::Info, Some(0x38BDF8));
    assert_eq!(editor.target, ToastKind::Info);
    assert_eq!(editor.buffer, "#38BDF8");
    assert_eq!(editor.parse_override(), Ok(Some(0x38BDF8)));

    editor.backspace();
    assert_eq!(editor.buffer, "#38BDF");
    assert!(editor.parse_override().is_err());

    assert!(!editor.insert_text("xyz!"));
    assert!(editor.insert_text("a"));
    assert_eq!(editor.buffer, "#38BDFA");
    assert_eq!(editor.parse_override(), Ok(Some(0x38BDFA)));

    assert!(!editor.insert_text("9"));
    assert_eq!(editor.buffer, "#38BDFA");

    editor.clear();
    assert_eq!(editor.buffer, "");
    assert_eq!(editor.parse_override(), Ok(None));

    let mut fresh = ToastColorHexEditor::new(ToastKind::Error, None);
    assert_eq!(fresh.buffer, "");
    assert!(fresh.insert_text("ef4444"));
    assert_eq!(fresh.buffer, "EF4444");
    assert_eq!(fresh.parse_override(), Ok(Some(0xEF4444)));
}
