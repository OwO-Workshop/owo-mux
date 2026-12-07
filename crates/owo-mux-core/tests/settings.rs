use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AppSettings, DEFAULT_SETTINGS_RELATIVE_PATH, DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR,
    DEFAULT_TERMINAL_FG, DEFAULT_TERMINAL_FONT_SIZE_PX, DefaultSidebarMode, IconPackId,
    MAX_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_FONT_SIZE_PX, SETTINGS_SCHEMA_VERSION,
    SettingsPersistenceError, TERMINAL_FONT_SIZE_STEP_PX, ThemeColors, ThemePreset,
    clamp_terminal_font_size_px, debug_overlay_next_deadline_ms, default_config_path,
    default_settings_path, load_app_settings, load_app_settings_or_default,
    load_app_settings_or_default_with_config_dir, load_embedded_shared_themes, parse_app_settings,
    parse_shared_themes_json, save_app_settings_atomic, serialize_app_settings,
    step_terminal_font_size_px, terminal_line_height_for_font_size,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Monotonic counter keeping temporary test directories unique across parallel test threads.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory cleaned up automatically when the test finishes.
struct TempDir {
    /// Absolute path to the created temporary directory.
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique temporary directory under `std::env::temp_dir()` with the given `prefix`.
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-settings-core-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Returns the filesystem path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn defaults_paths_and_theme_preset_metadata_match_contract() {
    let home = Path::new("/home/user");
    assert_eq!(
        DEFAULT_SETTINGS_RELATIVE_PATH,
        "Library/Application Support/owo/mux/settings.json"
    );
    assert_eq!(
        default_settings_path(home),
        home.join(DEFAULT_SETTINGS_RELATIVE_PATH)
    );
    assert_ne!(default_settings_path(home), default_config_path(home));
    assert_eq!(SETTINGS_SCHEMA_VERSION, 1);

    let defaults = AppSettings::default();
    assert_eq!(defaults.icon_pack, IconPackId::OwOStandard);
    assert_eq!(defaults.theme_preset, ThemePreset::OwoBrass);
    assert_eq!(ThemePreset::default(), ThemePreset::OwoBrass);
    assert_eq!(
        ThemePreset::parse("default").ok(),
        Some(ThemePreset::OwoBrass)
    );
    assert_eq!(
        ThemePreset::parse("owo-brass").ok(),
        Some(ThemePreset::OwoBrass)
    );
    assert_eq!(
        ThemePreset::parse("owo_brass").ok(),
        Some(ThemePreset::OwoBrass)
    );
    assert_eq!(
        ThemePreset::parse("OwO Brass").ok(),
        Some(ThemePreset::OwoBrass)
    );
    assert_eq!(
        ThemePreset::parse("midnight").ok(),
        Some(ThemePreset::Midnight)
    );
    let owo_brass = ThemeColors::default();
    assert_eq!(owo_brass, ThemeColors::from_preset(ThemePreset::OwoBrass));
    assert_eq!(owo_brass.bg_window, 0x101113);
    assert_eq!(owo_brass.bg_panel, 0x17191D);
    assert_eq!(owo_brass.bg_surface, 0x121417);
    assert_eq!(owo_brass.bg_surface_active, 0x1F2228);
    assert_eq!(owo_brass.bg_surface_hover, 0x1F2228);
    assert_eq!(owo_brass.border_subtle, 0x262930);
    assert_eq!(owo_brass.border_accent, 0x8DB4FF);
    assert_eq!(owo_brass.text_primary, 0xECEAE4);
    assert_eq!(owo_brass.text_secondary, 0xB8B6B0);
    assert_eq!(owo_brass.text_muted, 0x8C8F96);
    assert_eq!(owo_brass.status_running, 0x56D364);
    assert_eq!(owo_brass.status_attention, 0xE3B341);
    assert_eq!(owo_brass.status_stopped, 0x7C5CFF);
    assert_eq!(owo_brass.status_error, 0xFF6A5C);
    assert_eq!(owo_brass.context_warn, 0xE3B341);
    assert_eq!(owo_brass.accent_primary, 0xC8A86B);
    assert_eq!(owo_brass.accent_primary_hover, 0xDEC084);
    assert_eq!(owo_brass.terminal_bg, 0x101113);
    assert_eq!(owo_brass.terminal_fg, 0xECEAE4);
    assert_eq!(owo_brass.terminal_cursor, 0x8DB4FF);
    assert_eq!(DEFAULT_TERMINAL_BG.to_u32(), 0x101113);
    assert_eq!(DEFAULT_TERMINAL_FG.to_u32(), 0xECEAE4);
    assert_eq!(DEFAULT_TERMINAL_CURSOR.to_u32(), 0x8DB4FF);
    assert_eq!(defaults.attention_color, None);
    assert!(defaults.show_inline_buddies);
    assert_eq!(defaults.default_sidebar_mode, DefaultSidebarMode::Expanded);
    assert_eq!(
        defaults.terminal_font_size_px,
        DEFAULT_TERMINAL_FONT_SIZE_PX
    );
    assert_eq!(DEFAULT_TERMINAL_FONT_SIZE_PX, 13);
    assert_eq!(MIN_TERMINAL_FONT_SIZE_PX, 9);
    assert_eq!(MAX_TERMINAL_FONT_SIZE_PX, 28);
    assert_eq!(TERMINAL_FONT_SIZE_STEP_PX, 1);

    assert_eq!(
        ThemePreset::ALL,
        [
            ThemePreset::OwoBrass,
            ThemePreset::Midnight,
            ThemePreset::Nord,
            ThemePreset::Gruvbox,
            ThemePreset::Catppuccin,
            ThemePreset::TokyoNight,
            ThemePreset::MonochromeDark,
            ThemePreset::SlateLight,
            ThemePreset::MonochromeLight,
        ]
    );
    assert_eq!(ThemePreset::OwoBrass.label(), "OwO Brass");
    assert_eq!(ThemePreset::OwoBrass.as_str(), "owo-brass");
    assert_eq!(ThemePreset::Midnight.label(), "Midnight");
    assert_eq!(ThemePreset::Nord.label(), "Nord");
    assert_eq!(ThemePreset::Gruvbox.label(), "Gruvbox");
    assert_eq!(ThemePreset::Catppuccin.label(), "Catppuccin");
    assert_eq!(ThemePreset::TokyoNight.label(), "Tokyo Night");
    assert_eq!(ThemePreset::MonochromeDark.label(), "Monochrome Dark");
    assert_eq!(ThemePreset::SlateLight.label(), "Slate Light");
    assert_eq!(ThemePreset::MonochromeLight.label(), "Monochrome Light");

    assert_eq!(ThemePreset::TokyoNight.as_str(), "tokyo_night");
    assert_eq!(ThemePreset::MonochromeDark.as_str(), "monochrome_dark");
    assert_eq!(ThemePreset::MonochromeLight.as_str(), "monochrome_light");
    assert_eq!(
        ThemePreset::parse("tokyo_night").ok(),
        Some(ThemePreset::TokyoNight)
    );
    assert_eq!(
        ThemePreset::parse("Tokyo Night").ok(),
        Some(ThemePreset::TokyoNight)
    );
    assert_eq!(
        ThemePreset::parse("monochrome_dark").ok(),
        Some(ThemePreset::MonochromeDark)
    );
    assert_eq!(
        ThemePreset::parse("monochrome-dark").ok(),
        Some(ThemePreset::MonochromeDark)
    );
    assert_eq!(
        ThemePreset::parse("Monochrome Dark").ok(),
        Some(ThemePreset::MonochromeDark)
    );
    assert_eq!(
        ThemePreset::parse("monochrome_light").ok(),
        Some(ThemePreset::MonochromeLight)
    );
    assert_eq!(
        ThemePreset::parse("monochrome-light").ok(),
        Some(ThemePreset::MonochromeLight)
    );
    assert_eq!(
        ThemePreset::parse("Monochrome Light").ok(),
        Some(ThemePreset::MonochromeLight)
    );

    for preset in ThemePreset::ALL {
        let base = ThemeColors::from_preset(preset);
        let err_r = (base.status_error >> 16) & 0xFF;
        let err_g = (base.status_error >> 8) & 0xFF;
        let err_b = base.status_error & 0xFF;
        assert!(
            err_r >= 0xB0 && err_r > err_g && err_r > err_b,
            "expected unmistakably red status_error for {preset:?}, got #{:06X}",
            base.status_error
        );
        let resolved = ThemeColors::resolve(preset, Some(0x22D3EE));
        assert_eq!(resolved.status_attention, 0x22D3EE);
        assert_eq!(resolved.status_error, base.status_error);
        let json = resolved.to_json();
        assert!(json.get("terminal_bg").is_some());
        assert!(json.get("terminal_fg").is_some());
        assert!(json.get("terminal_cursor").is_some());
    }

    assert_eq!(
        DefaultSidebarMode::ALL,
        [DefaultSidebarMode::Expanded, DefaultSidebarMode::Condensed]
    );
    assert_eq!(
        DefaultSidebarMode::Expanded.to_sidebar_mode(),
        owo_mux_core::SidebarMode::Expanded
    );
    assert_eq!(
        DefaultSidebarMode::Condensed.to_sidebar_mode(),
        owo_mux_core::SidebarMode::Condensed
    );
    assert_eq!(DefaultSidebarMode::Expanded.slug(), "expanded");
    assert_eq!(DefaultSidebarMode::Condensed.slug(), "condensed");
    assert_eq!(DefaultSidebarMode::Expanded.label(), "Expanded");
    assert_eq!(DefaultSidebarMode::Condensed.label(), "Condensed");
}

#[test]
fn settings_serialize_parse_and_atomic_save_round_trip_with_owner_only_permissions() -> TestResult {
    let dir = TempDir::new("roundtrip")?;
    let home = dir.path();
    let settings_path = default_settings_path(home);
    let config_path = default_config_path(home);
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let sentinel_config = "# user edited config\n[tickets]\n";
    fs::write(&config_path, sentinel_config)?;

    assert_eq!(load_app_settings(&settings_path)?, None);

    for icon_pack in IconPackId::ALL {
        for theme_preset in ThemePreset::ALL {
            for show_inline_buddies in [true, false] {
                for default_sidebar_mode in DefaultSidebarMode::ALL {
                    for attention_color in [None, Some(0x22D3EE)] {
                        let expected = AppSettings {
                            icon_pack,
                            theme_preset,
                            attention_color,
                            show_inline_buddies,
                            default_sidebar_mode,
                            terminal_font_size_px: DEFAULT_TERMINAL_FONT_SIZE_PX,
                            dangerously_skip_permissions: false,
                            confirm_close_session: true,
                            keep_alive_enabled: true,
                            debug_mode: false,
                            notifications: owo_mux_core::NotificationSettings::default(),
                            status_bar: owo_mux_core::StatusBarSettings::default(),
                            easter_egg_packs_unlocked: false,
                            hide_uninstalled_addons: false,
                            control_tile_hidden: false,
                            speak_tab_mode: owo_mux_core::SpeakTabMode::Auto,
                            speak_transcripts_tab: false,
                            terminal: owo_mux_core::TerminalSettings::default(),
                        };
                        let serialized = serialize_app_settings(&expected);
                        assert!(serialized.ends_with('\n'));
                        assert_eq!(parse_app_settings(&serialized)?, expected);

                        save_app_settings_atomic(&settings_path, &expected)?;
                        assert_eq!(load_app_settings(&settings_path)?, Some(expected));

                        #[cfg(unix)]
                        {
                            let mode = fs::metadata(&settings_path)?.permissions().mode() & 0o777;
                            assert_eq!(mode, 0o600);
                        }
                    }
                }
            }
        }
    }

    assert_eq!(fs::read_to_string(&config_path)?, sentinel_config);
    Ok(())
}

#[test]
fn settings_parse_ignores_unknown_keys_and_defaults_missing_optional_fields() -> TestResult {
    let with_unknown = r#"{
        "version": 1,
        "icon_pack": "code_buddy_standard",
        "theme_preset": "gruvbox",
        "show_inline_buddies": false,
        "default_sidebar_mode": "condensed",
        "future_toggle": true,
        "future_nested": {"nested_key": [1, 2, 3]}
    }"#;
    let parsed = parse_app_settings(with_unknown)?;
    assert_eq!(
        parsed,
        AppSettings {
            icon_pack: IconPackId::OwOStandard,
            theme_preset: ThemePreset::Gruvbox,
            attention_color: None,
            show_inline_buddies: false,
            default_sidebar_mode: DefaultSidebarMode::Condensed,
            terminal_font_size_px: DEFAULT_TERMINAL_FONT_SIZE_PX,
            dangerously_skip_permissions: false,
            confirm_close_session: true,
            keep_alive_enabled: true,
            debug_mode: false,
            notifications: owo_mux_core::NotificationSettings::default(),
            status_bar: owo_mux_core::StatusBarSettings::default(),
            easter_egg_packs_unlocked: false,
            hide_uninstalled_addons: false,
            control_tile_hidden: false,
            speak_tab_mode: owo_mux_core::SpeakTabMode::Auto,
            speak_transcripts_tab: false,
            terminal: owo_mux_core::TerminalSettings::default(),
        }
    );

