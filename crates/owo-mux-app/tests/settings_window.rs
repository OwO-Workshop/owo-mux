use std::sync::Arc;

use gpui::{MenuItem, SystemMenuType};
use owo_mux_app::settings_window::{
    ATTENTION_COLOR_SWATCHES, AddRemoteHostField, AddRemoteHostFormState,
    SETTINGS_AMBIENT_PREVIEW_HEIGHT_PX, SETTINGS_PREVIEW_MAX_ICONS, SETTINGS_WINDOW_HEIGHT_PX,
    SETTINGS_WINDOW_WIDTH_PX, SettingsAmbientPreviewCache, SettingsAmbientPreviewSelection,
    SettingsSnapshot, SettingsWindowKeyAction, ToastColorHexEditor, ambient_preview_cache_key,
    apply_startup_app_settings, clear_hovered_ambient_preview_if_matches, pack_preview_strip,
    resolve_settings_ambient_preview_display, resolve_settings_window_key,
    settings_ambient_preset_button_id,
};
use owo_mux_app::{APP_DISPLAY_NAME, SETTINGS_WINDOW_TITLE, build_app_menus};
use owo_mux_core::{
    AmbientPreset, AppSettings, BuddyIconId, BuddyStateController, CockpitRuntime,
    CustomAmbientSpec, DEFAULT_TMUX_SESSION_NAME, DefaultSidebarMode, Host, HostId, IconPackId,
    KeyModifiers, NotificationSettings, PanelSlot, SimSessionBackend, SimTerminalBackend,
    StandardBuddy, TerminalSize, ThemeColors, ThemePreset, ToastKind,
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
        icon_pack: IconPackId::Agent,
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
        easter_egg_packs_unlocked: false,
        hide_uninstalled_addons: false,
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
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        easter_egg_packs_unlocked: false,
        hide_uninstalled_addons: false,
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
        keep_alive_headline: "Active — Clamshell Mode supported (AC + external display)",
        notifications: NotificationSettings::default(),
        status_bar: owo_mux_core::StatusBarSettings::default(),
        hide_uninstalled_addons: false,
        speak_transcripts_tab: false,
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

    assert!(
        !source.contains(".truncate("),
        "Settings window must not truncate labels or subtitles (#217)"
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
        .find("\nfn ")
        .map(|offset| toggle_switch_start + offset)
        .ok_or("missing end of render_toggle_switch")?;
    let toggle_switch_fn = &source[toggle_switch_start..toggle_switch_end];
    assert!(
        toggle_switch_fn.contains(".flex_shrink_0()"),
        "render_toggle_switch must set .flex_shrink_0()"
    );

    Ok(())
}
