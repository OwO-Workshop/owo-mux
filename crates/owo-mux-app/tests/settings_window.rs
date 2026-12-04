use std::sync::Arc;

use gpui::{MenuItem, SystemMenuType};
use owo_mux_app::settings_terminal_tab::{
    ANSI_SLOT_NAMES, GhosttyImportBanner, MINIMUM_CONTRAST_STEPS_TENTHS, SCROLLBACK_PRESETS,
    TERMINAL_FONT_PRESETS, TERMINAL_PREVIEW_HEIGHT_PX, TerminalColorHexEditor,
    TerminalColorHexTarget, TerminalFontFamilyEditor, cursor_rgba_with_opacity,
    format_ghostty_import_banner, format_minimum_contrast_label,
    load_default_ghostty_config_for_home, resolve_font_preset_availability,
    resolve_preview_ansi_color, step_minimum_contrast_tenths,
};
use owo_mux_app::settings_window::{
    ATTENTION_COLOR_SWATCHES, AddRemoteHostField, AddRemoteHostFormState,
    SETTINGS_AMBIENT_PREVIEW_HEIGHT_PX, SETTINGS_PREVIEW_MAX_ICONS, SETTINGS_WINDOW_HEIGHT_PX,
    SETTINGS_WINDOW_WIDTH_PX, SettingsAddonSnapshot, SettingsAmbientPreviewCache,
    SettingsAmbientPreviewSelection, SettingsSnapshot, SettingsWindowKeyAction,
    ToastColorHexEditor, ambient_preview_cache_key, apply_startup_app_settings,
    clear_hovered_ambient_preview_if_matches, pack_preview_strip,
    resolve_settings_ambient_preview_display, resolve_settings_tab_shortcut,
    resolve_settings_window_key, settings_ambient_preset_button_id, settings_tab_button_id,
};
use owo_mux_app::{APP_DISPLAY_NAME, SETTINGS_WINDOW_TITLE, build_app_menus};
use owo_mux_core::{
    ANSI_PALETTE_LEN, AmbientPreset, AppSettings, BuddyIconId, BuddyStateController,
    CockpitRuntime, CustomAmbientSpec, DEFAULT_SCROLLBACK_LIMIT_BYTES, DEFAULT_TMUX_SESSION_NAME,
    DefaultSidebarMode, GhosttyImportReport, Host, HostId, IconPackId, KeyModifiers,
    MAX_SCROLLBACK_LIMIT_BYTES, NotificationSettings, PanelSlot, SettingsTab, SimSessionBackend,
    SimTerminalBackend, StandardBuddy, TerminalPalettePreset, TerminalSettings, TerminalSize,
    ThemeColors, ThemePreset, ToastKind,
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
    assert_eq!(SETTINGS_WINDOW_WIDTH_PX, 580.0);
    assert_eq!(SETTINGS_WINDOW_HEIGHT_PX, 600.0);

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
    assert_eq!(
        settings_ambient_preset_button_id(AmbientPreset::AssemblyLine),
        "settings-ambient-preset-assembly-line"
    );
    assert_eq!(
        settings_ambient_preset_button_id(AmbientPreset::CorridorCrawl),
        "settings-ambient-preset-corridor-crawl"
    );
    assert_eq!(
        settings_ambient_preset_button_id(AmbientPreset::TorchlitDungeon),
        "settings-ambient-preset-torchlit-dungeon"
    );

    let hidden_aquarium = SettingsSnapshot {
        icon_pack: IconPackId::OwOStandard,
        active_local_pack_id: None,
        visible_local_packs: Vec::new(),
        theme_preset: ThemePreset::Midnight,
        custom_palette_id: None,
        custom_palettes: Vec::new(),
        attention_color: None,
        theme_colors: ThemeColors::from_preset(ThemePreset::Midnight),
        show_inline_buddies: true,
        default_sidebar_mode: DefaultSidebarMode::Expanded,
        terminal_font_size_px: 13,
        terminal: owo_mux_core::TerminalSettings::default(),
        ambient_visible: false,
        ambient_preset: AmbientPreset::Aquarium,
        custom_ambient_id: None,
        custom_ambients: Vec::new(),
        dangerously_skip_permissions: false,
        confirm_close_session: true,
        keep_alive_enabled: true,
        debug_mode: false,
        keep_alive_headline: "Active — Clamshell Mode supported (AC + external display)",
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        control_tile_hidden: false,
        speak_tab_mode: owo_mux_core::SpeakTabMode::Auto,
        speak_installed: false,
        speak_transcripts_tab: true,
        addons: std::array::from_fn(|_| SettingsAddonSnapshot::default()),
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

#[test]
fn settings_ambient_preview_cache_generates_frames_for_all_builtins_and_custom_specs_and_retires_safely()
-> TestResult {
    assert!((36.0..=48.0).contains(&SETTINGS_AMBIENT_PREVIEW_HEIGHT_PX));
    let mut cache = SettingsAmbientPreviewCache::new();

    for preset in AmbientPreset::ALL {
        let first = cache
            .resolve_frame(preset, None)
            .ok_or("expected preview image for built-in ambient preset")?;
        let second = cache
            .resolve_frame(preset, None)
            .ok_or("expected cached preview image on repeat lookup")?;
        assert!(
            Arc::ptr_eq(&first, &second),
            "expected cache hit without reallocation for {preset:?}"
        );
        cache.mark_presented();
        drop(first);
        drop(second);
    }

    let retired_after_builtins = cache.drain_droppable();
    assert_eq!(retired_after_builtins.len(), AmbientPreset::ALL.len() - 1);
    assert!(cache.drain_droppable().is_empty());

    let custom_v1 = CustomAmbientSpec::parse_json(
        r##"{"version":1,"id":"reef_glow","label":"Reef Glow","speed":1.0,"gradient":[{"pos":0.0,"color":"#061522"},{"pos":1.0,"color":"#0B3D4F"}],"layers":[{"kind":"wave","color":"#22D3EE","amplitude":0.35,"frequency":1.5,"speed":0.7,"opacity":0.5}],"particles":[],"events":[]}"##,
    )?;
    let custom_v2 = CustomAmbientSpec::parse_json(
        r##"{"version":1,"id":"reef_glow","label":"Reef Glow","speed":1.0,"gradient":[{"pos":0.0,"color":"#220615"},{"pos":1.0,"color":"#4F0B3D"}],"layers":[{"kind":"wave","color":"#F43F5E","amplitude":0.45,"frequency":1.8,"speed":0.9,"opacity":0.6}],"particles":[],"events":[]}"##,
    )?;
    assert_ne!(
        ambient_preview_cache_key(AmbientPreset::AuroraDrift, Some(&custom_v1)),
        ambient_preview_cache_key(AmbientPreset::AuroraDrift, Some(&custom_v2))
    );

    let img_v1 = cache
        .resolve_frame(AmbientPreset::AuroraDrift, Some(&custom_v1))
        .ok_or("expected preview image for custom ambient v1")?;
    let img_v1_cached = cache
        .resolve_frame(AmbientPreset::AuroraDrift, Some(&custom_v1))
        .ok_or("expected cached preview image for custom ambient v1")?;
    assert!(Arc::ptr_eq(&img_v1, &img_v1_cached));
    cache.mark_presented();

    let img_v2 = cache
        .resolve_frame(AmbientPreset::AuroraDrift, Some(&custom_v2))
        .ok_or("expected rebuilt preview image after custom spec update")?;
    assert!(!Arc::ptr_eq(&img_v1, &img_v2));
    drop(img_v1_cached);
    assert_eq!(cache.drain_droppable().len(), 1);
    drop(img_v1);
    assert_eq!(cache.drain_droppable().len(), 1);
    drop(img_v2);
    Ok(())
}

#[test]
fn settings_ambient_preview_display_resolves_hover_override_and_guards_leave_race() {
    let custom_ambients = vec![("reef_glow".to_string(), "Reef Glow".to_string())];

    let committed = resolve_settings_ambient_preview_display(
        AmbientPreset::AuroraDrift,
        None,
        None,
        &custom_ambients,
    );
    assert_eq!(committed.effective_preset, AmbientPreset::AuroraDrift);
    assert_eq!(committed.effective_custom_id, None);
    assert_eq!(committed.label, "Aurora Drift");
    assert!(!committed.is_previewing);

    let mut hovered = Some(SettingsAmbientPreviewSelection::Builtin(
        AmbientPreset::Space,
    ));
    let preview_space = resolve_settings_ambient_preview_display(
        AmbientPreset::AuroraDrift,
        None,
        hovered.as_ref(),
        &custom_ambients,
    );
    assert_eq!(preview_space.effective_preset, AmbientPreset::Space);
    assert_eq!(preview_space.effective_custom_id, None);
    assert_eq!(preview_space.label, "Space");
    assert!(preview_space.is_previewing);

    hovered = Some(SettingsAmbientPreviewSelection::Custom(
        "reef_glow".to_string(),
    ));
    assert!(!clear_hovered_ambient_preview_if_matches(
        &mut hovered,
        &SettingsAmbientPreviewSelection::Builtin(AmbientPreset::Space),
    ));
    assert_eq!(
        hovered,
        Some(SettingsAmbientPreviewSelection::Custom(
            "reef_glow".to_string()
        ))
    );

    let preview_custom = resolve_settings_ambient_preview_display(
        AmbientPreset::AuroraDrift,
        None,
        hovered.as_ref(),
        &custom_ambients,
    );
    assert_eq!(preview_custom.effective_custom_id, Some("reef_glow"));
    assert_eq!(preview_custom.label, "Reef Glow");
    assert!(preview_custom.is_previewing);

    assert!(clear_hovered_ambient_preview_if_matches(
        &mut hovered,
        &SettingsAmbientPreviewSelection::Custom("reef_glow".to_string()),
    ));
    assert_eq!(hovered, None);

    let deleted_hover = SettingsAmbientPreviewSelection::Custom("deleted_style".to_string());
    let fallback = resolve_settings_ambient_preview_display(
        AmbientPreset::AuroraDrift,
        None,
        Some(&deleted_hover),
        &custom_ambients,
    );
    assert_eq!(fallback.effective_preset, AmbientPreset::AuroraDrift);
    assert_eq!(fallback.effective_custom_id, None);
    assert_eq!(fallback.label, "Aurora Drift");
    assert!(!fallback.is_previewing);
}

#[test]
fn settings_window_toggle_rows_wrap_subtitles_keep_switches_pinned_and_avoid_clipping_antipatterns()
-> TestResult {
    let source = include_str!("../src/settings_window.rs");
    let terminal_tab_source = include_str!("../src/settings_terminal_tab.rs");

    assert!(
        !source.contains(".truncate("),
        "Settings window must not truncate labels or subtitles (#217)"
    );
    assert!(
        !terminal_tab_source.contains(".truncate("),
        "Settings Terminal tab must not truncate labels, status banners, or subtitles (#217)"
    );

    let rounded_full_lines: Vec<(usize, &str)> = source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(".rounded_full()"))
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert_eq!(
        rounded_full_lines.len(),
        2,
        "Settings window should only use .rounded_full() on the toggle knob and color swatch dot, never on text pills (#219); found: {rounded_full_lines:?}"
    );

    let terminal_rounded_full_lines: Vec<(usize, &str)> = terminal_tab_source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(".rounded_full()"))
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        terminal_rounded_full_lines.is_empty(),
        "Settings Terminal tab must never use .rounded_full() on text pills or swatches (#219); found: {terminal_rounded_full_lines:?}"
    );

    let transcripts_source = include_str!("../src/panels/transcripts.rs");
    let addons_source = include_str!("../src/panels/addons.rs");
    let panels_mod_source = include_str!("../src/panels/mod.rs");
    assert!(
        !transcripts_source.contains(".truncate("),
        "Dictation panel (panels/transcripts.rs) must not use GPUI 0.2.2 .truncate() (#217)"
    );
    assert!(
        !addons_source.contains(".truncate("),
        "Add-ons panel (panels/addons.rs) must not use GPUI 0.2.2 .truncate() (#217)"
    );
    assert!(
        !panels_mod_source.contains(".truncate("),
        "Context Drawer (panels/mod.rs) must not use GPUI 0.2.2 .truncate() (#217)"
    );
    let transcripts_rounded_full_lines: Vec<(usize, &str)> = transcripts_source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(".rounded_full()"))
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        transcripts_rounded_full_lines.len() <= 1,
        "Dictation panel should only use .rounded_full() on the 6 px connection status dot, never on filter chips or badges (#219); found: {transcripts_rounded_full_lines:?}"
    );
    let addons_rounded_full_lines: Vec<(usize, &str)> = addons_source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(".rounded_full()"))
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        addons_rounded_full_lines.is_empty(),
        "Add-ons panel must never use .rounded_full() on text pills or buttons (#219); found: {addons_rounded_full_lines:?}"
    );
    let panels_mod_rounded_full_lines: Vec<(usize, &str)> = panels_mod_source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(".rounded_full()"))
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        panels_mod_rounded_full_lines.len() <= 1,
        "Context Drawer (panels/mod.rs) should only use .rounded_full() on the 6 px plugin status dot, never on tiles, pills, or buttons (#219); found: {panels_mod_rounded_full_lines:?}"
    );
    let tickets_source = include_str!("../src/panels/tickets.rs");
    assert!(
        !panels_mod_source.contains("right-drawer-collapse-edge-button"),
        "Context Drawer must not render the removed header collapse button (#291)"
    );
    assert!(
        !panels_mod_source.contains("right-drawer-addons-plus"),
        "Context Drawer must not render the removed + Plugins tile (#291)"
    );
    assert!(
        !transcripts_source.contains("transcripts-refresh-button"),
        "Dictation panel must not render a redundant Refresh button (#291)"
    );
    assert!(
        !tickets_source.contains("tickets-refresh-button")
            && !tickets_source.contains("kanban-refresh-button"),
        "Tickets drawer and Kanban modal must not render redundant Sync buttons (#291)"
    );

    let toggle_row_start = source
        .find("fn render_notification_toggle_row(")
        .ok_or("missing render_notification_toggle_row")?;
    let toggle_row_end = source[toggle_row_start..]
        .find("\nfn ")
        .map(|offset| toggle_row_start + offset)
        .ok_or("missing end of render_notification_toggle_row")?;
    let toggle_row_fn = &source[toggle_row_start..toggle_row_end];
    assert!(
        toggle_row_fn.contains(".w_full()") && toggle_row_fn.contains(".min_w_0()"),
        "render_notification_toggle_row must bound the horizontal row with .w_full().min_w_0()"
    );
    assert!(
        toggle_row_fn.contains("settings_row_label_column(")
            || (toggle_row_fn.contains(".flex_1()") && toggle_row_fn.contains(".min_w_0()")),
        "render_notification_toggle_row left text column must use .flex_1().min_w_0() so long subtitles wrap instead of pushing switches past card borders"
    );

    let toggle_switch_start = source
        .find("fn render_toggle_switch(")
        .ok_or("missing render_toggle_switch")?;
    let toggle_switch_end = source[toggle_switch_start..]
        .find("\npub(crate) fn ")
        .or_else(|| source[toggle_switch_start..].find("\nfn "))
        .map(|offset| toggle_switch_start + offset)
        .ok_or("missing end of render_toggle_switch")?;
    let toggle_switch_fn = &source[toggle_switch_start..toggle_switch_end];
    assert!(
        toggle_switch_fn.contains(".flex_shrink_0()"),
        "render_toggle_switch must set .flex_shrink_0()"
    );

    assert!(
        terminal_tab_source.contains("settings_card("),
        "Settings Terminal tab must wrap cards with settings_card"
    );
    assert!(
        terminal_tab_source.contains("settings_row_label_column("),
        "Settings Terminal tab must use settings_row_label_column for wrapping subtitles"
    );
    assert!(
        terminal_tab_source.contains(".flex_shrink_0()"),
        "Settings Terminal tab controls must set .flex_shrink_0()"
    );

    Ok(())
}

