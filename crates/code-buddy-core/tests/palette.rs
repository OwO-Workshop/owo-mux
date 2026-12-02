use code_buddy_core::{
    DEFAULT_MAX_PALETTE_RESULTS, HostId, KeyModifiers, MAX_PALETTE_QUERY_CHARS, PaletteActionKind,
    PaletteArtifactAction, PaletteCategory, PaletteInputState, PaletteItem, PaletteItemKind,
    PaletteKeyAction, PalettePrefixFilter, SessionId, SessionStatus, ThemePreset, TicketId,
    char_indices_to_byte_ranges, fuzzy_match, parse_palette_query, rank_palette_items,
};

fn plain_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: false,
        shift: false,
        platform: false,
    }
}

fn cmd_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: false,
        shift: false,
        platform: true,
    }
}

fn ctrl_mods() -> KeyModifiers {
    KeyModifiers {
        control: true,
        alt: false,
        shift: false,
        platform: false,
    }
}

fn alt_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: true,
        shift: false,
        platform: false,
    }
}

fn shift_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: false,
        shift: true,
        platform: false,
    }
}

fn sample_palette_items() -> Vec<PaletteItem> {
    vec![
        PaletteItem {
            id: "session:1".into(),
            category: PaletteCategory::Session,
            title: "code-buddy main".into(),
            subtitle: "mbp · working · /Volumes/Tabletop/Office/code-buddy".into(),
            keywords: "mbp local".into(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::Session {
                session_id: SessionId::new(1),
                status: SessionStatus::Running,
                is_active: true,
            },
        },
        PaletteItem {
            id: "session:2".into(),
            category: PaletteCategory::Session,
            title: "mini worker".into(),
            subtitle: "mini · needs input · /Users/mini/code-buddy".into(),
            keywords: "mini remote ssh".into(),
            shortcut: None,
            default_priority: 1,
            kind: PaletteItemKind::Session {
                session_id: SessionId::new(2),
                status: SessionStatus::NeedsAttention,
                is_active: false,
            },
        },
        PaletteItem {
            id: "file:palette".into(),
            category: PaletteCategory::File,
            title: "crates/code-buddy-core/src/palette.rs".into(),
            subtitle: "mbp · code-buddy".into(),
            keywords: "file".into(),
            shortcut: None,
            default_priority: 10,
            kind: PaletteItemKind::File {
                host_id: HostId::new("mbp"),
                root_dir: "/Volumes/Tabletop/Office/code-buddy".into(),
                relative_path: "crates/code-buddy-core/src/palette.rs".into(),
                is_remote: false,
            },
        },
        PaletteItem {
            id: "file:sidebar".into(),
            category: PaletteCategory::File,
            title: "crates/code-buddy-app/src/panels/sidebar.rs".into(),
            subtitle: "mini · code-buddy".into(),
            keywords: "remote file".into(),
            shortcut: None,
            default_priority: 11,
            kind: PaletteItemKind::File {
                host_id: HostId::new("mini"),
                root_dir: "/Users/mini/code-buddy".into(),
                relative_path: "crates/code-buddy-app/src/panels/sidebar.rs".into(),
                is_remote: true,
            },
        },
        PaletteItem {
            id: "ticket:102".into(),
            category: PaletteCategory::Ticket,
            title: "#102 Build: Cmd+K fuzzy search & command palette".into(),
            subtitle: "constdecimalserrno/code-buddy · ready-for-agent".into(),
            keywords: "102 palette fuzzy".into(),
            shortcut: None,
            default_priority: 20,
            kind: PaletteItemKind::Ticket {
                ticket_id: TicketId::new("constdecimalserrno/code-buddy#102"),
                linked_session_id: None,
            },
        },
        PaletteItem {
            id: "artifact:wasm".into(),
            category: PaletteCategory::Artifact,
            title: "Open Sample WASM Visualization".into(),
            subtitle: "Artifacts · Rust -> WASM".into(),
            keywords: "artifact wasm".into(),
            shortcut: None,
            default_priority: 30,
            kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenSampleWasm),
        },
        PaletteItem {
            id: "action:new-session".into(),
            category: PaletteCategory::Action,
            title: "New Session".into(),
            subtitle: "Quick Action".into(),
            keywords: "spawn terminal".into(),
            shortcut: Some("⌘N"),
            default_priority: 0,
            kind: PaletteItemKind::Action(PaletteActionKind::NewSession),
        },
        PaletteItem {
            id: "action:theme-nord".into(),
            category: PaletteCategory::Action,
            title: "Theme: Nord".into(),
            subtitle: "Appearance".into(),
            keywords: "color theme nord".into(),
            shortcut: None,
            default_priority: 5,
            kind: PaletteItemKind::Action(PaletteActionKind::SetTheme(ThemePreset::Nord)),
        },
    ]
}

