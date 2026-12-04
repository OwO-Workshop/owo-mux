use owo_mux_core::{
    ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId, ContextPluginKind,
    ContextPluginStatusDot, RightDrawerTab, RightDrawerVisibility, build_context_plugin_tiles,
    context_tile_grid_columns, context_tile_row_ranges, resolve_active_context_plugin,
};

#[test]
fn plugin_id_maps_cleanly_to_and_from_right_drawer_tabs_and_slugs() {
    assert_eq!(
        ContextPluginId::from_right_drawer_tab(RightDrawerTab::Tickets),
        ContextPluginId::Tickets
    );
    assert_eq!(
        ContextPluginId::from_right_drawer_tab(RightDrawerTab::Artifact),
        ContextPluginId::Artifacts
    );
    assert_eq!(
        ContextPluginId::from_right_drawer_tab(RightDrawerTab::Transcripts),
        ContextPluginId::Dictation
    );

    assert_eq!(
        ContextPluginId::Tickets.as_right_drawer_tab(),
        Some(RightDrawerTab::Tickets)
    );
    assert_eq!(
        ContextPluginId::Artifacts.as_right_drawer_tab(),
        Some(RightDrawerTab::Artifact)
    );
    assert_eq!(
        ContextPluginId::Dictation.as_right_drawer_tab(),
        Some(RightDrawerTab::Transcripts)
    );
    let wasm = ContextPluginId::Wasm("flamegraph".to_string());
    assert_eq!(wasm.as_right_drawer_tab(), None);

    assert_eq!(ContextPluginId::Tickets.slug(), "tickets");
    assert_eq!(ContextPluginId::Artifacts.slug(), "artifacts");
    assert_eq!(ContextPluginId::Dictation.slug(), "dictation");
    assert_eq!(wasm.slug(), "flamegraph");
}

#[test]
fn build_context_plugin_tiles_returns_two_builtins_when_dictation_disabled_and_no_wasm() {
    let active = ContextPluginId::Tickets;
    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        visibility: RightDrawerVisibility {
            speak_transcripts_enabled: false,
            hide_uninstalled_addons: false,
        },
        tickets_count: 7,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: None,
        artifacts_count: 2,
        artifacts_loading: true,
        dictation_count: 5,
        dictation_connected: true,
        dictation_loading: false,
        dictation_has_error: false,
        wasm_plugins: &[],
    });

    assert_eq!(tiles.len(), 2);

    assert_eq!(tiles[0].id, ContextPluginId::Tickets);
    assert_eq!(tiles[0].title, "Tickets");
    assert_eq!(tiles[0].subtitle, "Current repo");
    assert_eq!(tiles[0].glyph, "☰");
    assert_eq!(tiles[0].kind, ContextPluginKind::BuiltIn);
    assert_eq!(tiles[0].shortcut_hint, Some("⌘⇧T"));
    assert_eq!(tiles[0].count, Some(7));
    assert_eq!(tiles[0].status_dot, None);
    assert!(tiles[0].selected);
    assert!(tiles[0].tooltip.contains("Tickets"));
    assert!(tiles[0].tooltip.contains("⌘⇧T"));

    assert_eq!(tiles[1].id, ContextPluginId::Artifacts);
    assert_eq!(tiles[1].title, "Artifacts");
    assert_eq!(tiles[1].subtitle, "This session");
    assert_eq!(tiles[1].glyph, "◧");
    assert_eq!(tiles[1].kind, ContextPluginKind::BuiltIn);
    assert_eq!(tiles[1].shortcut_hint, Some("⌘⇧A"));
    assert_eq!(tiles[1].count, Some(2));
    assert_eq!(tiles[1].status_dot, Some(ContextPluginStatusDot::Syncing));
    assert!(!tiles[1].selected);
    assert!(tiles[1].tooltip.contains("Artifacts"));
    assert!(tiles[1].tooltip.contains("⌘⇧A"));
}

#[test]
fn build_context_plugin_tiles_shortens_repo_subtitle_and_prioritizes_error_over_syncing() {
    let active = ContextPluginId::Artifacts;
    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        visibility: RightDrawerVisibility::default(),
        tickets_count: 0,
        tickets_syncing: true,
        tickets_has_error: true,
        tickets_subtitle: Some("OwO-Workshop/owo-mux"),
        artifacts_count: 0,
        artifacts_loading: false,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        wasm_plugins: &[],
    });

    assert_eq!(tiles[0].subtitle, "owo-mux");
    assert_eq!(tiles[0].status_dot, Some(ContextPluginStatusDot::Error));
    assert!(!tiles[0].selected);
    assert!(tiles[1].selected);

    let blank_subtitle_tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        visibility: RightDrawerVisibility::default(),
        tickets_count: 1,
        tickets_syncing: true,
        tickets_has_error: false,
        tickets_subtitle: Some("   "),
        artifacts_count: 0,
        artifacts_loading: false,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        wasm_plugins: &[],
    });
    assert_eq!(blank_subtitle_tiles[0].subtitle, "Current repo");
    assert_eq!(
        blank_subtitle_tiles[0].status_dot,
        Some(ContextPluginStatusDot::Syncing)
    );
}