#[test]
fn settings_tabs_cover_all_five_tabs_with_unique_ids_and_cmd_number_shortcuts() {
    let mut ids = std::collections::HashSet::new();
    for tab in SettingsTab::ALL {
        let id = settings_tab_button_id(tab);
        assert!(!id.is_empty());
        assert!(ids.insert(id), "duplicate Settings tab button id `{id}`");
    }
    assert_eq!(ids.len(), 5);
    assert_eq!(
        settings_tab_button_id(SettingsTab::Appearance),
        "settings-tab-appearance"
    );
    assert_eq!(
        settings_tab_button_id(SettingsTab::Terminal),
        "settings-tab-terminal"
    );
    assert_eq!(
        settings_tab_button_id(SettingsTab::Workspace),
        "settings-tab-workspace"
    );
    assert_eq!(
        settings_tab_button_id(SettingsTab::Alerts),
        "settings-tab-alerts"
    );
    assert_eq!(
        settings_tab_button_id(SettingsTab::Hosts),
        "settings-tab-hosts"
    );

    assert_eq!(
        resolve_settings_tab_shortcut("1", cmd_only()),
        Some(SettingsTab::Appearance)
    );
    assert_eq!(
        resolve_settings_tab_shortcut("2", cmd_only()),
        Some(SettingsTab::Terminal)
    );
    assert_eq!(
        resolve_settings_tab_shortcut("3", cmd_only()),
        Some(SettingsTab::Workspace)
    );
    assert_eq!(
        resolve_settings_tab_shortcut("4", cmd_only()),
        Some(SettingsTab::Alerts)
    );
    assert_eq!(
        resolve_settings_tab_shortcut("5", cmd_only()),
        Some(SettingsTab::Hosts)
    );
    assert_eq!(resolve_settings_tab_shortcut("6", cmd_only()), None);
    assert_eq!(resolve_settings_tab_shortcut("2", no_mods()), None);
    assert_eq!(
        resolve_settings_tab_shortcut(
            "2",
            KeyModifiers {
                shift: true,
                ..cmd_only()
            }
        ),
        None
    );
}

