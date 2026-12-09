use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use owo_mux_core::{
    AddonHandoffAction, AddonLifecycleAction, AddonLifecycleCommand, AppSettings, BridgesConfig,
    CockpitController, Host, HostId, MAX_SPEAK_RESPONSE_BYTES, MAX_USAGE_CACHE_FILE_BYTES,
    OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX, OWO_TOKEN_IDLE_HEX, OWO_TOKEN_WORKING_HEX,
    OwOAddonId, OwOUiSurface, PanelSlot, RightDrawerTab, RightDrawerVisibility,
    SPEAK_ACTIVE_FINGERPRINT_POLL_MS, SPEAK_ACTIVE_FULL_POLL_MS, SPEAK_BG_FULL_POLL_MS,
    SPEAK_BG_PROBE_INTERVAL_MS, SPEAK_SOCKET_IO_TIMEOUT_MS, SimSpeakBridge, SpeakBridgeError,
    SpeakBridgePort, SpeakEventKind, SpeakEventUpdate, SpeakLiveEventState, SpeakRefreshDecision,
    SpeakSnippet, SpeakSpeaker, SpeakStatus, SpeakTabMode, SpeakTranscriptDetail,
    SpeakTranscriptMode, SpeakTranscriptSegment, SpeakTranscriptSummary, UnixSpeakBridgeClient,
    UsageCacheState, check_speak_peer_euid, default_speak_socket_candidates,
    detect_layout_preset, detect_owo_control_installed_in, detect_owo_speak_installed_in,
    evaluate_speak_refresh_tick, evaluate_speak_refresh_tick_with_owod, load_usage_cache_from_env,
    pace_state_token_hex, parse_app_settings, parse_panel_slot, parse_right_drawer_tab_arg,
    parse_usage_tsv, probe_speak_store_fingerprint, resolve_addon_handoff,
    resolve_addon_lifecycle_command, resolve_owo_home_from_env, resolve_speak_tab_enabled,
    sanitize_speak_terminal_insert_text, serialize_app_settings, should_probe_speak_bridge,
    show_addons_plus_button, speak_next_deadline_ms, speak_next_deadline_ms_with_owod,
    usage_cache_candidate_paths_with_env, validate_speak_transcript_id, visible_right_drawer_tabs,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static SHORT_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Short test directory under `CARGO_TARGET_TMPDIR` keeping Unix domain socket paths well below
/// macOS's 104-byte `sun_path` limit without touching `/tmp` or hardcoding machine paths.
struct ShortSocketDir {
    path: PathBuf,
}

impl ShortSocketDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("m224");
        fs::create_dir_all(&base)?;
        let seq = SHORT_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = base.join(format!("{tag}-{pid}-{seq}"));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o700))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShortSocketDir {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn bridges_config_defaults_auto_mode_and_parses_valid_toml() -> TestResult {
    let default_cfg = BridgesConfig::default();
    assert_eq!(default_cfg.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!default_cfg.speak_transcripts_tab);
    assert!(default_cfg.usage_pill_enabled);
    assert!(!default_cfg.hide_uninstalled_addons);
    assert_eq!(default_cfg.speak_socket_path, None);
    assert_eq!(default_cfg.usage_tsv_path, None);

    let parsed = BridgesConfig::parse_toml(
        r#"
        [local]
        label = "Local"

        [ui]
        hide_uninstalled_addons = true

        [bridges]
        speak_transcripts_tab = true
        harness_usage_pill = false
        speak_socket_path = "~/Library/Application Support/owo/speak/control.sock"
        usage_tsv_path = "~/.owo/cache/usage.txt"
        "#,
    )?;
    assert_eq!(parsed.speak_tab_mode, SpeakTabMode::Always);
    assert!(parsed.speak_transcripts_tab);
    assert!(!parsed.usage_pill_enabled);
    assert!(parsed.hide_uninstalled_addons);
    assert_eq!(
        parsed.speak_socket_path.as_deref(),
        Some("~/Library/Application Support/owo/speak/control.sock")
    );
    assert_eq!(
        parsed.usage_tsv_path.as_deref(),
        Some("~/.owo/cache/usage.txt")
    );

    let legacy_false = BridgesConfig::parse_toml(
        r#"
        [bridges]
        speak_transcripts_tab = false
        "#,
    )?;
    assert_eq!(legacy_false.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!legacy_false.speak_transcripts_tab);

    let explicit_hidden = BridgesConfig::parse_toml(
        r#"
        [bridges]
        speak_tab_mode = "hidden"
        "#,
    )?;
    assert_eq!(explicit_hidden.speak_tab_mode, SpeakTabMode::Hidden);
    assert!(!explicit_hidden.speak_transcripts_tab);

    let explicit_always = BridgesConfig::parse_toml(
        r#"
        [bridges]
        speak_tab_mode = "always"
        "#,
    )?;
    assert_eq!(explicit_always.speak_tab_mode, SpeakTabMode::Always);
    assert!(explicit_always.speak_transcripts_tab);

    let explicit_wins_over_legacy = BridgesConfig::parse_toml(
        r#"
        [bridges]
        speak_transcripts_tab = true
        speak_tab_mode = "hidden"
        "#,
    )?;
    assert_eq!(
        explicit_wins_over_legacy.speak_tab_mode,
        SpeakTabMode::Hidden
    );
    assert!(!explicit_wins_over_legacy.speak_transcripts_tab);

    let alias_parsed = BridgesConfig::parse_toml(
        r#"
        [bridges]
        usage_pill_enabled = false
        "#,
    )?;
    assert!(!alias_parsed.usage_pill_enabled);
    assert_eq!(alias_parsed.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!alias_parsed.speak_transcripts_tab);
    Ok(())
}

#[test]
fn bridges_config_rejects_unknown_keys_duplicates_and_unsafe_paths() {
    assert!(BridgesConfig::parse_toml("[bridges]\nunknown_key = true\n").is_err());
    assert!(
        BridgesConfig::parse_toml(
            "[bridges]\nspeak_transcripts_tab = true\n[bridges]\nspeak_transcripts_tab = false\n"
        )
        .is_err()
    );
    assert!(BridgesConfig::parse_toml("[[bridges]]\nspeak_transcripts_tab = true\n").is_err());
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/tmp/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/TMP/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"//tmp/evil.sock\"\n").is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"/Private/Tmp/evil.sock\"\n")
            .is_err()
    );
    assert!(
        BridgesConfig::parse_toml("[bridges]\nspeak_socket_path = \"../escape.sock\"\n").is_err()
    );
    assert!(BridgesConfig::parse_toml("[bridges]\nusage_tsv_path = \"/tmp/usage.txt\"\n").is_err());
    assert!(
        BridgesConfig::parse_toml(
            "[bridges]\nharness_usage_pill = true\nusage_pill_enabled = false\n"
        )
        .is_err()
    );
    assert!(BridgesConfig::parse_toml("[bridges]\nspeak_tab_mode = \"invalid\"\n").is_err());
}