    let with_attention = r##"{
        "version": 1,
        "theme_preset": "monochrome_dark",
        "attention_color": "#a78bfa"
    }"##;
    assert_eq!(
        parse_app_settings(with_attention)?,
        AppSettings {
            theme_preset: ThemePreset::MonochromeDark,
            attention_color: Some(0xA78BFA),
            ..AppSettings::default()
        }
    );

    let minimal = r#"{"version": 1, "theme_preset": "nord"}"#;
    assert_eq!(
        parse_app_settings(minimal)?,
        AppSettings {
            theme_preset: ThemePreset::Nord,
            ..AppSettings::default()
        }
    );

    let legacy_hidden = r#"{"version": 1, "default_sidebar_mode": "  HIDDEN  "}"#;
    assert_eq!(
        parse_app_settings(legacy_hidden)?,
        AppSettings {
            default_sidebar_mode: DefaultSidebarMode::Condensed,
            ..AppSettings::default()
        }
    );
    assert_eq!(
        DefaultSidebarMode::parse("hidden")?,
        DefaultSidebarMode::Condensed
    );

    let explicit_nulls = r#"{
        "version": 1,
        "icon_pack": null,
        "theme_preset": null,
        "attention_color": null,
        "show_inline_buddies": null,
        "default_sidebar_mode": null
    }"#;
    assert_eq!(parse_app_settings(explicit_nulls)?, AppSettings::default());

    Ok(())
}