#[test]
fn terminal_font_family_editor_and_installed_font_availability_behave_cleanly() -> TestResult {
    let mut editor = TerminalFontFamilyEditor::new("Menlo");
    assert_eq!(editor.validate(), Ok("Menlo".to_string()));

    editor.clear();
    assert!(editor.validate().is_err());

    assert!(editor.insert_text("JetBrains Mono\n\t"));
    assert_eq!(editor.buffer, "JetBrains Mono");
    assert_eq!(editor.validate(), Ok("JetBrains Mono".to_string()));

    editor.backspace();
    assert_eq!(editor.buffer, "JetBrains Mon");

    let installed = vec![
        "menlo".to_string(),
        ".SF NS Mono".to_string(),
        "JetBrains Mono".to_string(),
    ];
    let options = resolve_font_preset_availability(&installed);
    assert_eq!(options.len(), TERMINAL_FONT_PRESETS.len());
    assert!(
        options
            .iter()
            .find(|o| o.family == "Menlo")
            .ok_or("missing Menlo preset")?
            .installed
    );
    assert!(
        options
            .iter()
            .find(|o| o.family == "SF Mono")
            .ok_or("missing SF Mono preset")?
            .installed
    );
    assert!(
        options
            .iter()
            .find(|o| o.family == "JetBrains Mono")
            .ok_or("missing JetBrains Mono preset")?
            .installed
    );
    assert!(
        !options
            .iter()
            .find(|o| o.family == "Iosevka")
            .ok_or("missing Iosevka preset")?
            .installed
    );
    Ok(())
}