#[test]
fn fuzzy_match_prefers_exact_prefix_consecutive_boundary_and_basename_matches() {
    let exact_prefix = fuzzy_match("side", "sidebar.rs");
    let scattered = fuzzy_match("side", "src/index/details/extra.rs");
    assert!(exact_prefix.is_some());
    assert!(scattered.is_some());
    assert!(
        exact_prefix.as_ref().map(|m| m.score) > scattered.as_ref().map(|m| m.score),
        "expected exact prefix {exact_prefix:?} to outrank scattered {scattered:?}"
    );

    let basename_hit = fuzzy_match("side", "crates/app/src/panels/sidebar.rs");
    let dir_hit = fuzzy_match("side", "crates/side_effects/src/mod.rs");
    assert!(basename_hit.is_some());
    assert!(dir_hit.is_some());
    let basename_indices = basename_hit
        .as_ref()
        .map(|m| m.matched_indices.clone())
        .unwrap_or_default();
    assert_eq!(
        basename_indices,
        vec![22, 23, 24, 25],
        "expected DP matcher to pick 'side' in basename 'sidebar.rs', not 's' in 'src'"
    );
    assert!(
        basename_hit.as_ref().map(|m| m.score) > dir_hit.as_ref().map(|m| m.score),
        "expected basename hit {basename_hit:?} to outrank directory hit {dir_hit:?}"
    );

    let my_side = fuzzy_match("side", "src/my_side.rs");
    assert_eq!(
        my_side.as_ref().map(|m| m.matched_indices.as_slice()),
        Some(&[7, 8, 9, 10][..]),
        "contiguous basename word must beat scattered index-0 match"
    );

    let palette_word = fuzzy_match("pal", "Command Palette");
    let scattered_initials = fuzzy_match("pal", "Print All Logs");
    assert!(
        palette_word.as_ref().map(|m| m.score) > scattered_initials.as_ref().map(|m| m.score),
        "contiguous word 'Palette' ({palette_word:?}) must outrank scattered 'Print All Logs' ({scattered_initials:?})"
    );

    let affine_gap = fuzzy_match("ab", "a_01234567890123456789_a_b");
    assert_eq!(
        affine_gap.as_ref().map(|m| m.matched_indices.as_slice()),
        Some(&[23, 25][..]),
        "exact affine-gap DP must choose closer pair [23, 25] over distant [0, 25]"
    );

    let camel_hit = fuzzy_match("cps", "CockpitShell");
    assert!(camel_hit.is_some());
    assert_eq!(
        camel_hit.as_ref().map(|m| m.matched_indices.as_slice()),
        Some(&[0, 4, 7][..])
    );

    assert_eq!(fuzzy_match("xyz", "sidebar.rs"), None);
    let empty = fuzzy_match("   ", "sidebar.rs");
    assert_eq!(
        empty.as_ref().map(|m| (m.score, m.matched_indices.len())),
        Some((0, 0))
    );
}

#[test]
fn fuzzy_match_handles_oversized_candidates_and_keeps_field_priority_positive() {
    let long_prefix = "dir/".repeat(150);
    let long_candidate = format!("{long_prefix}target_file.rs");
    assert!(long_candidate.chars().count() > 512);
    let greedy_hit = fuzzy_match("target", &long_candidate);
    assert!(greedy_hit.is_some());
    assert!(greedy_hit.as_ref().is_some_and(|m| m.score > 0));

    let long_filler = "z".repeat(400);
    let title_item = PaletteItem {
        id: "title-hit".into(),
        category: PaletteCategory::Action,
        title: format!("{long_filler}_x"),
        subtitle: String::new(),
        keywords: String::new(),
        shortcut: None,
        default_priority: 1,
        kind: PaletteItemKind::Action(PaletteActionKind::RefreshTickets),
    };
    let keyword_item = PaletteItem {
        id: "keyword-hit".into(),
        category: PaletteCategory::Action,
        title: "unrelated".into(),
        subtitle: String::new(),
        keywords: format!("{long_filler}_x"),
        shortcut: None,
        default_priority: 0,
        kind: PaletteItemKind::Action(PaletteActionKind::ResetLayout),
    };
    let ranked = rank_palette_items(
        "x",
        &[keyword_item, title_item],
        DEFAULT_MAX_PALETTE_RESULTS,
    );
    assert_eq!(ranked.len(), 2);
    assert_eq!(
        ranked[0].item.id, "title-hit",
        "title match must always outrank hidden keyword match even on long strings"
    );
    assert!(ranked[0].score > ranked[1].score);
}

