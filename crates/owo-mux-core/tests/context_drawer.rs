use owo_mux_core::{
    ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId, ContextPluginKind,
    ContextPluginStatusDot, RightDrawerTab, build_context_plugin_tiles, context_tile_grid_columns,
    context_tile_row_ranges, resolve_active_context_plugin,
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
    assert_eq!(ContextPluginId::Control.as_right_drawer_tab(), None);
    let wasm = ContextPluginId::Wasm("flamegraph".to_string());
    assert_eq!(wasm.as_right_drawer_tab(), None);

    assert_eq!(ContextPluginId::Tickets.slug(), "tickets");
    assert_eq!(ContextPluginId::Artifacts.slug(), "artifacts");
    assert_eq!(ContextPluginId::Dictation.slug(), "dictation");
    assert_eq!(ContextPluginId::Control.slug(), "control");
    assert_eq!(wasm.slug(), "flamegraph");
}

#[test]
fn build_context_plugin_tiles_returns_two_builtins_when_dictation_and_control_hidden() {
    let active = ContextPluginId::Tickets;
    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        tickets_count: 7,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: None,
        artifacts_count: 2,
        artifacts_loading: true,
        dictation_visible: false,
        dictation_installed: true,
        dictation_count: 5,
        dictation_connected: true,
        dictation_loading: false,
        dictation_has_error: false,
        dictation_busy_label: None,
        control_visible: false,
        control_installed: false,
        control_busy_label: None,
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
    assert_eq!(tiles[0].tooltip, "Tickets · Current repo (7) · ⌘⇧T");

    assert_eq!(tiles[1].id, ContextPluginId::Artifacts);
    assert_eq!(tiles[1].title, "Artifacts");
    assert_eq!(tiles[1].subtitle, "This session");
    assert_eq!(tiles[1].glyph, "◧");
    assert_eq!(tiles[1].kind, ContextPluginKind::BuiltIn);
    assert_eq!(tiles[1].shortcut_hint, Some("⌘⇧A"));
    assert_eq!(tiles[1].count, Some(2));
    assert_eq!(tiles[1].status_dot, Some(ContextPluginStatusDot::Syncing));
    assert!(!tiles[1].selected);
    assert_eq!(tiles[1].tooltip, "Artifacts · This session (2) · ⌘⇧A");
}

#[test]
fn build_context_plugin_tiles_shortens_repo_subtitle_and_prioritizes_error_over_syncing() {
    let active = ContextPluginId::Artifacts;
    let tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        tickets_count: 0,
        tickets_syncing: true,
        tickets_has_error: true,
        tickets_subtitle: Some("OwO-Workshop/owo-mux"),
        artifacts_count: 0,
        artifacts_loading: false,
        dictation_visible: false,
        dictation_installed: false,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        dictation_busy_label: None,
        control_visible: false,
        control_installed: false,
        control_busy_label: None,
        wasm_plugins: &[],
    });

    assert_eq!(tiles[0].subtitle, "owo-mux");
    assert_eq!(tiles[0].status_dot, Some(ContextPluginStatusDot::Error));
    assert!(!tiles[0].selected);
    assert_eq!(tiles[0].tooltip, "Tickets · owo-mux (0) · ⌘⇧T");
    assert!(tiles[1].selected);
    assert_eq!(tiles[1].tooltip, "Artifacts · This session (0) · ⌘⇧A");

    let blank_subtitle_tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        active_plugin: &active,
        tickets_count: 1,
        tickets_syncing: true,
        tickets_has_error: false,
        tickets_subtitle: Some("   "),
        artifacts_count: 0,
        artifacts_loading: false,
        dictation_visible: false,
        dictation_installed: false,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        dictation_busy_label: None,
        control_visible: false,
        control_installed: false,
        control_busy_label: None,
        wasm_plugins: &[],
    });
    assert_eq!(blank_subtitle_tiles[0].subtitle, "Current repo");
    assert_eq!(
        blank_subtitle_tiles[0].status_dot,
        Some(ContextPluginStatusDot::Syncing)
    );
}