#[test]
fn terminal_color_hex_editor_and_targets_validate_hex_and_produce_exact_updates() {
    assert_eq!(ANSI_SLOT_NAMES.len(), ANSI_PALETTE_LEN);

    let mut editor =
        TerminalColorHexEditor::new(TerminalColorHexTarget::AnsiSlot(4), Some(0x89B4FA));
    assert_eq!(editor.buffer, "#89B4FA");
    assert_eq!(editor.parse_override(), Ok(Some(0x89B4FA)));

    editor.backspace();
    assert!(editor.parse_override().is_err());
    assert!(!editor.insert_text("zzz!"));
    assert!(editor.insert_text("c"));
    assert_eq!(editor.buffer, "#89B4FC");
    assert_eq!(editor.parse_override(), Ok(Some(0x89B4FC)));

    let update = editor.target.to_update(Some(0x89B4FC));
    assert_eq!(update.ansi_palette_overrides[4], Some(Some(0x89B4FC)));
    assert_eq!(update.ansi_palette_overrides[3], None);

    editor.clear();
    assert_eq!(editor.parse_override(), Ok(None));
    let clear_update = editor.target.to_update(None);
    assert_eq!(clear_update.ansi_palette_overrides[4], Some(None));

    let bg_update = TerminalColorHexTarget::Background.to_update(Some(0x1E1E2E));
    assert_eq!(bg_update.background_color, Some(Some(0x1E1E2E)));
    let cursor_update = TerminalColorHexTarget::CursorTextColor.to_update(None);
    assert_eq!(cursor_update.cursor_text_color, Some(None));

    let oob_update = TerminalColorHexTarget::AnsiSlot(99).to_update(Some(0xFFFFFF));
    assert!(oob_update.is_empty());
}