#[test]
fn fuzzy_match_supports_case_insensitive_multi_token_and_utf8_indices() {
    let multi = fuzzy_match("RS panels", "crates/app/src/panels/sidebar.rs");
    assert!(multi.is_some());
    let matched = multi
        .as_ref()
        .map(|m| m.matched_indices.clone())
        .unwrap_or_default();
    assert!(matched.windows(2).all(|pair| pair[0] < pair[1]));

    assert_eq!(
        fuzzy_match("panels nonexistent", "src/panels/sidebar.rs"),
        None
    );

    let utf8_text = "Breathing Moiré";
    let utf8_match = fuzzy_match("moiré", utf8_text);
    assert!(utf8_match.is_some());
    let ranges = char_indices_to_byte_ranges(
        utf8_text,
        utf8_match
            .as_ref()
            .map(|m| m.matched_indices.as_slice())
            .unwrap_or(&[]),
    );
    assert_eq!(ranges.len(), 1);
    assert_eq!(&utf8_text[ranges[0].clone()], "Moiré");
}

#[test]
fn parse_palette_query_recognizes_all_prefix_filters() {
    let all = parse_palette_query("  sidebar ");
    assert_eq!(all.filter, PalettePrefixFilter::All);
    assert_eq!(all.terms, "sidebar");

    let cmds = parse_palette_query("> theme nord");
    assert_eq!(cmds.filter, PalettePrefixFilter::Commands);
    assert_eq!(cmds.terms, "theme nord");

    let tickets = parse_palette_query("#102");
    assert_eq!(tickets.filter, PalettePrefixFilter::Tickets);
    assert_eq!(tickets.terms, "102");

    let sessions = parse_palette_query("@ mini");
    assert_eq!(sessions.filter, PalettePrefixFilter::Sessions);
    assert_eq!(sessions.terms, "mini");

    let files = parse_palette_query("/ palette.rs");
    assert_eq!(files.filter, PalettePrefixFilter::Files);
    assert_eq!(files.terms, "palette.rs");

    let empty = parse_palette_query("   ");
    assert_eq!(empty.filter, PalettePrefixFilter::All);
    assert_eq!(empty.terms, "");
}