#[test]
fn build_context_plugin_tiles_includes_dictation_sibling_with_status_precedence() {
    let active = ContextPluginId::Dictation;
    let base = ContextDrawerTileInputs {
        active_plugin: &active,
        visibility: RightDrawerVisibility {
            speak_transcripts_enabled: true,
            hide_uninstalled_addons: false,
        },
        tickets_count: 3,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: Some("owo-mux"),
        artifacts_count: 1,
        artifacts_loading: false,
        dictation_count: 4,
        dictation_connected: true,
        dictation_loading: false,
        dictation_has_error: false,
        wasm_plugins: &[],
    };

    let connected = build_context_plugin_tiles(&base);
    assert_eq!(connected.len(), 3);
    assert_eq!(connected[2].id, ContextPluginId::Dictation);
    assert_eq!(connected[2].title, "Dictation");
    assert_eq!(connected[2].subtitle, "OwO Speak");
    assert_eq!(connected[2].glyph, "◎");
    assert_eq!(connected[2].kind, ContextPluginKind::SiblingApp);
    assert_eq!(connected[2].shortcut_hint, None);
    assert_eq!(connected[2].count, Some(4));
    assert_eq!(connected[2].status_dot, Some(ContextPluginStatusDot::Active));
    assert!(connected[2].selected);

    let offline = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_count: 0,
        dictation_connected: false,
        ..base
    });
    assert_eq!(offline[2].count, None);
    assert_eq!(offline[2].status_dot, Some(ContextPluginStatusDot::Offline));

    let loading = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_loading: true,
        ..base
    });
    assert_eq!(loading[2].status_dot, Some(ContextPluginStatusDot::Syncing));

    let errored = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_loading: true,
        dictation_has_error: true,
        ..base
    });
    assert_eq!(errored[2].status_dot, Some(ContextPluginStatusDot::Error));
}

#[test]
fn build_context_plugin_tiles_appends_registered_wasm_panels_and_tracks_selection() {
    let wasm_plugins = vec![
        ContextDrawerWasmPluginSummary {
            id: "perf-hud".into(),
            title: "Perf HUD".into(),
            revision: 3,
        },
        ContextDrawerWasmPluginSummary {
            id: "trace-map".into(),
            title: "   ".into(),
            revision: 1,
        },
    ];
    let active = ContextPluginId::Wasm("perf-hud".into());
    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        visibility: RightDrawerVisibility {
            speak_transcripts_enabled: true,
            hide_uninstalled_addons: false,
        },
        tickets_count: 2,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: None,
        artifacts_count: 1,
        artifacts_loading: false,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        wasm_plugins: &wasm_plugins,
    });

    assert_eq!(tiles.len(), 5);
    assert!(!tiles[0].selected);
    assert!(!tiles[1].selected);
    assert!(!tiles[2].selected);

    assert_eq!(tiles[3].id, ContextPluginId::Wasm("perf-hud".into()));
    assert_eq!(tiles[3].title, "Perf HUD");
    assert_eq!(tiles[3].subtitle, "WASM plugin");
    assert_eq!(tiles[3].glyph, "◈");
    assert_eq!(tiles[3].kind, ContextPluginKind::WasmPanel);
    assert_eq!(tiles[3].shortcut_hint, None);
    assert_eq!(tiles[3].count, None);
    assert_eq!(tiles[3].status_dot, Some(ContextPluginStatusDot::Active));
    assert!(tiles[3].selected);

    assert_eq!(tiles[4].id, ContextPluginId::Wasm("trace-map".into()));
    assert_eq!(tiles[4].title, "trace-map");
    assert!(!tiles[4].selected);

    assert_eq!(
        resolve_active_context_plugin(RightDrawerTab::Tickets, Some("perf-hud"), &wasm_plugins),
        ContextPluginId::Wasm("perf-hud".into())
    );
    assert_eq!(
        resolve_active_context_plugin(RightDrawerTab::Artifact, Some("missing"), &wasm_plugins),
        ContextPluginId::Artifacts
    );
    assert_eq!(
        resolve_active_context_plugin(RightDrawerTab::Transcripts, None, &wasm_plugins),
        ContextPluginId::Dictation
    );
}

#[test]
fn context_tile_grid_columns_and_row_ranges_compute_balanced_uniform_rows() {
    assert_eq!(context_tile_grid_columns(0, 320.0), 1);
    assert_eq!(context_tile_grid_columns(1, 320.0), 1);
    assert_eq!(context_tile_grid_columns(2, 240.0), 2);
    assert_eq!(context_tile_grid_columns(2, 420.0), 2);

    assert_eq!(context_tile_grid_columns(3, 279.0), 2);
    assert_eq!(context_tile_grid_columns(3, 280.0), 3);
    assert_eq!(context_tile_grid_columns(3, 300.0), 3);

    assert_eq!(context_tile_grid_columns(4, 300.0), 2);
    assert_eq!(context_tile_grid_columns(4, 459.0), 2);
    assert_eq!(context_tile_grid_columns(4, 460.0), 4);

    assert_eq!(context_tile_grid_columns(5, 300.0), 2);
    assert_eq!(context_tile_grid_columns(5, 320.0), 3);
    assert_eq!(context_tile_grid_columns(6, 360.0), 3);

    assert_eq!(context_tile_grid_columns(3, f32::NAN), 2);
    assert_eq!(context_tile_grid_columns(4, f32::INFINITY), 2);

    assert_eq!(context_tile_row_ranges(0, 3), Vec::<std::ops::Range<usize>>::new());
    assert_eq!(context_tile_row_ranges(3, 3), vec![0..3]);
    assert_eq!(context_tile_row_ranges(4, 2), vec![0..2, 2..4]);
    assert_eq!(context_tile_row_ranges(5, 3), vec![0..3, 3..5]);
    assert_eq!(context_tile_row_ranges(3, 0), vec![0..1, 1..2, 2..3]);
}