#[test]
fn ghostty_import_banner_formats_counts_cleanly_and_discovers_home_config() -> TestResult {
    let report = GhosttyImportReport {
        applied_keys: (0..9).map(|i| format!("key-{i}")).collect(),
        ignored_keys: vec!["window-decoration".into(), "macos-titlebar-style".into()],
        warnings: Vec::new(),
    };
    assert_eq!(
        format_ghostty_import_banner(&report),
        GhosttyImportBanner::Success("Imported 9 settings · 2 unsupported skipped".to_string())
    );

    let singular = GhosttyImportReport {
        applied_keys: vec!["font-family".into()],
        ignored_keys: Vec::new(),
        warnings: vec!["line 4: bad value".into()],
    };
    assert_eq!(
        format_ghostty_import_banner(&singular),
        GhosttyImportBanner::Warning("Imported 1 setting · 1 warning".to_string())
    );

    let empty = GhosttyImportReport::default();
    assert!(matches!(
        format_ghostty_import_banner(&empty),
        GhosttyImportBanner::Warning(_)
    ));

    assert!(load_default_ghostty_config_for_home(None).is_err());

    let unique = format!(
        "owo-mux-262-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let temp_home = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&temp_home)?;
    let missing_err = load_default_ghostty_config_for_home(Some(&temp_home));
    assert!(missing_err.is_err());

    let ghostty_dir = temp_home.join(".config/ghostty");
    std::fs::create_dir_all(&ghostty_dir)?;
    let ghostty_file = ghostty_dir.join("config");
    std::fs::write(
        &ghostty_file,
        "font-family = JetBrains Mono\nfont-size = 15\ntheme = Catppuccin Mocha\nwindow-decoration = false\n",
    )?;
    let (update, loaded_report) = load_default_ghostty_config_for_home(Some(&temp_home))
        .map_err(|err| format!("expected Ghostty config load to succeed: {err}"))?;
    assert_eq!(update.font_family.as_deref(), Some("JetBrains Mono"));
    assert_eq!(update.font_size_px, Some(15));
    assert_eq!(
        update.ansi_palette_preset,
        Some(TerminalPalettePreset::CatppuccinMocha)
    );
    assert_eq!(loaded_report.applied_keys.len(), 3);
    assert_eq!(loaded_report.ignored_keys.len(), 1);
    assert_eq!(
        format_ghostty_import_banner(&loaded_report),
        GhosttyImportBanner::Success("Imported 3 settings · 1 unsupported skipped".to_string())
    );

    #[cfg(unix)]
    {
        let target_file = temp_home.join("real-ghostty-config");
        std::fs::write(&target_file, "font-size = 18\n")?;
        std::fs::remove_file(&ghostty_file)?;
        std::os::unix::fs::symlink(&target_file, &ghostty_file)?;
        let symlink_err = load_default_ghostty_config_for_home(Some(&temp_home));
        assert!(
            symlink_err
                .as_ref()
                .is_err_and(|msg| msg.contains("symlink")),
            "expected symlink rejection error, got: {symlink_err:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&temp_home);
    Ok(())
}

#[test]
fn terminal_contrast_scrollback_and_live_preview_helpers_match_specifications() {
    assert!((100.0..=128.0).contains(&TERMINAL_PREVIEW_HEIGHT_PX));
    assert_eq!(MINIMUM_CONTRAST_STEPS_TENTHS, [10, 30, 45, 70, 100]);
    assert_eq!(step_minimum_contrast_tenths(10, -1), 10);
    assert_eq!(step_minimum_contrast_tenths(10, 1), 30);
    assert_eq!(step_minimum_contrast_tenths(30, 1), 45);
    assert_eq!(step_minimum_contrast_tenths(50, -1), 45);
    assert_eq!(step_minimum_contrast_tenths(50, 1), 70);
    assert_eq!(step_minimum_contrast_tenths(100, 1), 100);
    assert_eq!(format_minimum_contrast_label(10), "Off (1.0)");
    assert_eq!(format_minimum_contrast_label(45), "4.5");
    assert_eq!(format_minimum_contrast_label(100), "10.0");

    assert_eq!(SCROLLBACK_PRESETS[1].1, DEFAULT_SCROLLBACK_LIMIT_BYTES);
    assert_eq!(SCROLLBACK_PRESETS[4].1, MAX_SCROLLBACK_LIMIT_BYTES);

    let theme = ThemeColors::from_preset(ThemePreset::Midnight);
    let mut settings = TerminalSettings {
        ansi_palette_preset: TerminalPalettePreset::GruvboxDark,
        bold_is_bright: false,
        ..TerminalSettings::default()
    };
    let vt_normal = settings.to_vt_config(&theme);
    let bold_red_no_promote = resolve_preview_ansi_color(&vt_normal, 1, true);
    assert_eq!(bold_red_no_promote, vt_normal.ansi_palette[1]);

    settings.bold_is_bright = true;
    let vt_bright = settings.to_vt_config(&theme);
    let bold_red_promoted = resolve_preview_ansi_color(&vt_bright, 1, true);
    assert_eq!(bold_red_promoted, vt_bright.ansi_palette[9]);
    assert_ne!(bold_red_no_promote, bold_red_promoted);

    assert_eq!(cursor_rgba_with_opacity(0x8DB4FF, 100), 0x8DB4_FFFF);
    assert_eq!(cursor_rgba_with_opacity(0x8DB4FF, 10), 0x8DB4_FF1A);
}