#[test]
fn settings_parse_returns_typed_errors_and_loader_degrades_gracefully_on_missing_or_corrupt()
-> TestResult {
    let dir = TempDir::new("corrupt")?;
    let missing_path = dir.path().join("does-not-exist.json");
    assert_eq!(load_app_settings(&missing_path)?, None);
    let (missing_settings, missing_err) = load_app_settings_or_default(&missing_path);
    assert_eq!(missing_settings, AppSettings::default());
    assert_eq!(missing_err, None);

    assert_eq!(
        parse_app_settings(r#"{"version": 2}"#),
        Err(SettingsPersistenceError::UnsupportedVersion(2))
    );
    assert_eq!(
        parse_app_settings(r#"{"version": 0}"#),
        Err(SettingsPersistenceError::UnsupportedVersion(0))
    );
    assert!(matches!(
        parse_app_settings("[]"),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings("{not valid json"),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "show_inline_buddies": "yes"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "icon_pack": 42}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "icon_pack": "nonexistent_pack"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "theme_preset": "ultraviolet"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "default_sidebar_mode": "floating"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "attention_color": "not-hex"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r##"{"version": 1, "attention_color": "#FFF"}"##),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "attention_color": 123456}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));

    let corrupt_path = dir.path().join("settings.json");
    fs::write(&corrupt_path, "{corrupt json!!!")?;
    assert!(matches!(
        load_app_settings(&corrupt_path),
        Err(SettingsPersistenceError::Parse(_))
    ));
    let (fallback_settings, fallback_err) = load_app_settings_or_default(&corrupt_path);
    assert_eq!(fallback_settings, AppSettings::default());
    assert!(matches!(
        fallback_err,
        Some(SettingsPersistenceError::Parse(_))
    ));

    let unsupported_path = dir.path().join("future.json");
    fs::write(&unsupported_path, r#"{"version": 99}"#)?;
    let (future_settings, future_err) = load_app_settings_or_default(&unsupported_path);
    assert_eq!(future_settings, AppSettings::default());
    assert_eq!(
        future_err,
        Some(SettingsPersistenceError::UnsupportedVersion(99))
    );

    assert!(matches!(
        load_app_settings(dir.path()),
        Err(SettingsPersistenceError::Io { .. })
    ));
    let (io_settings, io_err) = load_app_settings_or_default(dir.path());
    assert_eq!(io_settings, AppSettings::default());
    assert!(matches!(io_err, Some(SettingsPersistenceError::Io { .. })));

    Ok(())
}

#[test]
fn terminal_font_size_clamps_steps_scales_line_height_and_persists_cleanly() -> TestResult {
    assert_eq!(clamp_terminal_font_size_px(0), MIN_TERMINAL_FONT_SIZE_PX);
    assert_eq!(clamp_terminal_font_size_px(8), MIN_TERMINAL_FONT_SIZE_PX);
    assert_eq!(clamp_terminal_font_size_px(9), MIN_TERMINAL_FONT_SIZE_PX);
    assert_eq!(clamp_terminal_font_size_px(13), 13);
    assert_eq!(clamp_terminal_font_size_px(28), MAX_TERMINAL_FONT_SIZE_PX);
    assert_eq!(clamp_terminal_font_size_px(29), MAX_TERMINAL_FONT_SIZE_PX);
    assert_eq!(
        clamp_terminal_font_size_px(u8::MAX),
        MAX_TERMINAL_FONT_SIZE_PX
    );

    assert_eq!(step_terminal_font_size_px(13, 1), 14);
    assert_eq!(step_terminal_font_size_px(13, -1), 12);
    assert_eq!(step_terminal_font_size_px(MIN_TERMINAL_FONT_SIZE_PX, -1), 9);
    assert_eq!(step_terminal_font_size_px(MAX_TERMINAL_FONT_SIZE_PX, 1), 28);
    assert_eq!(step_terminal_font_size_px(9, i8::MIN), 9);
    assert_eq!(step_terminal_font_size_px(28, i8::MAX), 28);

    assert_eq!(terminal_line_height_for_font_size(13.0), 19.0);
    assert_eq!(terminal_line_height_for_font_size(9.0), 13.0);
    assert_eq!(terminal_line_height_for_font_size(28.0), 41.0);
    assert_eq!(terminal_line_height_for_font_size(f32::NAN), 19.0);
    assert_eq!(terminal_line_height_for_font_size(f32::INFINITY), 19.0);
    assert_eq!(terminal_line_height_for_font_size(2.0), 13.0);
    assert_eq!(terminal_line_height_for_font_size(99.0), 41.0);
    for size in MIN_TERMINAL_FONT_SIZE_PX..=MAX_TERMINAL_FONT_SIZE_PX {
        let font = f32::from(size);
        let line_height = terminal_line_height_for_font_size(font);
        assert!(line_height >= font + 2.0);
    }

    let parsed_valid = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": 18}"#)?;
    assert_eq!(parsed_valid.terminal_font_size_px, 18);

    let parsed_float = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": 15.6}"#)?;
    assert_eq!(parsed_float.terminal_font_size_px, 16);

    let parsed_low = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": 3}"#)?;
    assert_eq!(parsed_low.terminal_font_size_px, MIN_TERMINAL_FONT_SIZE_PX);

    let parsed_negative = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": -10}"#)?;
    assert_eq!(
        parsed_negative.terminal_font_size_px,
        MIN_TERMINAL_FONT_SIZE_PX
    );

    let parsed_high = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": 99}"#)?;
    assert_eq!(parsed_high.terminal_font_size_px, MAX_TERMINAL_FONT_SIZE_PX);

    let parsed_null = parse_app_settings(r#"{"version": 1, "terminal_font_size_px": null}"#)?;
    assert_eq!(
        parsed_null.terminal_font_size_px,
        DEFAULT_TERMINAL_FONT_SIZE_PX
    );

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "terminal_font_size_px": "16px"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "terminal_font_size_px": true}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));

    let custom = AppSettings {
        terminal_font_size_px: 20,
        terminal: owo_mux_core::TerminalSettings {
            font_size_px: 20,
            ..owo_mux_core::TerminalSettings::default()
        },
        ..AppSettings::default()
    };
    let serialized = serialize_app_settings(&custom);
    assert_eq!(parse_app_settings(&serialized)?, custom);

    let unclamped = AppSettings {
        terminal_font_size_px: 50,
        ..AppSettings::default()
    };
    assert_eq!(
        parse_app_settings(&serialize_app_settings(&unclamped))?.terminal_font_size_px,
        MAX_TERMINAL_FONT_SIZE_PX
    );

    Ok(())
}

#[test]
fn settings_dangerously_skip_permissions_defaults_false_round_trips_and_validates() -> TestResult {
    assert!(!AppSettings::default().dangerously_skip_permissions);

    let legacy_without_field = r#"{"version": 1, "theme_preset": "midnight"}"#;
    assert!(!parse_app_settings(legacy_without_field)?.dangerously_skip_permissions);

    let explicit_null = r#"{"version": 1, "dangerously_skip_permissions": null}"#;
    assert!(!parse_app_settings(explicit_null)?.dangerously_skip_permissions);

    let enabled = AppSettings {
        dangerously_skip_permissions: true,
        ..AppSettings::default()
    };
    let serialized = serialize_app_settings(&enabled);
    assert!(serialized.contains("\"dangerously_skip_permissions\":true"));
    assert_eq!(parse_app_settings(&serialized)?, enabled);

    let disabled = AppSettings {
        dangerously_skip_permissions: false,
        ..AppSettings::default()
    };
    let serialized_off = serialize_app_settings(&disabled);
    assert!(serialized_off.contains("\"dangerously_skip_permissions\":false"));
    assert_eq!(parse_app_settings(&serialized_off)?, disabled);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "dangerously_skip_permissions": "true"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "dangerously_skip_permissions": 1}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn settings_confirm_close_session_defaults_true_round_trips_and_validates() -> TestResult {
    assert!(AppSettings::default().confirm_close_session);

    let legacy_without_field = r#"{"version": 1, "theme_preset": "midnight"}"#;
    assert!(parse_app_settings(legacy_without_field)?.confirm_close_session);

    let explicit_null = r#"{"version": 1, "confirm_close_session": null}"#;
    assert!(parse_app_settings(explicit_null)?.confirm_close_session);

    let disabled = AppSettings {
        confirm_close_session: false,
        ..AppSettings::default()
    };
    let serialized_off = serialize_app_settings(&disabled);
    assert!(serialized_off.contains("\"confirm_close_session\":false"));
    assert_eq!(parse_app_settings(&serialized_off)?, disabled);

    let enabled = AppSettings {
        confirm_close_session: true,
        ..AppSettings::default()
    };
    let serialized_on = serialize_app_settings(&enabled);
    assert!(serialized_on.contains("\"confirm_close_session\":true"));
    assert_eq!(parse_app_settings(&serialized_on)?, enabled);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "confirm_close_session": "false"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "confirm_close_session": 0}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn settings_notifications_default_round_trip_clamp_and_validate() -> TestResult {
    let defaults = AppSettings::default().notifications;
    assert!(defaults.toast_enabled);
    assert!(defaults.bell_enabled);
    assert!(defaults.auto_dismiss);
    assert_eq!(defaults.auto_dismiss_secs, 6);
    assert!(defaults.notify_on_attention);
    assert!(defaults.notify_on_error);
    assert!(defaults.notify_on_info);
    assert_eq!(defaults.toast_info_color, None);
    assert_eq!(defaults.toast_attention_color, None);
    assert_eq!(defaults.toast_error_color, None);
    assert_eq!(defaults.toast_success_color, None);

    let legacy_without_notifications = r#"{"version": 1, "theme_preset": "midnight"}"#;
    assert_eq!(
        parse_app_settings(legacy_without_notifications)?.notifications,
        defaults
    );

    let null_notifications = r#"{"version": 1, "notifications": null}"#;
    assert_eq!(
        parse_app_settings(null_notifications)?.notifications,
        defaults
    );

    let clamped_low =
        parse_app_settings(r#"{"version": 1, "notifications": {"auto_dismiss_secs": 1}}"#)?;
    assert_eq!(clamped_low.notifications.auto_dismiss_secs, 2);

    let clamped_high =
        parse_app_settings(r#"{"version": 1, "notifications": {"auto_dismiss_secs": 120}}"#)?;
    assert_eq!(clamped_high.notifications.auto_dismiss_secs, 60);

    let custom = AppSettings {
        notifications: owo_mux_core::NotificationSettings {
            toast_enabled: true,
            bell_enabled: false,
            auto_dismiss: false,
            auto_dismiss_secs: 15,
            notify_on_attention: true,
            notify_on_error: false,
            notify_on_info: true,
            toast_info_color: Some(0x38BDF8),
            toast_attention_color: Some(0xF59E0B),
            toast_error_color: Some(0xEF4444),
            toast_success_color: Some(0x10B981),
        },
        ..AppSettings::default()
    };
    let serialized = serialize_app_settings(&custom);
    assert!(serialized.contains("\"notifications\":{"));
    assert!(serialized.contains("\"toast_info_color\":\"#38BDF8\""));
    assert!(serialized.contains("\"auto_dismiss\":false"));
    assert_eq!(parse_app_settings(&serialized)?, custom);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "notifications": "invalid"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "notifications": {"toast_enabled": "yes"}}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "notifications": {"auto_dismiss_secs": "6s"}}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r##"{"version": 1, "notifications": {"toast_error_color": "#ZZZ"}}"##),
        Err(SettingsPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn settings_status_bar_defaults_round_trip_and_validation() -> TestResult {
    let defaults = AppSettings::default().status_bar;
    assert!(defaults.visible);
    assert!(defaults.show_context_window);
    assert!(defaults.show_5h_quota);
    assert!(defaults.show_7d_quota);
    assert!(defaults.show_pace);
    assert!(defaults.show_subagents);
    assert!(defaults.show_system_summary);
    assert!(defaults.needs_usage_cache());

    let legacy_without_status_bar = r#"{"version": 1, "theme_preset": "midnight"}"#;
    assert_eq!(
        parse_app_settings(legacy_without_status_bar)?.status_bar,
        defaults
    );

    let null_status_bar = r#"{"version": 1, "status_bar": null}"#;
    assert_eq!(parse_app_settings(null_status_bar)?.status_bar, defaults);

    let partial_status_bar =
        r#"{"version": 1, "status_bar": {"show_pace": false, "show_subagents": null}}"#;
    let parsed_partial = parse_app_settings(partial_status_bar)?.status_bar;
    assert!(parsed_partial.visible);
    assert!(parsed_partial.show_context_window);
    assert!(parsed_partial.show_5h_quota);
    assert!(parsed_partial.show_7d_quota);
    assert!(!parsed_partial.show_pace);
    assert!(parsed_partial.show_subagents);
    assert!(parsed_partial.show_folder);
    assert!(parsed_partial.show_audit_button);
    assert!(parsed_partial.allows_audit_button());
    assert!(parsed_partial.show_system_summary);

    let audit_hidden = owo_mux_core::StatusBarSettings {
        show_audit_button: false,
        ..owo_mux_core::StatusBarSettings::default()
    };
    assert!(!audit_hidden.allows_audit_button());
    let bar_hidden = owo_mux_core::StatusBarSettings {
        visible: false,
        ..owo_mux_core::StatusBarSettings::default()
    };
    assert!(!bar_hidden.allows_audit_button());

    let custom = AppSettings {
        status_bar: owo_mux_core::StatusBarSettings {
            visible: false,
            show_context_window: true,
            show_5h_quota: false,
            show_7d_quota: false,
            show_pace: false,
            show_subagents: true,
            show_folder: false,
            show_audit_button: false,
            show_system_summary: false,
        },
        ..AppSettings::default()
    };
    assert!(!custom.status_bar.needs_usage_cache());
    let serialized = serialize_app_settings(&custom);
    assert!(serialized.contains("\"status_bar\":{"));
    assert!(serialized.contains("\"visible\":false"));
    assert!(serialized.contains("\"show_folder\":false"));
    assert!(serialized.contains("\"show_audit_button\":false"));
    assert!(serialized.contains("\"show_system_summary\":false"));
    assert_eq!(parse_app_settings(&serialized)?, custom);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "status_bar": true}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "status_bar": {"visible": "yes"}}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "status_bar": {"show_5h_quota": 1}}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn settings_migrates_legacy_icon_pack_slugs_gracefully_to_owo_standard() -> TestResult {
    let retired_slug = concat!("fitness", "_", "frenzy");
    let retired_json = format!(r#"{{"version": 1, "icon_pack": "{retired_slug}"}}"#);
    assert_eq!(
        parse_app_settings(&retired_json)?.icon_pack,
        IconPackId::OwOStandard
    );

    let legacy_standard_json = r#"{"version": 1, "icon_pack": "code_buddy_standard"}"#;
    assert_eq!(
        parse_app_settings(legacy_standard_json)?.icon_pack,
        IconPackId::OwOStandard
    );

    let canonical_json = r#"{"version": 1, "icon_pack": "owo_standard"}"#;
    assert_eq!(
        parse_app_settings(canonical_json)?.icon_pack,
        IconPackId::OwOStandard
    );
    Ok(())
}

#[test]
fn settings_easter_egg_packs_unlocked_defaults_false_and_round_trips() -> TestResult {
    assert!(!AppSettings::default().easter_egg_packs_unlocked);

    let legacy_without_flag = r#"{"version": 1, "theme_preset": "midnight"}"#;
    assert!(!parse_app_settings(legacy_without_flag)?.easter_egg_packs_unlocked);

    let null_flag = r#"{"version": 1, "easter_egg_packs_unlocked": null}"#;
    assert!(!parse_app_settings(null_flag)?.easter_egg_packs_unlocked);

    let unlocked = AppSettings {
        easter_egg_packs_unlocked: true,
        ..AppSettings::default()
    };
    let serialized = serialize_app_settings(&unlocked);
    assert!(serialized.contains("\"easter_egg_packs_unlocked\":true"));
    assert_eq!(parse_app_settings(&serialized)?, unlocked);

    assert!(matches!(
        parse_app_settings(r#"{"version": 1, "easter_egg_packs_unlocked": "yes"}"#),
        Err(SettingsPersistenceError::Parse(_))
    ));
    Ok(())
}

#[test]
fn embedded_shared_themes_json_parses_all_nine_presets_with_exact_surface_brass_and_state_colors()
-> TestResult {
    let palettes = load_embedded_shared_themes()?;
    assert_eq!(palettes.len(), ThemePreset::ALL.len());

    struct ExpectedPresetSnapshot {
        preset: ThemePreset,
        spec_id: &'static str,
        bg_window: u32,
        bg_panel: u32,
        accent_primary: u32,
        status_running: u32,
        status_attention: u32,
        status_error: u32,
    }

    let expected_snapshots = [
        ExpectedPresetSnapshot {
            preset: ThemePreset::OwoBrass,
            spec_id: "owo_brass",
            bg_window: 0x101113,
            bg_panel: 0x17191D,
            accent_primary: 0xC8A86B,
            status_running: 0x56D364,
            status_attention: 0xE3B341,
            status_error: 0xFF6A5C,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::Midnight,
            spec_id: "midnight",
            bg_window: 0x0B0E14,
            bg_panel: 0x11151F,
            accent_primary: 0x3B82F6,
            status_running: 0x34D399,
            status_attention: 0xFBBF24,
            status_error: 0xF87171,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::Nord,
            spec_id: "nord",
            bg_window: 0x242933,
            bg_panel: 0x2E3440,
            accent_primary: 0x5E81AC,
            status_running: 0xA3BE8C,
            status_attention: 0xEBCB8B,
            status_error: 0xBF616A,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::Gruvbox,
            spec_id: "gruvbox",
            bg_window: 0x1D2021,
            bg_panel: 0x282828,
            accent_primary: 0xAF3A03,
            status_running: 0xB8BB26,
            status_attention: 0xFABD2F,
            status_error: 0xFB4934,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::Catppuccin,
            spec_id: "catppuccin",
            bg_window: 0x11111B,
            bg_panel: 0x181825,
            accent_primary: 0x3B5998,
            status_running: 0xA6E3A1,
            status_attention: 0xF9E2AF,
            status_error: 0xF38BA8,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::TokyoNight,
            spec_id: "tokyo_night",
            bg_window: 0x16161E,
            bg_panel: 0x1A1B26,
            accent_primary: 0x3D59A1,
            status_running: 0x9ECE6A,
            status_attention: 0xE0AF68,
            status_error: 0xF7768E,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::MonochromeDark,
            spec_id: "monochrome_dark",
            bg_window: 0x0A0A0A,
            bg_panel: 0x121212,
            accent_primary: 0x404040,
            status_running: 0xD4D4D4,
            status_attention: 0xFBBF24,
            status_error: 0xEF4444,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::SlateLight,
            spec_id: "slate_light",
            bg_window: 0xF8FAFC,
            bg_panel: 0xF1F5F9,
            accent_primary: 0x93C5FD,
            status_running: 0x059669,
            status_attention: 0xD97706,
            status_error: 0xDC2626,
        },
        ExpectedPresetSnapshot {
            preset: ThemePreset::MonochromeLight,
            spec_id: "monochrome_light",
            bg_window: 0xFAFAFA,
            bg_panel: 0xF2F2F2,
            accent_primary: 0xD4D4D4,
            status_running: 0x262626,
            status_attention: 0xD97706,
            status_error: 0xDC2626,
        },
    ];

    for (idx, expected) in expected_snapshots.into_iter().enumerate() {
        assert_eq!(ThemePreset::ALL[idx], expected.preset);
        assert_eq!(expected.preset.spec_id(), expected.spec_id);
        let from_catalog = palettes[idx];
        let from_preset = ThemeColors::from_preset(expected.preset);
        assert_eq!(from_preset, from_catalog);
        assert_eq!(from_preset.bg_window, expected.bg_window);
        assert_eq!(from_preset.bg_panel, expected.bg_panel);
        assert_eq!(from_preset.accent_primary, expected.accent_primary);
        assert_eq!(from_preset.status_running, expected.status_running);
        assert_eq!(from_preset.status_attention, expected.status_attention);
        assert_eq!(from_preset.status_error, expected.status_error);
    }

    assert_eq!(
        ThemePreset::parse("gruvbox-dark").ok(),
        Some(ThemePreset::Gruvbox)
    );
    assert_eq!(
        ThemePreset::parse("gruvbox_dark").ok(),
        Some(ThemePreset::Gruvbox)
    );

    assert!(parse_shared_themes_json("{not valid json").is_err());
    assert!(parse_shared_themes_json(r#"{"presets": []}"#).is_err());
    let bad_hex_err = parse_shared_themes_json(
        r#"{"presets": [{"id": "owo_brass", "colors": {"bg_window": "bad"}}]}"#,
    )
    .err()
    .map(|err| err.to_string())
    .unwrap_or_default();
    assert!(
        bad_hex_err.contains("bg_window"),
        "expected invalid hex error mentioning bg_window, got: {bad_hex_err}"
    );
    let missing_hash_err = parse_shared_themes_json(
        r#"{"presets": [{"id": "owo_brass", "colors": {"bg_window": "101113"}}]}"#,
    )
    .err()
    .map(|err| err.to_string())
    .unwrap_or_default();
    assert!(
        missing_hash_err.contains("bg_window"),
        "expected missing-# hex error mentioning bg_window, got: {missing_hash_err}"
    );
    Ok(())
}

#[test]
fn settings_loader_applies_owo_toml_theme_precedence_and_degrades_safely() -> TestResult {
    let dir = TempDir::new("shared-theme")?;
    let home = dir.path();
    let settings_path = default_settings_path(home);
    let config_dir = home.join(".config").join("owo");
    fs::create_dir_all(&config_dir)?;

    let owo_toml = config_dir.join("owo.toml");
    let mux_toml = config_dir.join("mux.toml");

    let (missing_all, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(missing_all.theme_preset, ThemePreset::OwoBrass);

    let saved_settings = AppSettings {
        theme_preset: ThemePreset::Catppuccin,
        ..AppSettings::default()
    };
    save_app_settings_atomic(&settings_path, &saved_settings)?;
    let (from_settings_json, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(from_settings_json.theme_preset, ThemePreset::Catppuccin);

    fs::write(&mux_toml, "[theme]\npreset = \"gruvbox\"\n")?;
    let (from_mux_toml, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(from_mux_toml.theme_preset, ThemePreset::Gruvbox);

    fs::write(
        &owo_toml,
        "schema_version = 1\n\n[theme]\npreset = \"nord\"\nfollow_system = false\n",
    )?;
    let (from_owo_toml, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(from_owo_toml.theme_preset, ThemePreset::Nord);

    let (via_home_inference, err) = load_app_settings_or_default(&settings_path);
    assert_eq!(err, None);
    assert_eq!(via_home_inference.theme_preset, ThemePreset::Nord);

    fs::write(&owo_toml, "[theme]\npreset = \"unknown_theme\"\n")?;
    let (invalid_owo_falls_back_to_mux, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(
        invalid_owo_falls_back_to_mux.theme_preset,
        ThemePreset::Gruvbox
    );

    fs::remove_file(&mux_toml)?;
    let (invalid_owo_falls_back_to_settings, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(
        invalid_owo_falls_back_to_settings.theme_preset,
        ThemePreset::Catppuccin
    );

    fs::remove_file(&settings_path)?;
    let (invalid_preset_fallback, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(invalid_preset_fallback.theme_preset, ThemePreset::OwoBrass);

    fs::write(&owo_toml, "[theme]\npreset = not_quoted\n")?;
    let (malformed_fallback, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(malformed_fallback.theme_preset, ThemePreset::OwoBrass);

    fs::remove_file(&owo_toml)?;
    let (missing_owo_fallback, err) =
        load_app_settings_or_default_with_config_dir(&settings_path, Some(&config_dir));
    assert_eq!(err, None);
    assert_eq!(missing_owo_fallback.theme_preset, ThemePreset::OwoBrass);

    Ok(())
}

#[test]
fn debug_mode_defaults_off_round_trips_and_gates_idle_timers() -> TestResult {
    let defaults = AppSettings::default();
    assert!(!defaults.debug_mode);

    let legacy_omitted = parse_app_settings(r#"{"version":1}"#)?;
    assert!(!legacy_omitted.debug_mode);

    let null_value = parse_app_settings(r#"{"version":1,"debug_mode":null}"#)?;
    assert!(!null_value.debug_mode);

    let invalid_type = parse_app_settings(r#"{"version":1,"debug_mode":"yes"}"#);
    assert!(matches!(
        invalid_type,
        Err(SettingsPersistenceError::Parse(_))
    ));

    let enabled = AppSettings {
        debug_mode: true,
        ..AppSettings::default()
    };
    let encoded = serialize_app_settings(&enabled);
    assert!(encoded.contains("\"debug_mode\":true"));
    let decoded = parse_app_settings(&encoded)?;
    assert!(decoded.debug_mode);

    let dir = TempDir::new("debug-mode")?;
    let path = dir.path().join("settings.json");
    save_app_settings_atomic(&path, &enabled)?;
    let loaded = load_app_settings(&path)?.ok_or("expected saved settings file")?;
    assert!(loaded.debug_mode);

    assert_eq!(debug_overlay_next_deadline_ms(false, 16, 1_000), None);
    assert_eq!(debug_overlay_next_deadline_ms(false, 1_000, 5_000), None);
    assert_eq!(debug_overlay_next_deadline_ms(true, 0, 1_000), None);
    assert_eq!(debug_overlay_next_deadline_ms(true, 16, 1_000), Some(1_016));
    assert_eq!(
        debug_overlay_next_deadline_ms(true, 50, u64::MAX - 10),
        Some(u64::MAX)
    );
    Ok(())
}

#[test]
fn settings_falls_back_to_legacy_owo_mux_and_migrates_with_0700_0600() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new("settings-migrate")?;
    let canonical = default_settings_path(home.path());
    let legacy = home
        .path()
        .join(owo_mux_core::LEGACY_SETTINGS_RELATIVE_PATH);

    let legacy_settings = AppSettings {
        debug_mode: true,
        confirm_close_session: false,
        ..AppSettings::default()
    };
    save_app_settings_atomic(&legacy, &legacy_settings)?;

    let loaded_legacy = load_app_settings(&canonical)?.ok_or("expected legacy fallback")?;
    assert!(loaded_legacy.debug_mode);
    assert!(!loaded_legacy.confirm_close_session);

    let updated = AppSettings {
        debug_mode: false,
        confirm_close_session: true,
        ..AppSettings::default()
    };
    save_app_settings_atomic(&canonical, &updated)?;

    let owo_dir = home.path().join("Library/Application Support/owo");
    let mux_dir = owo_dir.join("mux");
    assert_eq!(
        fs::symlink_metadata(&owo_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&mux_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&canonical)?.permissions().mode() & 0o777,
        0o600
    );

    let loaded_canonical = load_app_settings(&canonical)?.ok_or("expected canonical settings")?;
    assert!(!loaded_canonical.debug_mode);
    assert!(loaded_canonical.confirm_close_session);
    Ok(())
}