#[test]
fn app_settings_persists_hide_uninstalled_addons_and_speak_tab_mode_with_legacy_migration()
-> TestResult {
    let defaults = AppSettings::default();
    assert!(!defaults.hide_uninstalled_addons);
    assert!(!defaults.control_tile_hidden);
    assert_eq!(defaults.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!defaults.speak_transcripts_tab);

    let custom_always = AppSettings {
        hide_uninstalled_addons: true,
        control_tile_hidden: true,
        speak_tab_mode: SpeakTabMode::Always,
        speak_transcripts_tab: true,
        ..AppSettings::default()
    };
    let encoded_always = serialize_app_settings(&custom_always);
    assert!(encoded_always.contains("\"speak_tab_mode\":\"always\""));
    assert!(encoded_always.contains("\"control_tile_hidden\":true"));
    let decoded_always = parse_app_settings(&encoded_always)?;
    assert!(decoded_always.hide_uninstalled_addons);
    assert!(decoded_always.control_tile_hidden);
    assert_eq!(decoded_always.speak_tab_mode, SpeakTabMode::Always);
    assert!(decoded_always.speak_transcripts_tab);

    let custom_hidden = AppSettings {
        speak_tab_mode: SpeakTabMode::Hidden,
        ..AppSettings::default()
    };
    let encoded_hidden = serialize_app_settings(&custom_hidden);
    assert!(encoded_hidden.contains("\"speak_tab_mode\":\"hidden\""));
    assert!(encoded_hidden.contains("\"control_tile_hidden\":false"));
    let decoded_hidden = parse_app_settings(&encoded_hidden)?;
    assert_eq!(decoded_hidden.speak_tab_mode, SpeakTabMode::Hidden);
    assert!(!decoded_hidden.speak_transcripts_tab);
    assert!(!decoded_hidden.control_tile_hidden);

    let legacy_true = parse_app_settings(r#"{"version":1,"speak_transcripts_tab":true}"#)?;
    assert_eq!(legacy_true.speak_tab_mode, SpeakTabMode::Always);
    assert!(legacy_true.speak_transcripts_tab);
    assert!(!legacy_true.control_tile_hidden);

    let legacy_false = parse_app_settings(r#"{"version":1,"speak_transcripts_tab":false}"#)?;
    assert_eq!(legacy_false.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!legacy_false.speak_transcripts_tab);

    let legacy_omitted = parse_app_settings(r#"{"version":1}"#)?;
    assert!(!legacy_omitted.hide_uninstalled_addons);
    assert!(!legacy_omitted.control_tile_hidden);
    assert_eq!(legacy_omitted.speak_tab_mode, SpeakTabMode::Auto);
    assert!(!legacy_omitted.speak_transcripts_tab);

    let null_control = parse_app_settings(r#"{"version":1,"control_tile_hidden":null}"#)?;
    assert!(!null_control.control_tile_hidden);

    assert!(parse_app_settings(r#"{"version":1,"speak_tab_mode":"bogus"}"#).is_err());
    assert!(parse_app_settings(r#"{"version":1,"control_tile_hidden":"yes"}"#).is_err());
    Ok(())
}

#[test]
fn resolve_speak_tab_enabled_and_probe_guard_show_tile_in_auto_without_probing_when_uninstalled() {
    assert!(resolve_speak_tab_enabled(
        SpeakTabMode::Auto,
        SpeakTabMode::Auto,
        false
    ));
    assert!(resolve_speak_tab_enabled(
        SpeakTabMode::Auto,
        SpeakTabMode::Auto,
        true
    ));
    assert!(resolve_speak_tab_enabled(
        SpeakTabMode::Always,
        SpeakTabMode::Auto,
        false
    ));
    assert!(resolve_speak_tab_enabled(
        SpeakTabMode::Always,
        SpeakTabMode::Hidden,
        false
    ));
    assert!(!resolve_speak_tab_enabled(
        SpeakTabMode::Hidden,
        SpeakTabMode::Always,
        true
    ));
    assert!(resolve_speak_tab_enabled(
        SpeakTabMode::Auto,
        SpeakTabMode::Always,
        false
    ));
    assert!(!resolve_speak_tab_enabled(
        SpeakTabMode::Auto,
        SpeakTabMode::Hidden,
        true
    ));

    assert!(!should_probe_speak_bridge(false, false));
    assert!(!should_probe_speak_bridge(false, true));
    assert!(!should_probe_speak_bridge(true, false));
    assert!(should_probe_speak_bridge(true, true));
}

#[test]
fn resolve_addon_lifecycle_command_builds_strict_static_argv_for_owo_cli_and_brew() {
    for addon in [OwOAddonId::Speak, OwOAddonId::Hardware, OwOAddonId::Harness] {
        let cli_install =
            resolve_addon_lifecycle_command(addon, AddonLifecycleAction::Install, true);
        assert_eq!(cli_install.program, "owo");
        assert_eq!(cli_install.args, ["install", addon.slug()]);

        let cli_uninstall =
            resolve_addon_lifecycle_command(addon, AddonLifecycleAction::Uninstall, true);
        assert_eq!(cli_uninstall.program, "owo");
        assert_eq!(cli_uninstall.args, ["uninstall", addon.slug()]);
    }
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Control, AddonLifecycleAction::Install, true),
        AddonLifecycleCommand {
            program: "brew",
            args: &["install", "OwO-Workshop/tap/owo"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Control, AddonLifecycleAction::Uninstall, true),
        AddonLifecycleCommand {
            program: "brew",
            args: &["uninstall", "OwO-Workshop/tap/owo"],
        }
    );

    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Speak, AddonLifecycleAction::Install, false),
        AddonLifecycleCommand {
            program: "brew",
            args: &["install", "--cask", "owo-workshop/tap/owo-speak"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Speak, AddonLifecycleAction::Uninstall, false),
        AddonLifecycleCommand {
            program: "brew",
            args: &["uninstall", "--cask", "owo-workshop/tap/owo-speak"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Control, AddonLifecycleAction::Install, false),
        AddonLifecycleCommand {
            program: "brew",
            args: &["install", "OwO-Workshop/tap/owo"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(
            OwOAddonId::Control,
            AddonLifecycleAction::Uninstall,
            false
        ),
        AddonLifecycleCommand {
            program: "brew",
            args: &["uninstall", "OwO-Workshop/tap/owo"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Hardware, AddonLifecycleAction::Install, false),
        AddonLifecycleCommand {
            program: "brew",
            args: &["install", "--cask", "OwO-Workshop/tap/owo-macros"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(
            OwOAddonId::Hardware,
            AddonLifecycleAction::Uninstall,
            false
        ),
        AddonLifecycleCommand {
            program: "brew",
            args: &["uninstall", "--cask", "OwO-Workshop/tap/owo-macros"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(OwOAddonId::Harness, AddonLifecycleAction::Install, false),
        AddonLifecycleCommand {
            program: "brew",
            args: &["install", "owo-workshop/tap/owo-harness"],
        }
    );
    assert_eq!(
        resolve_addon_lifecycle_command(
            OwOAddonId::Harness,
            AddonLifecycleAction::Uninstall,
            false
        ),
        AddonLifecycleCommand {
            program: "brew",
            args: &["uninstall", "owo-workshop/tap/owo-harness"],
        }
    );

    assert_eq!(AddonLifecycleAction::Install.busy_label(), "Installing…");
    assert_eq!(
        AddonLifecycleAction::Uninstall.busy_label(),
        "Uninstalling…"
    );
    assert_eq!(AddonLifecycleAction::Install.completed_verb(), "Installed");
    assert_eq!(
        AddonLifecycleAction::Uninstall.completed_verb(),
        "Uninstalled"
    );
}

#[test]
fn detect_owo_control_installed_checks_only_trusted_owo_cli_binaries() -> TestResult {
    let dir = ShortSocketDir::new("ctrl")?;
    let home = dir.path().join("home");
    let brew_bin = dir.path().join("homebrew/bin/owo");
    fs::create_dir_all(&home)?;

    assert!(!detect_owo_control_installed_in(
        Some(&home),
        Some(&brew_bin)
    ));

    let local_bin = home.join(".local/bin/owo");
    fs::create_dir_all(
        local_bin
            .parent()
            .ok_or("missing parent for local bin path")?,
    )?;
    fs::write(&local_bin, b"#!/bin/sh\n")?;
    fs::set_permissions(&local_bin, Permissions::from_mode(0o644))?;
    assert!(!detect_owo_control_installed_in(
        Some(&home),
        Some(&brew_bin)
    ));

    fs::set_permissions(&local_bin, Permissions::from_mode(0o755))?;
    assert!(detect_owo_control_installed_in(
        Some(&home),
        Some(&brew_bin)
    ));
    fs::remove_file(&local_bin)?;

    let cargo_bin = home.join(".cargo/bin/owo");
    fs::create_dir_all(
        cargo_bin
            .parent()
            .ok_or("missing parent for cargo bin path")?,
    )?;
    fs::write(&cargo_bin, b"#!/bin/sh\n")?;
    fs::set_permissions(&cargo_bin, Permissions::from_mode(0o755))?;
    assert!(detect_owo_control_installed_in(
        Some(&home),
        Some(&brew_bin)
    ));
    fs::remove_file(&cargo_bin)?;

    fs::create_dir_all(
        brew_bin
            .parent()
            .ok_or("missing parent for brew bin path")?,
    )?;
    fs::write(&brew_bin, b"#!/bin/sh\n")?;
    fs::set_permissions(&brew_bin, Permissions::from_mode(0o755))?;
    assert!(detect_owo_control_installed_in(
        Some(&home),
        Some(&brew_bin)
    ));
    Ok(())
}

#[test]
fn detect_owo_speak_installed_checks_sockets_configs_and_portable_bundles_passively() -> TestResult
{
    let dir = ShortSocketDir::new("det")?;
    let sys_apps = dir.path().join("Applications");
    let home = dir.path().join("home");
    let exe_dir = dir.path().join("portable/OwO Mux.app/Contents/MacOS");
    fs::create_dir_all(&sys_apps)?;
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&exe_dir)?;
    let fake_exe = exe_dir.join("owo-mux");
    fs::write(&fake_exe, b"bin")?;

    assert!(!detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));

    let decoy_target = dir.path().join("decoy.sock");
    fs::write(&decoy_target, b"decoy")?;
    let compat_dir = home.join("Library/Application Support/owo-speak");
    let sym_sock = dir.path().join("sym-override.sock");
    symlink(&decoy_target, &sym_sock)?;
    assert!(!detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        sym_sock.to_str(),
    ));

    let override_sock = dir.path().join("ovr.sock");
    let _ovr_listener = UnixListener::bind(&override_sock)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        override_sock.to_str(),
    ));
    fs::remove_file(&override_sock)?;

    fs::create_dir_all(&compat_dir)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    fs::remove_dir_all(&compat_dir)?;

    let canonical_dir = home.join("Library/Application Support/owo/speak");
    fs::create_dir_all(&canonical_dir)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    fs::remove_dir_all(&canonical_dir)?;

    let config_file = home.join(".config/owo/speak.toml");
    if let Some(parent) = config_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&config_file, "mux_control_socket_enabled = true\n")?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    fs::remove_file(&config_file)?;

    let portable_speak = dir.path().join("portable/OwO Speak.app");
    fs::create_dir_all(&portable_speak)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    fs::remove_dir_all(&portable_speak)?;

    let user_apps_speak = home.join("Applications/OwO Speak.app");
    fs::create_dir_all(&user_apps_speak)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    fs::remove_dir_all(&user_apps_speak)?;

    let sys_apps_speak = sys_apps.join("OwO Speak.app");
    fs::create_dir_all(&sys_apps_speak)?;
    assert!(detect_owo_speak_installed_in(
        Some(&sys_apps),
        Some(&home),
        Some(&fake_exe),
        None,
    ));
    Ok(())
}

#[test]
fn right_drawer_dictation_label_and_cli_aliases_preserve_wire_slug() -> TestResult {
    assert_eq!(RightDrawerTab::Transcripts.label(), "Dictation");
    assert_eq!(PanelSlot::Transcripts.as_str(), "transcripts");
    assert_eq!(
        parse_right_drawer_tab_arg("navigate_ui", "dictation")?,
        RightDrawerTab::Transcripts
    );
    assert_eq!(
        parse_right_drawer_tab_arg("navigate_ui", "transcripts")?,
        RightDrawerTab::Transcripts
    );
    assert_eq!(
        parse_panel_slot("toggle_panel", "dictation")?,
        PanelSlot::Transcripts
    );
    assert_eq!(
        parse_panel_slot("toggle_panel", "transcripts")?,
        PanelSlot::Transcripts
    );
    assert_eq!(
        sanitize_speak_terminal_insert_text("line one\r\nline two\x07\tthree\n"),
        "line one line two three"
    );
    Ok(())
}

#[test]
fn addon_id_enum_generates_strict_urls_brew_commands_and_rejects_injection() -> TestResult {
    assert_eq!(OwOAddonId::parse("speak")?, OwOAddonId::Speak);
    assert_eq!(OwOAddonId::parse("control")?, OwOAddonId::Control);
    assert_eq!(OwOAddonId::parse("hardware")?, OwOAddonId::Hardware);
    assert_eq!(OwOAddonId::parse("harness")?, OwOAddonId::Harness);

    for bad in [
        "",
        "unknown",
        "speak; rm -rf /",
        "speak$(whoami)",
        "speak&foo=bar",
        "../speak",
        "speak\n",
        "speak`id`",
    ] {
        assert!(OwOAddonId::parse(bad).is_err(), "must reject `{bad}`");
    }

    assert_eq!(OwOAddonId::Control.macos_app_bundle_name(), None);
    assert_eq!(
        OwOAddonId::Hardware.macos_app_bundle_name(),
        Some("OwO Macros.app")
    );
    assert_eq!(
        OwOAddonId::Control.brew_install_command(),
        "brew install OwO-Workshop/tap/owo"
    );
    assert_eq!(
        OwOAddonId::Hardware.brew_install_command(),
        "brew install --cask OwO-Workshop/tap/owo-macros"
    );

    for addon in OwOAddonId::ALL {
        let url = addon.owo_ui_install_url();
        assert!(url.starts_with("owo-ui://"));
        let brew = addon.brew_install_command();
        assert!(brew.starts_with("brew install "));
        assert!(!brew.contains('\n'));
        assert!(!brew.contains('\r'));
        assert!(!addon.trust_badge().is_empty());
        assert!(!addon.airgap_instructions().is_empty());
    }

    assert_eq!(
        resolve_addon_handoff(OwOAddonId::Speak, true),
        AddonHandoffAction::OpenOwOUiWebView {
            surface: OwOUiSurface::Install,
            url: "owo-ui://install/#/speak",
        }
    );
    assert_eq!(
        resolve_addon_handoff(OwOAddonId::Control, true),
        AddonHandoffAction::OpenOwOUiWebView {
            surface: OwOUiSurface::Config,
            url: "owo-ui://config/",
        }
    );
    assert_eq!(
        resolve_addon_handoff(OwOAddonId::Speak, false),
        AddonHandoffAction::LocalInstallSheet {
            addon: OwOAddonId::Speak,
            brew_command: OwOAddonId::Speak.brew_install_command(),
            airgap_instructions: OwOAddonId::Speak.airgap_instructions(),
        }
    );
    Ok(())
}

#[test]
fn right_drawer_tab_visibility_and_controller_three_tab_mutual_exclusion() -> TestResult {
    let default_vis = RightDrawerVisibility {
        speak_transcripts_enabled: false,
        hide_uninstalled_addons: false,
    };
    assert_eq!(
        visible_right_drawer_tabs(default_vis),
        &[RightDrawerTab::Tickets, RightDrawerTab::Artifact]
    );
    assert!(show_addons_plus_button(default_vis));

    let enabled_vis = RightDrawerVisibility {
        speak_transcripts_enabled: true,
        hide_uninstalled_addons: false,
    };
    assert_eq!(
        visible_right_drawer_tabs(enabled_vis),
        &[
            RightDrawerTab::Tickets,
            RightDrawerTab::Artifact,
            RightDrawerTab::Transcripts,
        ]
    );

    let purist_vis = RightDrawerVisibility {
        speak_transcripts_enabled: false,
        hide_uninstalled_addons: true,
    };
    assert_eq!(
        visible_right_drawer_tabs(purist_vis),
        &[RightDrawerTab::Tickets, RightDrawerTab::Artifact]
    );
    assert!(!show_addons_plus_button(purist_vis));

    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    assert!(!controller.is_panel_visible(PanelSlot::Transcripts));
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Tickets)
    );

    controller.select_right_drawer_tab(RightDrawerTab::Transcripts)?;
    assert_eq!(
        controller.active_right_drawer_tab(),
        Some(RightDrawerTab::Transcripts)
    );
    assert_eq!(detect_layout_preset(&controller), None);
    assert!(controller.is_panel_visible(PanelSlot::Transcripts));
    assert!(!controller.is_panel_visible(PanelSlot::Tickets));
    assert!(!controller.is_panel_visible(PanelSlot::Artifact));

    assert_eq!(controller.toggle_right_drawer()?, None);
    assert!(!controller.is_panel_visible(PanelSlot::Transcripts));
    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Transcripts)
    );

    assert_eq!(controller.toggle_right_drawer()?, None);
    controller.reset_last_right_drawer_tab_if_transcripts();
    assert_eq!(
        controller.toggle_right_drawer()?,
        Some(RightDrawerTab::Tickets)
    );
    Ok(())
}

#[test]
fn speak_transcript_id_validation_and_default_socket_candidates() -> TestResult {
    validate_speak_transcript_id("meeting-2026-12-03_01.rec")?;
    for bad in [
        "",
        ".hidden",
        "a..b",
        "../etc/passwd",
        "foo/bar",
        "foo\nbar",
        "index",
        "INDEX.ENC",
        &"a".repeat(129),
    ] {
        assert!(
            validate_speak_transcript_id(bad).is_err(),
            "must reject `{bad}`"
        );
    }

    let candidates = default_speak_socket_candidates(Path::new("/opt/owo-test-home"));
    assert_eq!(
        candidates[0],
        Path::new("/opt/owo-test-home/Library/Application Support/owo/speak/control.sock")
    );
    assert_eq!(
        candidates[1],
        Path::new("/opt/owo-test-home/Library/Application Support/owo-speak/control.sock")
    );
    const {
        assert!(SPEAK_SOCKET_IO_TIMEOUT_MS <= 500);
        assert!(MAX_SPEAK_RESPONSE_BYTES == 1024 * 1024);
    }

    check_speak_peer_euid(501, 501)?;
    assert!(matches!(
        check_speak_peer_euid(502, 501),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));
    Ok(())
}

#[test]
fn unix_speak_client_enforces_lstat_0600_getpeereid_bounds_and_round_trips_mock_server()
-> TestResult {
    let dir = ShortSocketDir::new("spk")?;

    let missing_client = UnixSpeakBridgeClient::new(vec![dir.path().join("missing.sock")]);
    assert!(matches!(
        missing_client.fetch_status(),
        Err(SpeakBridgeError::Unavailable(_))
    ));

    let tmp_client = UnixSpeakBridgeClient::new(vec![PathBuf::from("/tmp/owo-speak-bad.sock")]);
    assert!(matches!(
        tmp_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let regular = dir.path().join("reg.sock");
    fs::write(&regular, b"not-a-socket")?;
    let reg_client = UnixSpeakBridgeClient::new(vec![regular]);
    assert!(matches!(
        reg_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let target = dir.path().join("target.sock");
    fs::write(&target, b"decoy")?;
    let link = dir.path().join("sym.sock");
    symlink(&target, &link)?;
    let sym_client = UnixSpeakBridgeClient::new(vec![link]);
    assert!(matches!(
        sym_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let bad_mode_sock = dir.path().join("badm.sock");
    let _bad_listener = UnixListener::bind(&bad_mode_sock)?;
    fs::set_permissions(&bad_mode_sock, Permissions::from_mode(0o644))?;
    let bad_mode_client = UnixSpeakBridgeClient::new(vec![bad_mode_sock]);
    assert!(matches!(
        bad_mode_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let bad_parent = dir.path().join("wdir");
    fs::create_dir(&bad_parent)?;
    let bad_parent_sock = bad_parent.join("c.sock");
    let _bp_listener = UnixListener::bind(&bad_parent_sock)?;
    fs::set_permissions(&bad_parent_sock, Permissions::from_mode(0o600))?;
    fs::set_permissions(&bad_parent, Permissions::from_mode(0o720))?;
    let bp_client = UnixSpeakBridgeClient::new(vec![bad_parent_sock]);
    assert!(matches!(
        bp_client.fetch_status(),
        Err(SpeakBridgeError::SecurityViolation(_))
    ));

    let stale_sock = dir.path().join("stale.sock");
    {
        let _stale_listener = UnixListener::bind(&stale_sock)?;
        fs::set_permissions(&stale_sock, Permissions::from_mode(0o600))?;
    }
    let stale_client = UnixSpeakBridgeClient::new(vec![stale_sock]);
    assert!(matches!(
        stale_client.fetch_status(),
        Err(SpeakBridgeError::Unavailable(_))
    ));

    let live_sock = dir.path().join("live.sock");
    let listener = UnixListener::bind(&live_sock)?;
    fs::set_permissions(&live_sock, Permissions::from_mode(0o600))?;

    let server_thread = thread::spawn(move || {
        for expected in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = Vec::new();
            let _ = stream.read_to_end(&mut req_buf);
            let req_text = String::from_utf8_lossy(&req_buf);
            let response: Vec<u8> = if expected == 4 {
                vec![b'x'; MAX_SPEAK_RESPONSE_BYTES + 64]
            } else if req_text.contains("\"status\"") {
                br#"{"ok":true,"data":{"version":"0.1.0","protocol_version":1,"standalone":true,"transcript_count":2,"encrypted":true,"latest_updated_at_unix_ms":4200}}
"#.to_vec()
            } else if req_text.contains("\"list_transcripts\"") {
                br#"{"ok":true,"data":{"total":2,"offset":0,"limit":50,"transcripts":[{"id":"mtg-01","mode":"meeting","created_at_unix_ms":1000,"updated_at_unix_ms":2000,"title":"Standup","preview":"Ship MUX-07 preview\u0007","app_bundle_id":"us.zoom.xos","app_name":"Zoom","segment_count":2,"duration_ms":3500},{"id":"dict-02","mode":"dictation","created_at_unix_ms":2500,"updated_at_unix_ms":2600,"title":null,"app_name":null,"segment_count":1,"duration_ms":1500}]}}
"#.to_vec()
            } else if req_text.contains("\"list_snippets\"") {
                br#"{"ok":true,"data":{"snippets":[{"trigger":"ship-it\u0007","payload":"cargo test --workspace\u0007\n"},{"trigger":"   ","payload":"ignored"}]}}
"#.to_vec()
            } else if req_text.contains("\"get_transcript\"") {
                br#"{"ok":true,"data":{"record":{"record_id":"mtg-01","mode":"meeting","created_at_unix_ms":1000,"host_time_ns":1000,"segments":[{"speaker":"me","start_ms":500,"end_ms":1500,"host_time_ns":500,"text":"Ship MUX-07."},{"speaker":"others","start_ms":2000,"end_ms":3500,"host_time_ns":2000,"text":"Sounds good."}]},"updated_at_unix_ms":2000,"title":"Standup","app_context":null,"clean_text":"Ship MUX-07. Sounds good.","markdown":"[00:00.5] Me: Ship MUX-07.\n[00:02.0] Others: Sounds good.\n"}}
"#.to_vec()
            } else {
                br#"{"ok":false,"error":{"code":"unknown","message":"bad op"}}
"#
                .to_vec()
            };
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });

    let client = UnixSpeakBridgeClient::new(vec![live_sock]);
    let status = client.fetch_status()?;
    assert_eq!(
        status,
        SpeakStatus {
            version: "0.1.0".into(),
            protocol_version: 1,
            standalone: true,
            transcript_count: 2,
            encrypted: true,
            latest_updated_at_unix_ms: Some(4200),
        }
    );

    let list = client.list_transcripts(0, 50)?;
    assert_eq!(list.total, 2);
    assert_eq!(list.transcripts.len(), 2);
    assert_eq!(list.transcripts[0].id, "mtg-01");
    assert_eq!(list.transcripts[0].mode, SpeakTranscriptMode::Meeting);
    assert_eq!(list.transcripts[0].title.as_deref(), Some("Standup"));
    assert_eq!(
        list.transcripts[0].preview.as_deref(),
        Some("Ship MUX-07 preview")
    );
    let summary_debug = format!("{:?}", list.transcripts[0]);
    assert!(!summary_debug.contains("Ship MUX-07 preview"));
    assert!(summary_debug.contains("[REDACTED]"));
    assert_eq!(list.transcripts[1].preview, None);

    let snippets = client.list_snippets()?;
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].trigger, "ship-it");
    assert_eq!(snippets[0].payload, "cargo test --workspace\n");
    let snippet_debug = format!("{:?}", snippets[0]);
    assert!(snippet_debug.contains("ship-it"));
    assert!(!snippet_debug.contains("cargo test --workspace"));
    assert!(snippet_debug.contains("[REDACTED]"));

    let detail = client.get_transcript("mtg-01")?;
    assert_eq!(detail.id, "mtg-01");
    assert_eq!(detail.segments.len(), 2);
    assert_eq!(detail.segments[0].speaker, SpeakSpeaker::Me);
    assert_eq!(detail.segments[1].speaker, SpeakSpeaker::Others);
    assert!(detail.markdown.contains("Ship MUX-07."));
    let debug_repr = format!("{detail:?}");
    assert!(!debug_repr.contains("Ship MUX-07."));
    assert!(!debug_repr.contains("Standup"));
    assert!(debug_repr.contains("[REDACTED]"));

    let oversized = client.fetch_status();
    assert!(matches!(oversized, Err(SpeakBridgeError::ResponseTooLarge)));

    let _ = server_thread.join();
    Ok(())
}

#[test]
fn sim_speak_bridge_supports_deterministic_offline_queries() -> TestResult {
    let summary = SpeakTranscriptSummary {
        id: "rec-sim-1".into(),
        mode: SpeakTranscriptMode::Meeting,
        created_at_unix_ms: 1000,
        updated_at_unix_ms: 2000,
        title: Some("Design Review".into()),
        preview: Some("Zero network core.".into()),
        app_name: Some("Meet".into()),
        segment_count: 1,
        duration_ms: 1200,
    };
    let detail = SpeakTranscriptDetail {
        id: "rec-sim-1".into(),
        mode: SpeakTranscriptMode::Meeting,
        title: Some("Design Review".into()),
        updated_at_unix_ms: 2000,
        segments: vec![SpeakTranscriptSegment {
            speaker: SpeakSpeaker::Me,
            start_ms: 0,
            end_ms: 1200,
            text: "Zero network core.".into(),
        }],
        clean_text: "Zero network core.".into(),
        markdown: "[00:00.0] Me: Zero network core.\n".into(),
    };
    let snippet = SpeakSnippet {
        trigger: "check-all".into(),
        payload: "cargo test --workspace".into(),
    };
    let sim = SimSpeakBridge::with_data(vec![(summary, detail)], vec![snippet.clone()]);
    assert_eq!(sim.fetch_status()?.transcript_count, 1);
    assert_eq!(sim.fetch_status()?.latest_updated_at_unix_ms, Some(2000));
    assert_eq!(sim.list_transcripts(0, 10)?.transcripts[0].id, "rec-sim-1");
    assert_eq!(
        sim.get_transcript("rec-sim-1")?.clean_text,
        "Zero network core."
    );
    assert_eq!(sim.list_snippets()?, vec![snippet]);
    Ok(())
}

#[test]
fn speak_store_fingerprint_detects_index_snippets_and_socket_updates_without_reads() -> TestResult {
    let dir = ShortSocketDir::new("fp")?;
    let home = dir.path().join("home");
    fs::create_dir_all(&home)?;

    let initial = probe_speak_store_fingerprint(Some(&home), None);
    assert!(!initial.socket.exists);
    assert!(!initial.canonical_index.exists);
    assert!(!initial.compat_index.exists);
    assert!(!initial.snippets_config.exists);

    let compat_index = home.join("Library/Application Support/owo-speak/transcripts/index.enc");
    if let Some(parent) = compat_index.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&compat_index, b"ciphertext-v1")?;
    let after_index = probe_speak_store_fingerprint(Some(&home), None);
    assert_ne!(after_index, initial);
    assert!(after_index.compat_index.exists);

    let tmp_replace = home.join("Library/Application Support/owo-speak/transcripts/index.enc.new");
    fs::write(&tmp_replace, b"ciphertext-v2-longer")?;
    fs::rename(&tmp_replace, &compat_index)?;
    let after_replace = probe_speak_store_fingerprint(Some(&home), None);
    assert_ne!(after_replace, after_index);

    let snippets_file = home.join(".config/owo/speak/snippets.toml");
    if let Some(parent) = snippets_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&snippets_file, b"[[snippets]]\n")?;
    let after_snippets = probe_speak_store_fingerprint(Some(&home), None);
    assert_ne!(after_snippets, after_replace);
    assert!(after_snippets.snippets_config.exists);

    let sock_path = dir.path().join("fp.sock");
    let _listener = UnixListener::bind(&sock_path)?;
    let with_sock = probe_speak_store_fingerprint(Some(&home), sock_path.to_str());
    assert_ne!(with_sock, after_snippets);
    assert!(with_sock.socket.exists);

    let sym_sock = dir.path().join("sym.sock");
    symlink(&sock_path, &sym_sock)?;
    let with_sym = probe_speak_store_fingerprint(Some(&home), sym_sock.to_str());
    assert!(!with_sym.socket.exists);
    Ok(())
}

#[test]
fn speak_refresh_cadence_schedule_respects_active_background_and_in_flight_bounds() {
    assert_eq!(
        evaluate_speak_refresh_tick(true, false, false, None, None, 10_000),
        SpeakRefreshDecision::None
    );
    assert_eq!(
        evaluate_speak_refresh_tick(true, true, true, Some(0), Some(0), 10_000),
        SpeakRefreshDecision::None
    );
    assert_eq!(
        evaluate_speak_refresh_tick(true, true, false, Some(1_000), Some(1_000), 2_000),
        SpeakRefreshDecision::None
    );
    assert_eq!(
        evaluate_speak_refresh_tick(
            true,
            true,
            false,
            Some(1_000),
            Some(1_000),
            1_000 + SPEAK_ACTIVE_FINGERPRINT_POLL_MS
        ),
        SpeakRefreshDecision::CheckFingerprint
    );
    assert_eq!(
        evaluate_speak_refresh_tick(
            true,
            true,
            false,
            Some(3_500),
            Some(1_000),
            1_000 + SPEAK_ACTIVE_FULL_POLL_MS
        ),
        SpeakRefreshDecision::FullRefresh
    );
    assert_eq!(
        evaluate_speak_refresh_tick(
            false,
            true,
            false,
            Some(1_000),
            Some(1_000),
            1_000 + SPEAK_BG_PROBE_INTERVAL_MS
        ),
        SpeakRefreshDecision::CheckFingerprint
    );
    assert_eq!(
        evaluate_speak_refresh_tick(
            false,
            true,
            false,
            Some(9_500),
            Some(1_000),
            1_000 + SPEAK_BG_FULL_POLL_MS
        ),
        SpeakRefreshDecision::FullRefresh
    );
    assert_eq!(
        speak_next_deadline_ms(
            true,
            true,
            false,
            Some(1_000),
            Some(1_000),
            Some(1_000),
            1_500
        ),
        Some(1_000 + SPEAK_ACTIVE_FINGERPRINT_POLL_MS)
    );
    assert_eq!(
        speak_next_deadline_ms(false, false, false, None, None, Some(1_000), 1_500),
        Some(1_000 + SPEAK_BG_PROBE_INTERVAL_MS)
    );
}

#[test]
fn speak_owod_event_driven_mode_suppresses_polling_and_falls_back_when_stopped() {
    let mut live = SpeakLiveEventState::default();
    assert!(!live.owod_subscribed);

    // 1. Subscribing schedules a one-shot resync, then suppresses timer polls (0 wakeups).
    live.set_owod_subscribed(true);
    assert!(live.take_pending_refresh());
    assert_eq!(
        evaluate_speak_refresh_tick_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(0),
            Some(0),
            60_000,
        ),
        SpeakRefreshDecision::None
    );
    assert_eq!(
        speak_next_deadline_ms_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(0),
            Some(0),
            Some(0),
            60_000,
        ),
        None
    );
    // Passive install probe still runs when tab is disabled.
    assert_eq!(
        speak_next_deadline_ms_with_owod(
            live.owod_subscribed,
            false,
            false,
            false,
            false,
            None,
            None,
            Some(1_000),
            1_500,
        ),
        Some(1_000 + SPEAK_BG_PROBE_INTERVAL_MS)
    );

    // 2. Inbound speak.* event.emit updates metadata state and schedules immediate refresh.
    live.apply_event(SpeakEventUpdate {
        kind: SpeakEventKind::DictationCommitted,
        dictating: Some(false),
        meeting_active: None,
        record_id: Some("rec_20261208_01".into()),
        needs_refresh: true,
    });
    assert_eq!(live.events_received, 1);
    assert_eq!(live.last_record_id.as_deref(), Some("rec_20261208_01"));
    assert_eq!(
        evaluate_speak_refresh_tick_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(60_000),
            Some(60_000),
            60_010,
        ),
        SpeakRefreshDecision::FullRefresh
    );
    assert_eq!(
        speak_next_deadline_ms_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(60_000),
            Some(60_000),
            Some(60_000),
            60_010,
        ),
        Some(60_010)
    );
    assert!(live.take_pending_refresh());
    assert!(!live.pending_refresh);

    // 3. When owod disconnects/stops, Pillar 1 fallback resumes bridges.rs timer polling.
    live.set_owod_subscribed(false);
    assert_eq!(
        evaluate_speak_refresh_tick_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(1_000),
            Some(1_000),
            1_000 + SPEAK_ACTIVE_FINGERPRINT_POLL_MS,
        ),
        SpeakRefreshDecision::CheckFingerprint
    );
    assert_eq!(
        speak_next_deadline_ms_with_owod(
            live.owod_subscribed,
            live.pending_refresh,
            true,
            true,
            false,
            Some(1_000),
            Some(1_000),
            Some(1_000),
            1_500,
        ),
        Some(1_000 + SPEAK_ACTIVE_FINGERPRINT_POLL_MS)
    );
}

#[test]
fn owo_home_four_step_resolver_and_hardened_usage_tsv_reader() -> TestResult {
    let dir = ShortSocketDir::new("use")?;
    let fake_home = dir.path().join("home");
    fs::create_dir_all(&fake_home)?;

    assert_eq!(
        resolve_owo_home_from_env(None, &fake_home),
        fake_home.join(".owo")
    );

    let legacy_context = fake_home.join("context");
    fs::create_dir_all(legacy_context.join("cache"))?;
    assert_eq!(resolve_owo_home_from_env(None, &fake_home), legacy_context);

    let canonical_owo = fake_home.join(".owo");
    fs::create_dir_all(canonical_owo.join("cache"))?;
    assert_eq!(resolve_owo_home_from_env(None, &fake_home), canonical_owo);

    let explicit_owo = dir.path().join("custom-owo");
    assert_eq!(
        resolve_owo_home_from_env(Some(&format!("{}/", explicit_owo.display())), &fake_home),
        explicit_owo
    );
    assert_eq!(
        resolve_owo_home_from_env(Some("../relative"), &fake_home),
        canonical_owo
    );

    let explicit_file = dir.path().join("explicit-usage.txt");
    assert_eq!(
        usage_cache_candidate_paths_with_env(None, &fake_home, Some(&explicit_file)),
        vec![explicit_file]
    );

    let candidates = usage_cache_candidate_paths_with_env(
        Some(explicit_owo.to_str().unwrap_or("")),
        &fake_home,
        None,
    );
    assert_eq!(candidates[0], explicit_owo.join("cache/usage.txt"));
    assert_eq!(candidates[1], fake_home.join(".owo/cache/usage.txt"));
    assert_eq!(candidates[2], fake_home.join("context/cache/usage.txt"));

    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Missing
    );

    let owo_usage = canonical_owo.join("cache/usage.txt");
    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, "1000\t12\t3h\t10\t5d\t4\n")?;
    symlink(&decoy, &owo_usage)?;
    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Unreadable
    );
    fs::remove_file(&owo_usage)?;

    let oversized = "1".repeat(MAX_USAGE_CACHE_FILE_BYTES + 32);
    fs::write(&owo_usage, oversized)?;
    assert_eq!(
        load_usage_cache_from_env(None, &fake_home, None),
        UsageCacheState::Unreadable
    );

    fs::write(&owo_usage, "5000\t32\t3h36m\x1b[31m\t5\t6d8h\x07\t4\n")?;
    let loaded = load_usage_cache_from_env(None, &fake_home, None);
    let UsageCacheState::Available(metrics) = loaded else {
        return Err(format!("expected Available usage metrics, got {loaded:?}").into());
    };
    assert_eq!(metrics.five_hour_reset, "3h36m[31m");
    assert_eq!(metrics.seven_day_reset, "6d8h");
    assert_eq!(metrics.pace_percent, 4);

    let sanitized =
        parse_usage_tsv("5000\t32\t3h\x00m\t5\t6d\x1bh\t-8\n").ok_or("expected sanitized parse")?;
    assert!(!sanitized.five_hour_reset.chars().any(char::is_control));
    assert!(!sanitized.seven_day_reset.chars().any(char::is_control));

    assert_eq!(pace_state_token_hex(4, false), OWO_TOKEN_HAPPY_HEX);
    assert_eq!(pace_state_token_hex(-8, false), OWO_TOKEN_WORKING_HEX);
    assert_eq!(pace_state_token_hex(-18, false), OWO_TOKEN_ALERT_HEX);
    assert_eq!(pace_state_token_hex(4, true), OWO_TOKEN_IDLE_HEX);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn speak_bridge_peer_auth_enforces_local_peertoken_and_team_signing_policy() -> TestResult {
    use owo_mux_core::{
        AUDIT_TOKEN_EUID_INDEX, AUDIT_TOKEN_PID_INDEX, PeerCodeSigningIdentity,
        validate_audit_token_fields, validate_peer_code_signing, verify_peer_credentials,
    };
    use std::os::unix::net::UnixStream;

    let (stream_a, _stream_b) = UnixStream::pair()?;
    let creds = verify_peer_credentials(&stream_a)?;
    assert_eq!(creds.audit_token[AUDIT_TOKEN_EUID_INDEX], creds.uid);
    assert_eq!(creds.audit_token[AUDIT_TOKEN_PID_INDEX], std::process::id());
    assert!(creds.code_signing.is_valid);

    assert!(
        validate_audit_token_fields(&creds.audit_token, creds.uid, Some(std::process::id() + 1))
            .is_err()
    );

    let signed_mux = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
        team_identifier: Some("TEAMOWO123".into()),
        is_adhoc: false,
        is_valid: true,
    };
    let signed_speak = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-speak".into()),
        team_identifier: Some("TEAMOWO123".into()),
        is_adhoc: false,
        is_valid: true,
    };
    let adhoc_imposter = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-speak".into()),
        team_identifier: None,
        is_adhoc: true,
        is_valid: true,
    };
    assert!(validate_peer_code_signing(&signed_mux, &signed_speak).is_ok());
    assert!(validate_peer_code_signing(&signed_mux, &adhoc_imposter).is_err());
    Ok(())
}