#[test]
fn rank_palette_items_handles_empty_query_prefix_filters_and_multi_field_search() {
    let items = sample_palette_items();

    let empty_ranked = rank_palette_items("", &items, DEFAULT_MAX_PALETTE_RESULTS);
    let empty_categories: Vec<PaletteCategory> = empty_ranked
        .iter()
        .map(|entry| entry.item.category)
        .collect();
    assert_eq!(
        empty_categories,
        vec![
            PaletteCategory::Session,
            PaletteCategory::Session,
            PaletteCategory::Action,
            PaletteCategory::Action,
        ],
        "empty query must show open Sessions first followed by Quick Actions"
    );

    let files_only = rank_palette_items("/", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(files_only.len(), 2);
    assert!(
        files_only
            .iter()
            .all(|entry| entry.item.category == PaletteCategory::File)
    );

    let tickets_only = rank_palette_items("#102", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(tickets_only.len(), 1);
    assert_eq!(tickets_only[0].item.id, "ticket:102");

    let sessions_only = rank_palette_items("@mini", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!sessions_only.is_empty());
    assert!(
        sessions_only
            .iter()
            .all(|entry| entry.item.category == PaletteCategory::Session)
    );
    assert_eq!(sessions_only[0].item.id, "session:2");
    if let Some(second) = sessions_only.get(1) {
        assert!(sessions_only[0].score > second.score);
    }
    assert!(rank_palette_items("@zzz-no-session", &items, DEFAULT_MAX_PALETTE_RESULTS).is_empty());

    let actions_only = rank_palette_items("> nord", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(actions_only.len(), 1);
    assert_eq!(actions_only[0].item.id, "action:theme-nord");

    let cross_field = rank_palette_items("mini sidebar", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(cross_field.len(), 1);
    assert_eq!(cross_field[0].item.id, "file:sidebar");
    assert!(!cross_field[0].title_matched_indices.is_empty());
    assert!(!cross_field[0].subtitle_matched_indices.is_empty());

    let capped = rank_palette_items("", &items, 2);
    assert_eq!(capped.len(), 2);
}

#[test]
fn palette_input_state_routes_navigation_editing_actions_and_prevents_pty_leakage() {
    let mut state = PaletteInputState::new();
    assert_eq!(state.query(), "");
    assert_eq!(state.selected_index(), 0);
    assert_eq!(
        state.handle_key("backspace", None, plain_mods(), 3),
        PaletteKeyAction::Consumed
    );

    assert_eq!(
        state.handle_key("a", Some("a"), plain_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "a");

    assert_eq!(
        state.handle_key("down", None, plain_mods(), 3),
        PaletteKeyAction::SelectNext
    );
    assert_eq!(state.selected_index(), 1);

    assert_eq!(
        state.handle_key("n", Some("n"), ctrl_mods(), 3),
        PaletteKeyAction::SelectNext
    );
    assert_eq!(state.selected_index(), 2);

    assert_eq!(
        state.handle_key("down", None, plain_mods(), 3),
        PaletteKeyAction::SelectNext
    );
    assert_eq!(state.selected_index(), 0);

    assert_eq!(
        state.handle_key("p", Some("p"), ctrl_mods(), 3),
        PaletteKeyAction::SelectPrev
    );
    assert_eq!(state.selected_index(), 2);

    assert_eq!(
        state.handle_key("up", None, plain_mods(), 3),
        PaletteKeyAction::SelectPrev
    );
    assert_eq!(state.selected_index(), 1);

    assert_eq!(
        state.handle_key("enter", None, plain_mods(), 3),
        PaletteKeyAction::ExecutePrimary
    );
    assert_eq!(
        state.handle_key("enter", None, shift_mods(), 3),
        PaletteKeyAction::ExecuteSecondary
    );
    assert_eq!(
        state.handle_key("c", Some("c"), cmd_mods(), 3),
        PaletteKeyAction::CopySelected
    );
    assert_eq!(
        state.handle_key("v", Some("v"), cmd_mods(), 3),
        PaletteKeyAction::PasteClipboard
    );
    assert_eq!(
        state.handle_key("escape", None, plain_mods(), 3),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key("k", Some("k"), cmd_mods(), 3),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key("q", Some("q"), cmd_mods(), 3),
        PaletteKeyAction::PassThroughQuit
    );

    assert_eq!(
        state.handle_key("tab", None, plain_mods(), 3),
        PaletteKeyAction::Consumed
    );
    assert_eq!(
        state.handle_key("z", Some("z"), ctrl_mods(), 3),
        PaletteKeyAction::Consumed
    );

    state.set_query("src/panels/sidebar.rs");
    assert_eq!(
        state.handle_key("w", Some("w"), ctrl_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "src/panels/");
    assert_eq!(
        state.handle_key("backspace", None, alt_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "src/");
    assert_eq!(
        state.handle_key("u", Some("u"), ctrl_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "");

    state.paste("hello\nworld\tpath");
    assert_eq!(state.query(), "helloworldpath");
    assert_eq!(
        state.handle_key("backspace", None, cmd_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "");

    state.paste("keep");
    assert_eq!(
        state.handle_key("a", Some("a"), cmd_mods(), 3),
        PaletteKeyAction::SelectionHighlightChanged
    );
    assert!(state.is_all_selected());
    assert_eq!(
        state.handle_key("backspace", None, plain_mods(), 3),
        PaletteKeyAction::QueryChanged
    );
    assert_eq!(state.query(), "");

    let huge = "x".repeat(MAX_PALETTE_QUERY_CHARS + 50);
    state.paste(&huge);
    assert_eq!(state.query().chars().count(), MAX_PALETTE_QUERY_CHARS);
}