#[test]
fn build_context_plugin_tiles_renders_direct_dictation_and_control_tiles_across_install_and_busy_states()
 {
    let active = ContextPluginId::Tickets;
    let uninstalled_base = ContextDrawerTileInputs {
        active_plugin: &active,
        tickets_count: 3,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: Some("owo-mux"),
        artifacts_count: 1,
        artifacts_loading: false,
        dictation_visible: true,
        dictation_installed: false,
        dictation_count: 9,
        dictation_connected: true,
        dictation_loading: false,
        dictation_has_error: false,
        dictation_busy_label: None,
        control_visible: true,
        control_installed: false,
        control_busy_label: None,
        wasm_plugins: &[],
    };

    let three_uninstalled = build_context_plugin_tiles(&uninstalled_base);
    assert_eq!(three_uninstalled.len(), 3);
    assert_eq!(context_tile_grid_columns(three_uninstalled.len(), 300.0), 3);
    assert_eq!(
        context_tile_row_ranges(three_uninstalled.len(), 3),
        vec![0..3]
    );
    assert!(
        three_uninstalled
            .iter()
            .all(|tile| tile.id != ContextPluginId::Control)
    );

    assert_eq!(three_uninstalled[2].id, ContextPluginId::Dictation);
    assert_eq!(three_uninstalled[2].title, "Dictation");
    assert_eq!(three_uninstalled[2].subtitle, "Install OwO Speak");
    assert_eq!(three_uninstalled[2].glyph, "◎");
    assert_eq!(three_uninstalled[2].kind, ContextPluginKind::SiblingApp);
    assert_eq!(three_uninstalled[2].count, None);
    assert_eq!(three_uninstalled[2].status_dot, None);
    assert_eq!(
        three_uninstalled[2].tooltip,
        "Dictation · Install OwO Speak"
    );

    let hidden_installed = build_context_plugin_tiles(&ContextDrawerTileInputs {
        control_visible: false,
        control_installed: true,
        ..uninstalled_base
    });
    assert_eq!(hidden_installed.len(), 3);
    assert!(
        hidden_installed
            .iter()
            .all(|tile| tile.id != ContextPluginId::Control)
    );

    let busy_tiles = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_busy_label: Some("Installing…"),
        control_busy_label: Some("Uninstalling…"),
        control_installed: true,
        ..uninstalled_base
    });
    assert_eq!(busy_tiles.len(), 4);
    assert_eq!(busy_tiles[2].subtitle, "Installing…");
    assert_eq!(
        busy_tiles[2].status_dot,
        Some(ContextPluginStatusDot::Syncing)
    );
    assert_eq!(busy_tiles[2].count, None);
    assert_eq!(busy_tiles[2].tooltip, "Dictation · Installing…");
    assert_eq!(busy_tiles[3].id, ContextPluginId::Control);
    assert_eq!(busy_tiles[3].title, "OwO Control");
    assert_eq!(busy_tiles[3].glyph, "◈");
    assert_eq!(busy_tiles[3].kind, ContextPluginKind::SiblingApp);
    assert_eq!(busy_tiles[3].subtitle, "Uninstalling…");
    assert_eq!(
        busy_tiles[3].status_dot,
        Some(ContextPluginStatusDot::Syncing)
    );
    assert_eq!(busy_tiles[3].tooltip, "OwO Control · Uninstalling…");

    let active_dictation = ContextPluginId::Dictation;
    let installed_base = ContextDrawerTileInputs {
        active_plugin: &active_dictation,
        dictation_installed: true,
        dictation_count: 4,
        dictation_connected: true,
        control_installed: true,
        ..uninstalled_base
    };

    let connected = build_context_plugin_tiles(&installed_base);
    assert_eq!(connected.len(), 4);
    assert_eq!(connected[2].subtitle, "OwO Speak");
    assert_eq!(connected[2].count, Some(4));
    assert_eq!(
        connected[2].status_dot,
        Some(ContextPluginStatusDot::Active)
    );
    assert!(connected[2].selected);
    assert_eq!(connected[2].tooltip, "Dictation · OwO Speak · Live (4)");
    assert_eq!(connected[3].id, ContextPluginId::Control);
    assert_eq!(connected[3].title, "OwO Control");
    assert_eq!(connected[3].subtitle, "Settings Hub");
    assert_eq!(
        connected[3].status_dot,
        Some(ContextPluginStatusDot::Active)
    );
    assert!(!connected[3].selected);
    assert_eq!(connected[3].tooltip, "OwO Control · Settings Hub");

    let connected_empty = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_count: 0,
        ..installed_base
    });
    assert_eq!(connected_empty[2].count, None);
    assert_eq!(connected_empty[2].tooltip, "Dictation · OwO Speak · Live");

    let offline_with_count = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_connected: false,
        ..installed_base
    });
    assert_eq!(offline_with_count[2].count, Some(4));
    assert_eq!(offline_with_count[2].tooltip, "Dictation · OwO Speak (4)");

    let offline = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_count: 0,
        dictation_connected: false,
        ..installed_base
    });
    assert_eq!(offline[2].count, None);
    assert_eq!(offline[2].status_dot, Some(ContextPluginStatusDot::Offline));
    assert_eq!(offline[2].tooltip, "Dictation · OwO Speak");

    let loading = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_loading: true,
        ..installed_base
    });
    assert_eq!(loading[2].status_dot, Some(ContextPluginStatusDot::Syncing));
    assert_eq!(loading[2].tooltip, "Dictation · OwO Speak · Live (4)");

    let errored = build_context_plugin_tiles(&ContextDrawerTileInputs {
        dictation_loading: true,
        dictation_has_error: true,
        ..installed_base
    });
    assert_eq!(errored[2].status_dot, Some(ContextPluginStatusDot::Error));
    assert_eq!(errored[2].tooltip, "Dictation · OwO Speak (4)");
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
        tickets_count: 2,
        tickets_syncing: false,
        tickets_has_error: false,
        tickets_subtitle: None,
        artifacts_count: 1,
        artifacts_loading: false,
        dictation_visible: true,
        dictation_installed: true,
        dictation_count: 0,
        dictation_connected: false,
        dictation_loading: false,
        dictation_has_error: false,
        dictation_busy_label: None,
        control_visible: true,
        control_installed: false,
        control_busy_label: None,
        wasm_plugins: &wasm_plugins,
    });

    assert_eq!(tiles.len(), 5);
    assert!(tiles.iter().all(|tile| tile.id != ContextPluginId::Control));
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
    assert_eq!(tiles[3].tooltip, "Perf HUD · WASM plugin");

    assert_eq!(tiles[4].id, ContextPluginId::Wasm("trace-map".into()));
    assert_eq!(tiles[4].title, "trace-map");
    assert!(!tiles[4].selected);
    assert_eq!(tiles[4].tooltip, "trace-map · WASM plugin");

    let perf_override = ContextPluginId::Wasm("perf-hud".into());
    let missing_override = ContextPluginId::Wasm("missing".into());
    assert_eq!(
        resolve_active_context_plugin(
            RightDrawerTab::Tickets,
            Some(&perf_override),
            true,
            true,
            &wasm_plugins,
        ),
        ContextPluginId::Wasm("perf-hud".into())
    );
    assert_eq!(
        resolve_active_context_plugin(
            RightDrawerTab::Artifact,
            Some(&missing_override),
            true,
            true,
            &wasm_plugins,
        ),
        ContextPluginId::Artifacts
    );
    assert_eq!(
        resolve_active_context_plugin(
            RightDrawerTab::Tickets,
            Some(&ContextPluginId::Control),
            true,
            true,
            &wasm_plugins,
        ),
        ContextPluginId::Control
    );
    assert_eq!(
        resolve_active_context_plugin(
            RightDrawerTab::Tickets,
            Some(&ContextPluginId::Control),
            true,
            false,
            &wasm_plugins,
        ),
        ContextPluginId::Tickets
    );
    assert_eq!(
        resolve_active_context_plugin(RightDrawerTab::Transcripts, None, true, true, &wasm_plugins,),
        ContextPluginId::Dictation
    );
    assert_eq!(
        resolve_active_context_plugin(
            RightDrawerTab::Transcripts,
            None,
            false,
            true,
            &wasm_plugins,
        ),
        ContextPluginId::Tickets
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

    assert_eq!(
        context_tile_row_ranges(0, 3),
        Vec::<std::ops::Range<usize>>::new()
    );
    assert_eq!(context_tile_row_ranges(3, 3), vec![0..3]);
    assert_eq!(context_tile_row_ranges(4, 2), vec![0..2, 2..4]);
    assert_eq!(context_tile_row_ranges(5, 3), vec![0..3, 3..5]);
    assert_eq!(context_tile_row_ranges(3, 0), vec![0..1, 1..2, 2..3]);
}
