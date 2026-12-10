use std::collections::HashSet;

use owo_mux_core::{
    ANSI_PALETTE_LEN, AppSettings, CockpitRuntime, DEFAULT_CURSOR_OPACITY_PERCENT,
    DEFAULT_MINIMUM_CONTRAST_TENTHS, DEFAULT_MOUSE_SCROLL_MULTIPLIER,
    DEFAULT_SCROLLBACK_LIMIT_BYTES, DEFAULT_TERMINAL_FONT_FAMILY, DEFAULT_TERMINAL_FONT_SIZE_PX,
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, DEFAULT_TERMINAL_PADDING_X_PX,
    DEFAULT_TERMINAL_PADDING_Y_PX, Host, HostId, KeyModifiers, MAX_CURSOR_OPACITY_PERCENT,
    MAX_MINIMUM_CONTRAST_TENTHS, MAX_MOUSE_SCROLL_MULTIPLIER, MAX_SCROLLBACK_LIMIT_BYTES,
    MAX_TERMINAL_FONT_FAMILY_CHARS, MAX_TERMINAL_FONT_FEATURES, MAX_TERMINAL_LINE_HEIGHT_PERCENT,
    MAX_TERMINAL_PADDING_PX, MIN_CURSOR_OPACITY_PERCENT, MIN_MINIMUM_CONTRAST_TENTHS,
    MIN_MOUSE_SCROLL_MULTIPLIER, MIN_TERMINAL_LINE_HEIGHT_PERCENT, MIN_TERMINAL_PADDING_PX,
    SettingsPersistenceError, SettingsTab, SimSessionBackend, SimTerminalBackend,
    TerminalCellPoint, TerminalClipboardWritePolicy, TerminalCursorStyle, TerminalGridGeometry,
    TerminalKeyInput, TerminalPalettePreset, TerminalRgb, TerminalSettings, TerminalSettingsUpdate,
    TerminalSize, ThemeColors, ThemePreset, clamp_cursor_opacity_percent,
    clamp_line_height_percent, clamp_minimum_contrast_tenths, clamp_mouse_scroll_multiplier,
    clamp_scrollback_limit_bytes, clamp_terminal_padding_px, encode_key_input,
    encode_key_input_with_options, hit_test_terminal_cell, is_rgb_light,
    is_valid_opentype_feature_tag, parse_app_settings, parse_font_feature_spec, parse_json,
    parse_terminal_settings_json_map, parse_terminal_settings_update_json_map,
    sanitize_font_features, serialize_app_settings, terminal_palette_preset_to_json,
    terminal_settings_to_json_map, validate_font_family,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn terminal_settings_defaults_clamping_and_text_validation() -> TestResult {
    let defaults = TerminalSettings::default();
    assert_eq!(defaults.font_family, DEFAULT_TERMINAL_FONT_FAMILY);
    assert_eq!(defaults.font_size_px, DEFAULT_TERMINAL_FONT_SIZE_PX);
    assert_eq!(
        defaults.line_height_percent,
        DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT
    );
    assert!(!defaults.font_ligatures);
    assert!(defaults.font_features.is_empty());
    assert_eq!(
        defaults.ansi_palette_preset,
        TerminalPalettePreset::ThemeDefault
    );
    assert_eq!(defaults.ansi_palette_overrides, [None; ANSI_PALETTE_LEN]);
    assert_eq!(defaults.background_color, None);
    assert_eq!(defaults.foreground_color, None);
    assert_eq!(defaults.selection_background, None);
    assert_eq!(defaults.selection_foreground, None);
    assert!(!defaults.bold_is_bright);
    assert_eq!(
        defaults.minimum_contrast_tenths,
        DEFAULT_MINIMUM_CONTRAST_TENTHS
    );
    assert_eq!(defaults.cursor_style, TerminalCursorStyle::Block);
    assert_eq!(defaults.cursor_blink, None);
    assert_eq!(
        defaults.cursor_opacity_percent,
        DEFAULT_CURSOR_OPACITY_PERCENT
    );
    assert_eq!(defaults.cursor_color, None);
    assert_eq!(defaults.cursor_text_color, None);
    assert_eq!(defaults.padding_x_px, DEFAULT_TERMINAL_PADDING_X_PX);
    assert_eq!(defaults.padding_y_px, DEFAULT_TERMINAL_PADDING_Y_PX);
    assert_eq!(
        defaults.scrollback_limit_bytes,
        DEFAULT_SCROLLBACK_LIMIT_BYTES
    );
    assert_eq!(
        defaults.mouse_scroll_multiplier,
        DEFAULT_MOUSE_SCROLL_MULTIPLIER
    );
    assert!(!defaults.copy_on_select);
    assert!(defaults.macos_option_as_alt);
    assert!(!defaults.mouse_hide_while_typing);
    assert!(!defaults.predictive_echo, "predictive echo is opt-in");
    assert_eq!(
        defaults.clipboard_write_policy,
        TerminalClipboardWritePolicy::Allow
    );
    assert_eq!(defaults.effective_line_height_px(), 19.0);

    let tight = TerminalSettings {
        font_size_px: 13,
        line_height_percent: 100,
        ..TerminalSettings::default()
    };
    assert_eq!(tight.effective_line_height_px(), 15.0);

    assert_eq!(
        clamp_line_height_percent(50),
        MIN_TERMINAL_LINE_HEIGHT_PERCENT
    );
    assert_eq!(clamp_line_height_percent(150), 150);
    assert_eq!(
        clamp_line_height_percent(300),
        MAX_TERMINAL_LINE_HEIGHT_PERCENT
    );
    assert_eq!(
        clamp_minimum_contrast_tenths(0),
        MIN_MINIMUM_CONTRAST_TENTHS
    );
    assert_eq!(clamp_minimum_contrast_tenths(45), 45);
    assert_eq!(
        clamp_minimum_contrast_tenths(500),
        MAX_MINIMUM_CONTRAST_TENTHS
    );
    assert_eq!(clamp_cursor_opacity_percent(0), MIN_CURSOR_OPACITY_PERCENT);
    assert_eq!(clamp_cursor_opacity_percent(80), 80);
    assert_eq!(
        clamp_cursor_opacity_percent(255),
        MAX_CURSOR_OPACITY_PERCENT
    );
    assert_eq!(clamp_terminal_padding_px(0), MIN_TERMINAL_PADDING_PX);
    assert_eq!(clamp_terminal_padding_px(18), 18);
    assert_eq!(clamp_terminal_padding_px(99), MAX_TERMINAL_PADDING_PX);
    assert_eq!(clamp_scrollback_limit_bytes(0), 0);
    assert_eq!(
        clamp_scrollback_limit_bytes(MAX_SCROLLBACK_LIMIT_BYTES + 1),
        MAX_SCROLLBACK_LIMIT_BYTES
    );
    assert_eq!(
        clamp_mouse_scroll_multiplier(0),
        MIN_MOUSE_SCROLL_MULTIPLIER
    );
    assert_eq!(clamp_mouse_scroll_multiplier(5), 5);
    assert_eq!(
        clamp_mouse_scroll_multiplier(99),
        MAX_MOUSE_SCROLL_MULTIPLIER
    );

    assert_eq!(
        validate_font_family("  JetBrains Mono  ")?,
        "JetBrains Mono"
    );
    let max_len_name = "M".repeat(MAX_TERMINAL_FONT_FAMILY_CHARS);
    assert_eq!(validate_font_family(&max_len_name)?, max_len_name);
    assert!(validate_font_family("").is_err());
    assert!(validate_font_family("   ").is_err());
    assert!(validate_font_family("Menlo\nBold").is_err());
    assert!(validate_font_family("Menlo\x1b").is_err());
    assert!(validate_font_family(&"M".repeat(MAX_TERMINAL_FONT_FAMILY_CHARS + 1)).is_err());

    assert!(is_valid_opentype_feature_tag("liga"));
    assert!(is_valid_opentype_feature_tag("ss01"));
    assert!(!is_valid_opentype_feature_tag("lig"));
    assert!(!is_valid_opentype_feature_tag("ligaa"));
    assert!(!is_valid_opentype_feature_tag(" lig"));
    assert!(!is_valid_opentype_feature_tag("li\x07a"));
    assert!(!is_valid_opentype_feature_tag("éééé"));

    assert_eq!(parse_font_feature_spec("+liga")?, ("liga".into(), 1));
    assert_eq!(parse_font_feature_spec("-calt")?, ("calt".into(), 0));
    assert_eq!(parse_font_feature_spec("ss02")?, ("ss02".into(), 1));
    assert_eq!(parse_font_feature_spec("cv03=4")?, ("cv03".into(), 4));
    assert!(parse_font_feature_spec("").is_err());
    assert!(parse_font_feature_spec("bad=1").is_err());
    assert!(parse_font_feature_spec("ss01=abc").is_err());

    let mut oversized: Vec<(String, u32)> = (0..40).map(|i| (format!("ss{:02}", i), 1)).collect();
    oversized.push(("ss00".into(), 0));
    oversized.push(("bad".into(), 1));
    let sanitized = sanitize_font_features(&oversized);
    assert_eq!(sanitized.len(), MAX_TERMINAL_FONT_FEATURES);
    assert_eq!(sanitized[0], ("ss00".into(), 0));

    Ok(())
}

#[test]
fn terminal_enums_and_all_eleven_palettes_round_trip_cleanly() -> TestResult {
    assert_eq!(TerminalPalettePreset::ALL.len(), 11);
    let mut slugs = HashSet::new();
    let mut labels = HashSet::new();
    for preset in TerminalPalettePreset::ALL {
        let spec = preset.spec();
        assert!(slugs.insert(preset.slug()));
        assert!(labels.insert(preset.label()));
        assert_eq!(TerminalPalettePreset::parse(preset.slug())?, preset);
        assert_eq!(TerminalPalettePreset::parse(preset.label())?, preset);
        assert!(spec.background <= 0x00FF_FFFF);
        assert!(spec.foreground <= 0x00FF_FFFF);
        assert!(spec.cursor <= 0x00FF_FFFF);
        assert!(spec.selection_bg <= 0x00FF_FFFF);
        for color in spec.ansi {
            assert!(color <= 0x00FF_FFFF);
        }
        let json = terminal_palette_preset_to_json(preset);
        let ansi_arr = json
            .get("ansi")
            .and_then(|v| v.as_array())
            .ok_or("missing ansi array")?;
        assert_eq!(ansi_arr.len(), ANSI_PALETTE_LEN);
    }
    assert!(TerminalPalettePreset::SolarizedLight.is_light());
    assert!(!TerminalPalettePreset::SolarizedDark.is_light());
    assert!(!TerminalPalettePreset::CatppuccinMocha.is_light());
    assert!(TerminalPalettePreset::parse("nonexistent-theme").is_err());

    for tab in SettingsTab::ALL {
        assert_eq!(SettingsTab::parse(tab.slug())?, tab);
        assert_eq!(SettingsTab::parse(tab.label())?, tab);
    }
    assert!(SettingsTab::parse("invalid-tab").is_err());

    for style in TerminalCursorStyle::ALL {
        assert_eq!(TerminalCursorStyle::parse(style.slug())?, style);
        assert_eq!(TerminalCursorStyle::parse(style.label())?, style);
    }
    assert_eq!(
        TerminalCursorStyle::parse("block-hollow")?,
        TerminalCursorStyle::BlockHollow
    );
    assert!(TerminalCursorStyle::parse("triangle").is_err());

    for policy in TerminalClipboardWritePolicy::ALL {
        assert_eq!(TerminalClipboardWritePolicy::parse(policy.slug())?, policy);
        assert_eq!(TerminalClipboardWritePolicy::parse(policy.label())?, policy);
    }
    assert!(TerminalClipboardWritePolicy::parse("ask").is_err());

    assert!(is_rgb_light(0xFDF6E3));
    assert!(!is_rgb_light(0x101113));

    Ok(())
}

#[test]
fn terminal_settings_apply_update_and_resolve_vt_config() {
    let mut settings = TerminalSettings::default();
    let empty = TerminalSettingsUpdate::default();
    assert!(empty.is_empty());

    let mut update = TerminalSettingsUpdate {
        font_family: Some("JetBrains Mono".into()),
        font_size_px: Some(99),
        line_height_percent: Some(250),
        font_ligatures: Some(true),
        font_features: Some(vec![("calt".into(), 1), ("bad".into(), 1)]),
        ansi_palette_preset: Some(TerminalPalettePreset::CatppuccinMocha),
        background_color: Some(Some(0xFF_112233)),
        foreground_color: Some(Some(0xEEFFEE)),
        selection_background: Some(Some(0x334455)),
        selection_foreground: Some(Some(0xFFFFFF)),
        bold_is_bright: Some(true),
        minimum_contrast_tenths: Some(45),
        cursor_style: Some(TerminalCursorStyle::Bar),
        cursor_blink: Some(Some(true)),
        cursor_opacity_percent: Some(5),
        cursor_color: Some(Some(0xAABBCC)),
        cursor_text_color: Some(Some(0x000000)),
        padding_x_px: Some(20),
        padding_y_px: Some(80),
        scrollback_limit_bytes: Some(MAX_SCROLLBACK_LIMIT_BYTES + 100),
        mouse_scroll_multiplier: Some(12),
        copy_on_select: Some(true),
        macos_option_as_alt: Some(false),
        mouse_hide_while_typing: Some(true),
        clipboard_write_policy: Some(TerminalClipboardWritePolicy::Deny),
        predictive_echo: Some(true),
        ..TerminalSettingsUpdate::default()
    };
    update.ansi_palette_overrides[1] = Some(Some(0xFF0011));
    assert!(!update.is_empty());

    settings.apply_update(&update);
    assert_eq!(settings.font_family, "JetBrains Mono");
    assert_eq!(settings.font_size_px, 28);
    assert_eq!(
        settings.line_height_percent,
        MAX_TERMINAL_LINE_HEIGHT_PERCENT
    );
    assert!(settings.font_ligatures);
    assert_eq!(settings.font_features, vec![("calt".into(), 1)]);
    assert_eq!(settings.ansi_palette_overrides[1], Some(0xFF0011));
    assert_eq!(settings.background_color, Some(0x112233));
    assert_eq!(settings.cursor_opacity_percent, MIN_CURSOR_OPACITY_PERCENT);
    assert_eq!(settings.padding_x_px, 20);
    assert!(settings.predictive_echo);
    assert_eq!(settings.padding_y_px, MAX_TERMINAL_PADDING_PX);
    assert_eq!(settings.scrollback_limit_bytes, MAX_SCROLLBACK_LIMIT_BYTES);
    assert_eq!(
        settings.mouse_scroll_multiplier,
        MAX_MOUSE_SCROLL_MULTIPLIER
    );
    assert_eq!(
        settings.clipboard_write_policy,
        TerminalClipboardWritePolicy::Deny
    );

    let vt = settings.to_vt_config(&ThemeColors::from_preset(ThemePreset::OwoBrass));
    assert_eq!(vt.default_bg, 0x112233);
    assert_eq!(vt.default_fg, 0xEEFFEE);
    assert_eq!(vt.cursor_color, Some(0xAABBCC));
    assert_eq!(vt.cursor_text_color, Some(0x000000));
    assert_eq!(vt.selection_background, 0x334455);
    assert_eq!(vt.selection_foreground, Some(0xFFFFFF));
    assert_eq!(vt.ansi_palette[1], 0xFF0011);
    assert_eq!(
        vt.ansi_palette[2],
        TerminalPalettePreset::CatppuccinMocha.ansi_colors()[2]
    );
    assert!(!vt.is_light);
    assert!(vt.bold_is_bright);
    assert_eq!(vt.minimum_contrast_tenths, 45);
    assert_eq!(vt.cursor_style, TerminalCursorStyle::Bar);
    assert_eq!(vt.cursor_blink, Some(true));
    assert_eq!(
        vt.clipboard_write_policy,
        TerminalClipboardWritePolicy::Deny
    );

    let reset_patch = TerminalSettingsUpdate {
        clear_ansi_palette_overrides: true,
        background_color: Some(None),
        cursor_blink: Some(None),
        ansi_palette_preset: Some(TerminalPalettePreset::ThemeDefault),
        ..TerminalSettingsUpdate::default()
    };
    settings.apply_update(&reset_patch);
    assert_eq!(settings.ansi_palette_overrides, [None; ANSI_PALETTE_LEN]);
    assert_eq!(settings.background_color, None);
    assert_eq!(settings.cursor_blink, None);

    let light_theme = ThemeColors::from_preset(ThemePreset::SlateLight);
    let vt_light = settings.to_vt_config(&light_theme);
    assert_eq!(vt_light.default_bg, light_theme.terminal_bg);
    assert!(vt_light.is_light);
}

#[test]
fn terminal_settings_json_round_trip_and_v1_backward_compat() -> TestResult {
    let mut custom_terminal = TerminalSettings {
        font_family: "Fira Code".into(),
        font_size_px: 16,
        line_height_percent: 155,
        font_ligatures: true,
        font_features: vec![("ss01".into(), 1), ("calt".into(), 0)],
        ansi_palette_preset: TerminalPalettePreset::TokyoNight,
        background_color: Some(0x11121D),
        foreground_color: Some(0xE0E4F8),
        selection_background: Some(0x283457),
        selection_foreground: Some(0xFFFFFF),
        bold_is_bright: true,
        minimum_contrast_tenths: 35,
        cursor_style: TerminalCursorStyle::BlockHollow,
        cursor_blink: Some(false),
        cursor_opacity_percent: 85,
        cursor_color: Some(0x7AA2F7),
        cursor_text_color: Some(0x101010),
        padding_x_px: 14,
        padding_y_px: 8,
        scrollback_limit_bytes: 20_971_520,
        mouse_scroll_multiplier: 5,
        copy_on_select: true,
        macos_option_as_alt: false,
        mouse_hide_while_typing: true,
        clipboard_write_policy: TerminalClipboardWritePolicy::Deny,
        clipboard_paste_protection: false,
        predictive_echo: true,
        ..TerminalSettings::default()
    };
    custom_terminal.ansi_palette_overrides[0] = Some(0x010203);
    custom_terminal.ansi_palette_overrides[15] = Some(0xFEFDFC);

    let map = terminal_settings_to_json_map(&custom_terminal);
    assert_eq!(parse_terminal_settings_json_map(&map)?, custom_terminal);

    let app = AppSettings {
        terminal_font_size_px: 16,
        terminal: custom_terminal.clone(),
        ..AppSettings::default()
    };
    let serialized = serialize_app_settings(&app);
    assert_eq!(parse_app_settings(&serialized)?, app);

    let legacy_json = r#"{"version": 1, "terminal_font_size_px": 18}"#;
    let parsed_legacy = parse_app_settings(legacy_json)?;
    assert_eq!(parsed_legacy.terminal_font_size_px, 18);
    assert_eq!(parsed_legacy.terminal.font_size_px, 18);
    assert_eq!(
        parsed_legacy.terminal.font_family,
        DEFAULT_TERMINAL_FONT_FAMILY
    );

    let nested_only = r#"{"version": 1, "terminal": {"font_size_px": 21}}"#;
    let parsed_nested = parse_app_settings(nested_only)?;
    assert_eq!(parsed_nested.terminal_font_size_px, 21);
    assert_eq!(parsed_nested.terminal.font_size_px, 21);

    let nested_wins =
        r#"{"version": 1, "terminal_font_size_px": 15, "terminal": {"font_size_px": 22}}"#;
    let parsed_both = parse_app_settings(nested_wins)?;
    assert_eq!(parsed_both.terminal_font_size_px, 22);
    assert_eq!(parsed_both.terminal.font_size_px, 22);

    let legacy_mutated = AppSettings {
        terminal_font_size_px: 19,
        ..AppSettings::default()
    };
    let resaved = parse_app_settings(&serialize_app_settings(&legacy_mutated))?;
    assert_eq!(resaved.terminal_font_size_px, 19);
    assert_eq!(resaved.terminal.font_size_px, 19);

    let unknown_doc = parse_json(r#"{"unknown_key": true}"#)?;
    let unknown_map = unknown_doc.as_object().ok_or("expected object")?;
    assert!(matches!(
        parse_terminal_settings_update_json_map(unknown_map, true),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(parse_terminal_settings_update_json_map(unknown_map, false)?.is_empty());

    let valid_extended_palette =
        parse_json(r##"{"ansi_palette_overrides": {"16": "#112233", "255": "#ABCDEF"}}"##)?;
    let valid_extended_map = valid_extended_palette.as_object().ok_or("expected object")?;
    let ext_update = parse_terminal_settings_update_json_map(valid_extended_map, true)?;
    assert_eq!(
        ext_update.extended_palette_overrides.get(&16),
        Some(&Some(0x112233))
    );
    assert_eq!(
        ext_update.extended_palette_overrides.get(&255),
        Some(&Some(0xABCDEF))
    );

    let bad_palette = parse_json(r##"{"ansi_palette_overrides": {"256": "#FFFFFF"}}"##)?;
    let bad_palette_map = bad_palette.as_object().ok_or("expected object")?;
    assert!(parse_terminal_settings_update_json_map(bad_palette_map, true).is_err());

    Ok(())
}

#[test]
fn five_layer_precedence_and_sim_osc_10_11_12_overrides() -> TestResult {
    use owo_mux_core::{
        SimTerminalBackend, TerminalBackend, TerminalRgb, TerminalSize,
        resolve_effective_terminal_settings,
    };

    // Layer 3 (Ghostty overlay) < Layer 4 (sparse user overrides).
    let (ghostty_overlay, _) = owo_mux_core::parse_ghostty_config(
        "font-family = JetBrains Mono\nfont-size = 15\nbackground = #112233\npalette = 200=#445566\n",
    );
    let mut user_overrides = TerminalSettingsUpdate {
        font_size_px: Some(18),
        ..TerminalSettingsUpdate::default()
    };
    let effective = resolve_effective_terminal_settings(Some(&ghostty_overlay), &user_overrides);
    assert_eq!(effective.font_family, "JetBrains Mono");
    assert_eq!(effective.font_size_px, 18);
    assert_eq!(effective.background_color, Some(0x112233));
    assert_eq!(effective.extended_palette_overrides.get(&200), Some(&0x445566));

    // diff_from_defaults captures only non-default user fields; merge_from layers higher overrides.
    let mut persisted_user = TerminalSettings::default();
    persisted_user.apply_update(&user_overrides);
    assert_eq!(persisted_user.diff_from_defaults(), user_overrides);
    user_overrides.merge_from(&TerminalSettingsUpdate {
        font_family: Some("Iosevka".into()),
        ..TerminalSettingsUpdate::default()
    });
    let effective_after_merge =
        resolve_effective_terminal_settings(Some(&ghostty_overlay), &user_overrides);
    assert_eq!(effective_after_merge.font_family, "Iosevka");
    assert_eq!(effective_after_merge.font_size_px, 18);

    // Layer 5: runtime TUI OSC 10/11/12 overrides win over TerminalVtConfig, and OSC 110/111/112 reset back.
    let mut sim = SimTerminalBackend::new(TerminalSize::new(80, 24, 640, 456)?);
    let vt_cfg = effective.to_vt_config(&ThemeColors::default());
    sim.apply_terminal_config(&vt_cfg);
    let base_snap = sim.snapshot()?;
    assert_eq!(base_snap.palette.default_bg, TerminalRgb::from_u32(0x112233));

    sim.feed_bytes(b"\x1b]10;#AABBCC\x07\x1b]11;#223344\x07\x1b]12;#DDEEFF\x07")?;
    let osc_snap = sim.snapshot()?;
    assert_eq!(osc_snap.palette.default_fg, TerminalRgb::from_u32(0xAABBCC));
    assert_eq!(osc_snap.palette.default_bg, TerminalRgb::from_u32(0x223344));
    assert_eq!(
        osc_snap.palette.cursor,
        Some(TerminalRgb::from_u32(0xDDEEFF))
    );

    sim.feed_bytes(b"\x1b]110\x07\x1b]111\x07\x1b]112\x07")?;
    let reset_snap = sim.snapshot()?;
    assert_eq!(reset_snap.palette.default_bg, TerminalRgb::from_u32(0x112233));

    Ok(())
}

#[test]
fn hit_test_terminal_cell_respects_asymmetric_x_and_y_padding() {
    let geometry = TerminalGridGeometry {
        bounds_origin_x: 100.0,
        bounds_origin_y: 50.0,
        padding_x_px: 24.0,
        padding_y_px: 6.0,
        cell_width_px: 8.0,
        line_height_px: 19.0,
        cols: 10,
        rows: 4,
    };
    assert_eq!(
        hit_test_terminal_cell(124.0, 56.0, geometry),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(132.0, 75.0, geometry),
        Some(TerminalCellPoint { col: 1, row: 1 })
    );
    assert_eq!(
        hit_test_terminal_cell(
            124.0,
            56.0,
            TerminalGridGeometry {
                padding_x_px: -1.0,
                ..geometry
            }
        ),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(
            124.0,
            56.0,
            TerminalGridGeometry {
                padding_y_px: f32::NAN,
                ..geometry
            }
        ),
        None
    );
}

#[test]
fn encode_key_input_with_options_respects_macos_option_as_alt() {
    let opt_b = TerminalKeyInput {
        key: "b".into(),
        key_char: Some("∫".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input(&opt_b, false), Some(b"\x1bb".to_vec()));
    assert_eq!(
        encode_key_input_with_options(&opt_b, false, true),
        Some(b"\x1bb".to_vec())
    );
    assert_eq!(
        encode_key_input_with_options(&opt_b, false, false),
        Some("∫".as_bytes().to_vec())
    );

    let opt_3 = TerminalKeyInput {
        key: "3".into(),
        key_char: Some("£".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input_with_options(&opt_3, false, false),
        Some("£".as_bytes().to_vec())
    );

    let dead_key = TerminalKeyInput {
        key: "e".into(),
        key_char: None,
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_key_input_with_options(&dead_key, false, false), None);

    let opt_space = TerminalKeyInput {
        key: "space".into(),
        key_char: Some("\u{00A0}".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input_with_options(&opt_space, false, true),
        Some(b"\x1b ".to_vec())
    );
    assert_eq!(
        encode_key_input_with_options(&opt_space, false, false),
        Some("\u{00A0}".as_bytes().to_vec())
    );

    let opt_backspace = TerminalKeyInput {
        key: "backspace".into(),
        key_char: None,
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input_with_options(&opt_backspace, false, true),
        Some(vec![0x1B, 0x7F])
    );
    assert_eq!(
        encode_key_input_with_options(&opt_backspace, false, false),
        Some(vec![0x7F])
    );

    let opt_left = TerminalKeyInput {
        key: "left".into(),
        key_char: None,
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(
        encode_key_input_with_options(&opt_left, false, true),
        Some(b"\x1b[1;3D".to_vec())
    );
    assert_eq!(
        encode_key_input_with_options(&opt_left, false, false),
        Some(b"\x1b[D".to_vec())
    );
}

#[test]
fn cockpit_runtime_fans_out_terminal_config_and_enforces_option_and_osc52_policy() -> TestResult {
    let host_id = HostId::new("local");
    let host = Host::local(host_id.clone(), "Local");
    let mut runtime = CockpitRuntime::new(
        host,
        SimSessionBackend::new(),
        TerminalSize::new(80, 24, 8, 19)?,
        |size| Ok(SimTerminalBackend::new(size)),
    );

    let s1 = runtime.spawn_local_session("one".into(), None)?;

    let mut settings = TerminalSettings {
        ansi_palette_preset: TerminalPalettePreset::Dracula,
        cursor_style: TerminalCursorStyle::Underline,
        cursor_blink: Some(true),
        clipboard_write_policy: TerminalClipboardWritePolicy::Deny,
        ..TerminalSettings::default()
    };
    let vt_deny = settings.to_vt_config(&ThemeColors::default());
    runtime.apply_terminal_config(vt_deny.clone());

    assert_eq!(runtime.terminal_vt_config(), Some(&vt_deny));
    assert_eq!(
        runtime
            .terminal(s1)
            .and_then(SimTerminalBackend::applied_terminal_config),
        Some(&vt_deny)
    );

    let snap = runtime
        .active_snapshot()?
        .ok_or("missing active snapshot")?;
    assert_eq!(snap.cursor.style, TerminalCursorStyle::Underline);
    assert!(snap.cursor.blinking);
    assert_eq!(
        snap.palette.default_bg,
        TerminalRgb::from_u32(TerminalPalettePreset::Dracula.spec().background)
    );

    let s2 = runtime.spawn_local_session("two".into(), None)?;
    assert_eq!(
        runtime
            .terminal(s2)
            .and_then(SimTerminalBackend::applied_terminal_config),
        Some(&vt_deny)
    );

    let s3 = runtime.adopt_session(&host_id, "adopted".into(), None)?;
    assert_eq!(
        runtime
            .terminal(s3)
            .and_then(SimTerminalBackend::applied_terminal_config),
        Some(&vt_deny)
    );

    runtime.set_option_as_alt(false);
    assert!(!runtime.option_as_alt());
    let opt_3 = TerminalKeyInput {
        key: "3".into(),
        key_char: Some("£".into()),
        modifiers: KeyModifiers {
            alt: true,
            ..KeyModifiers::default()
        },
    };
    assert!(runtime.send_key_to_active(&opt_3)?);
    assert_eq!(
        runtime.session_backend().written_input(s2),
        Some("£".as_bytes())
    );

    runtime
        .session_backend_mut()
        .push_output(s2, b"\x1b]52;c;aGVsbG8=\x07".to_vec())?;
    let _ = runtime.pump_events_at(100)?;
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    settings.clipboard_write_policy = TerminalClipboardWritePolicy::Allow;
    runtime.apply_terminal_config(settings.to_vt_config(&ThemeColors::default()));
    runtime
        .session_backend_mut()
        .push_output(s2, b"\x1b]52;c;aGVsbG8=\x07".to_vec())?;
    let _ = runtime.pump_events_at(200)?;
    assert_eq!(
        runtime.take_pending_clipboard_write(),
        Some("hello".to_string())
    );

    Ok(())
}
