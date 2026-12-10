use owo_mux_core::{
    BuddySpecies, DEFAULT_MAX_PALETTE_RESULTS, HostId, KeyModifiers, MAX_PALETTE_QUERY_CHARS,
    MAX_TERMINAL_SNAPSHOT_LINE_CHARS, MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION,
    MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS, PaletteActionKind, PaletteArtifactAction, PaletteCategory,
    PaletteInputState, PaletteItem, PaletteItemKind, PaletteKeyAction, PalettePrefixFilter,
    SessionHistoryEntry, SessionId, SessionStatus, SessionTerminalTextSnapshot, TerminalCell,
    TerminalCellStyle, TerminalSnapshot, ThemePreset, TicketId, UnattachedPaneItem,
    build_attach_pane_palette_item, build_reopen_session_palette_item,
    build_terminal_text_palette_items, char_indices_to_byte_ranges,
    extract_terminal_snapshot_lines_from_raw, extract_terminal_snapshot_palette_lines, fuzzy_match,
    parse_palette_query, rank_palette_items,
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

fn cmd_shift_mods() -> KeyModifiers {
    KeyModifiers {
        control: false,
        alt: false,
        shift: true,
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
            title: "owo-mux main".into(),
            subtitle: "local · working · /workspace/owo-mux".into(),
            keywords: "local workstation".into(),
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
            title: "devbox worker".into(),
            subtitle: "devbox · /home/devbox/owo-mux".into(),
            keywords: "devbox remote ssh".into(),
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
            title: "crates/owo-mux-core/src/palette.rs".into(),
            subtitle: "local · owo-mux".into(),
            keywords: "file".into(),
            shortcut: None,
            default_priority: 10,
            kind: PaletteItemKind::File {
                host_id: HostId::new("local"),
                root_dir: "/workspace/owo-mux".into(),
                relative_path: "crates/owo-mux-core/src/palette.rs".into(),
                is_remote: false,
            },
        },
        PaletteItem {
            id: "file:sidebar".into(),
            category: PaletteCategory::File,
            title: "crates/owo-mux-app/src/panels/sidebar.rs".into(),
            subtitle: "devbox · owo-mux".into(),
            keywords: "remote file".into(),
            shortcut: None,
            default_priority: 11,
            kind: PaletteItemKind::File {
                host_id: HostId::new("devbox"),
                root_dir: "/home/devbox/owo-mux".into(),
                relative_path: "crates/owo-mux-app/src/panels/sidebar.rs".into(),
                is_remote: true,
            },
        },
        PaletteItem {
            id: "ticket:102".into(),
            category: PaletteCategory::Ticket,
            title: "#102 Build: Cmd+K fuzzy search & command palette".into(),
            subtitle: "owo-workshop/owo-mux · ready-for-agent".into(),
            keywords: "102 palette fuzzy".into(),
            shortcut: None,
            default_priority: 20,
            kind: PaletteItemKind::Ticket {
                ticket_id: TicketId::new("owo-workshop/owo-mux#102"),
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
    assert_eq!(cmds.filter.badge_label(), Some("> Commands"));

    let sessions_colon = parse_palette_query("s: devbox");
    assert_eq!(sessions_colon.filter, PalettePrefixFilter::Sessions);
    assert_eq!(sessions_colon.terms, "devbox");
    assert_eq!(sessions_colon.filter.badge_label(), Some("s: Sessions"));

    let sessions_compact = parse_palette_query("S:owo-mux");
    assert_eq!(sessions_compact.filter, PalettePrefixFilter::Sessions);
    assert_eq!(sessions_compact.terms, "owo-mux");

    let tickets_colon = parse_palette_query("t: 102");
    assert_eq!(tickets_colon.filter, PalettePrefixFilter::Tickets);
    assert_eq!(tickets_colon.terms, "102");
    assert_eq!(tickets_colon.filter.badge_label(), Some("t: Tickets"));

    let artifacts_colon = parse_palette_query("a: audit");
    assert_eq!(artifacts_colon.filter, PalettePrefixFilter::Artifacts);
    assert_eq!(artifacts_colon.terms, "audit");
    assert_eq!(artifacts_colon.filter.badge_label(), Some("a: Artifacts"));

    let artifacts_empty = parse_palette_query("A:");
    assert_eq!(artifacts_empty.filter, PalettePrefixFilter::Artifacts);
    assert_eq!(artifacts_empty.terms, "");

    let tickets = parse_palette_query("#102");
    assert_eq!(tickets.filter, PalettePrefixFilter::Tickets);
    assert_eq!(tickets.terms, "102");

    let sessions = parse_palette_query("@ devbox");
    assert_eq!(sessions.filter, PalettePrefixFilter::Sessions);
    assert_eq!(sessions.terms, "devbox");

    let leading_slash = parse_palette_query("/workspace/audit.html");
    assert_eq!(leading_slash.filter, PalettePrefixFilter::All);
    assert_eq!(leading_slash.terms, "/workspace/audit.html");

    let text = parse_palette_query("$ connection refused");
    assert_eq!(text.filter, PalettePrefixFilter::TerminalText);
    assert_eq!(text.terms, "connection refused");
    assert_eq!(text.filter.badge_label(), Some("$ Text"));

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
            PaletteCategory::Action,
            PaletteCategory::Action,
            PaletteCategory::Session,
            PaletteCategory::Session,
            PaletteCategory::Artifact,
        ],
        "empty query must prioritize Commands -> Sessions -> Artifacts and exclude Files and Tickets"
    );

    let slash_query = rank_palette_items("/", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        !slash_query
            .iter()
            .any(|entry| entry.item.category == PaletteCategory::File),
        "Cmd+K must never surface workspace File items even for leading-slash queries"
    );

    let tickets_only = rank_palette_items("#102", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(tickets_only.len(), 1);
    assert_eq!(tickets_only[0].item.id, "ticket:102");

    let sessions_only = rank_palette_items("@devbox", &items, DEFAULT_MAX_PALETTE_RESULTS);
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

    let s_prefix = rank_palette_items("s: devbox", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!s_prefix.is_empty());
    assert!(
        s_prefix
            .iter()
            .all(|entry| entry.item.category == PaletteCategory::Session)
    );
    assert_eq!(s_prefix[0].item.id, "session:2");

    let t_prefix = rank_palette_items("t: 102", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(t_prefix.len(), 1);
    assert_eq!(t_prefix[0].item.id, "ticket:102");

    let a_prefix = rank_palette_items("a:", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(a_prefix.len(), 1);
    assert_eq!(a_prefix[0].item.category, PaletteCategory::Artifact);

    let a_prefix_filtered = rank_palette_items("a: audit", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        a_prefix_filtered
            .iter()
            .all(|entry| entry.item.category == PaletteCategory::Artifact)
    );

    let cross_field = rank_palette_items("owo-mux working", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(cross_field.len(), 1);
    assert_eq!(cross_field[0].item.id, "session:1");
    assert!(!cross_field[0].title_matched_indices.is_empty());
    assert!(!cross_field[0].subtitle_matched_indices.is_empty());

    assert!(
        rank_palette_items("devbox sidebar", &items, DEFAULT_MAX_PALETTE_RESULTS)
            .iter()
            .all(|entry| entry.item.category != PaletteCategory::File),
        "workspace File items must never appear in Cmd+K search results"
    );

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

#[test]
fn palette_surfaces_reopen_history_and_attach_unattached_panes_in_search_and_sessions_prefix() {
    let mut items = sample_palette_items();
    let unattached = UnattachedPaneItem {
        host_id: HostId::new("mini"),
        tmux_pane_id: "%12".into(),
        tmux_window_id: "@4".into(),
        title: "cargo-bench".into(),
        working_directory: Some("/workspace/owo-mux".into()),
        current_command: Some("cargo".into()),
    };
    let closed_entry = SessionHistoryEntry {
        session_id: Some("s-8".into()),
        title: "Auth refactor".into(),
        host_id: HostId::new("mini"),
        working_directory: Some("/workspace/auth-service".into()),
        tmux_pane_id: Some("%8".into()),
        buddy_species: Some(BuddySpecies::Clack),
        buddy_icon: None,
        linked_ticket_id: None,
        agent_session_id: None,
        closed_at_ms: 1_700_000_000_000,
    };
    let attach_item = build_attach_pane_palette_item(0, &unattached);
    let reopen_item = build_reopen_session_palette_item(0, &closed_entry, 1_700_000_120_000);
    let tracker_action = PaletteItem {
        id: "action:session-tracker".into(),
        category: PaletteCategory::Action,
        title: "Session Tracker / History".into(),
        subtitle: "Browse and reopen closed or unattached Sessions".into(),
        keywords: "history reopen attach tracker".into(),
        shortcut: Some("⌘⇧S"),
        default_priority: 1,
        kind: PaletteItemKind::Action(PaletteActionKind::OpenSessionTracker),
    };

    assert_eq!(attach_item.title, "Attach: cargo-bench");
    assert_eq!(attach_item.category, PaletteCategory::Session);
    assert_eq!(reopen_item.title, "Reopen: Auth refactor");
    assert_eq!(reopen_item.category, PaletteCategory::History);

    items.push(attach_item);
    items.push(reopen_item);
    items.push(tracker_action);

    let empty = rank_palette_items("", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        !empty
            .iter()
            .any(|entry| entry.item.category == PaletteCategory::History),
        "empty default Cmd+K view should not flood with History entries"
    );
    assert!(
        empty
            .iter()
            .any(|entry| matches!(entry.item.kind, PaletteItemKind::AttachUnattachedPane(_))),
        "live unattached panes should remain discoverable under default Sessions"
    );

    let open_hits = rank_palette_items("open", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!open_hits.is_empty());
    assert_ne!(
        open_hits[0].item.category,
        PaletteCategory::History,
        "generic `open` query must rank live Actions/Artifacts ahead of `Reopen:` history entries"
    );

    let reopen_hits = rank_palette_items("reopen auth", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        reopen_hits.iter().any(|entry| matches!(
            &entry.item.kind,
            PaletteItemKind::ReopenSession(entry) if entry.title == "Auth refactor"
        )),
        "Cmd+K search must still surface matching History entries after higher-priority categories"
    );

    let scoped_reopen_hits =
        rank_palette_items("@ reopen auth", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!scoped_reopen_hits.is_empty());
    assert!(matches!(
        &scoped_reopen_hits[0].item.kind,
        PaletteItemKind::ReopenSession(entry) if entry.title == "Auth refactor"
    ));

    let attach_hits = rank_palette_items("attach bench", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        attach_hits.iter().any(|entry| matches!(
            &entry.item.kind,
            PaletteItemKind::AttachUnattachedPane(pane) if pane.tmux_pane_id == "%12"
        )),
        "Cmd+K search must surface matching unattached live panes"
    );

    let scoped_attach_hits =
        rank_palette_items("@ attach bench", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!scoped_attach_hits.is_empty());
    assert!(matches!(
        &scoped_attach_hits[0].item.kind,
        PaletteItemKind::AttachUnattachedPane(pane) if pane.tmux_pane_id == "%12"
    ));

    let sessions_prefix = rank_palette_items("@", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        sessions_prefix
            .iter()
            .any(|entry| matches!(entry.item.kind, PaletteItemKind::ReopenSession(_))),
        "@ Sessions filter should include previous closed sessions"
    );
    assert!(
        sessions_prefix
            .iter()
            .any(|entry| matches!(entry.item.kind, PaletteItemKind::AttachUnattachedPane(_))),
        "@ Sessions filter should include unattached live panes"
    );
}

#[test]
fn palette_input_state_supports_custom_cmd_shift_s_dismiss_chord_for_session_tracker() {
    let mut state = PaletteInputState::new();
    assert_eq!(
        state.handle_key_with_dismiss_chord("s", Some("S"), cmd_shift_mods(), 3, "s", true),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key_with_dismiss_chord("S", Some("S"), cmd_shift_mods(), 3, "s", true),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key_with_dismiss_chord("s", Some("s"), cmd_mods(), 3, "s", true),
        PaletteKeyAction::Consumed
    );
    assert_eq!(
        state.handle_key_with_dismiss_chord(
            "s",
            Some("S"),
            KeyModifiers {
                control: false,
                alt: true,
                shift: true,
                platform: true,
            },
            3,
            "s",
            true
        ),
        PaletteKeyAction::Consumed
    );
    assert_eq!(
        state.handle_key_with_dismiss_chord("q", Some("q"), cmd_mods(), 3, "s", true),
        PaletteKeyAction::PassThroughQuit
    );
    assert_eq!(
        state.handle_key_with_dismiss_chord("escape", None, plain_mods(), 3, "s", true),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key_with_dismiss_key("s", Some("s"), cmd_mods(), 3, "s"),
        PaletteKeyAction::Dismiss
    );
    assert_eq!(
        state.handle_key_with_dismiss_key("s", Some("S"), cmd_shift_mods(), 3, "s"),
        PaletteKeyAction::Consumed
    );
    assert_eq!(
        state.handle_key_with_dismiss_key("k", Some("k"), cmd_mods(), 3, "s"),
        PaletteKeyAction::Consumed
    );
    assert_eq!(
        state.handle_key_with_dismiss_key("escape", None, plain_mods(), 3, "s"),
        PaletteKeyAction::Dismiss
    );
}

fn ref_fold_char_lower(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn ref_basename_start(chars: &[char]) -> usize {
    chars
        .iter()
        .rposition(|&ch| ch == '/' || ch == '\\')
        .map_or(0, |sep| sep + 1)
}

fn ref_position_bonus(chars: &[char], j: usize, basename_start: usize) -> i64 {
    let mut bonus = 16i64;
    if j == 0 {
        bonus += 28;
    } else {
        let prev = chars[j - 1];
        let curr = chars[j];
        if prev == '/' || prev == '\\' {
            bonus += 32;
        } else if matches!(prev, '_' | '-' | '.' | ':' | ' ' | '\t') {
            bonus += 28;
        } else if prev.is_lowercase() && curr.is_uppercase() {
            bonus += 20;
        }
    }
    if basename_start > 0 {
        if j == basename_start {
            bonus += 36;
        } else if j > basename_start {
            bonus += 12;
        }
    }
    bonus
}

fn ref_finalize_score(
    raw_score: i64,
    indices: &[usize],
    token_len: usize,
    cand_len: usize,
    basename_start: usize,
) -> i64 {
    let mut score = raw_score;
    let is_contiguous = indices.windows(2).all(|p| p[1] == p[0] + 1);
    let first = indices.first().copied();
    if is_contiguous {
        if first == Some(0) {
            score += 48;
            if token_len == cand_len {
                score += 96;
            }
        } else if basename_start > 0 && first == Some(basename_start) {
            score += 48;
            if token_len == cand_len - basename_start {
                score += 96;
            }
        }
    }
    let len_penalty = ((cand_len as i64) / 4).min(12);
    (score - len_penalty).max(1)
}

fn ref_fuzzy_match_token(
    token: &[char],
    cand_chars: &[char],
    cand_lower: &[char],
    basename_start: usize,
) -> Option<(i64, Vec<usize>)> {
    if token.is_empty() {
        return Some((0, Vec::new()));
    }
    let m = token.len();
    let n = cand_lower.len();
    if m > n {
        return None;
    }
    let mut ti = 0usize;
    for &c in cand_lower {
        if c == token[ti] {
            ti += 1;
            if ti == m {
                break;
            }
        }
    }
    if ti != m {
        return None;
    }
    if m > 64 || n > 512 {
        let mut indices = Vec::with_capacity(m);
        let mut score = 0i64;
        let mut prev_pos: Option<usize> = None;
        let mut from = 0usize;
        for &needle in token {
            let rel = cand_lower[from..].iter().position(|&c| c == needle)?;
            let pos = from + rel;
            score += ref_position_bonus(cand_chars, pos, basename_start);
            if let Some(prev) = prev_pos {
                if pos == prev + 1 {
                    score += 32;
                } else {
                    let gap = (pos - prev - 1) as i64;
                    score -= 8 + (gap - 1);
                }
            } else {
                let lead = if basename_start > 0 && pos >= basename_start {
                    pos - basename_start
                } else {
                    pos
                };
                score -= (lead as i64).min(18);
            }
            indices.push(pos);
            prev_pos = Some(pos);
            from = pos + 1;
        }
        return Some((
            ref_finalize_score(score, &indices, m, n, basename_start),
            indices,
        ));
    }

    let neg_inf = i64::MIN / 4;
    let bonuses: Vec<i64> = (0..n)
        .map(|j| ref_position_bonus(cand_chars, j, basename_start))
        .collect();
    let mut match_score = vec![neg_inf; m * n];
    let mut open_gap_score = vec![neg_inf; m * n];
    let mut open_gap_pos = vec![0usize; m * n];
    let mut prev_match = vec![0usize; m * n];

    for j in 0..n {
        if cand_lower[j] == token[0] {
            let lead = if basename_start > 0 && j >= basename_start {
                j - basename_start
            } else {
                j
            };
            match_score[j] = bonuses[j] - (lead as i64).min(18);
        }
        if j > 0 {
            let mut gap_best = neg_inf;
            let mut gap_pos = 0usize;
            if open_gap_score[j - 1] > neg_inf / 2 {
                gap_best = open_gap_score[j - 1] - 1;
                gap_pos = open_gap_pos[j - 1];
            }
            if match_score[j - 1] > neg_inf / 2 {
                let start = match_score[j - 1] - 8;
                if start >= gap_best {
                    gap_best = start;
                    gap_pos = j - 1;
                }
            }
            open_gap_score[j] = gap_best;
            open_gap_pos[j] = gap_pos;
        }
    }

    for (i, &needle) in token.iter().enumerate().skip(1) {
        for j in i..n {
            let idx = i * n + j;
            if cand_lower[j] == needle {
                let mut best = neg_inf;
                let mut prev = 0usize;
                let consec = match_score[(i - 1) * n + (j - 1)];
                if consec > neg_inf / 2 {
                    best = consec + bonuses[j] + 32;
                    prev = j - 1;
                }
                let gap = open_gap_score[(i - 1) * n + (j - 1)];
                if gap > neg_inf / 2 {
                    let cand = gap + bonuses[j];
                    if cand > best {
                        best = cand;
                        prev = open_gap_pos[(i - 1) * n + (j - 1)];
                    }
                }
                if best > neg_inf / 2 {
                    match_score[idx] = best;
                    prev_match[idx] = prev;
                }
            }
            if j > i {
                let mut gap_best = neg_inf;
                let mut gap_pos = 0usize;
                if open_gap_score[idx - 1] > neg_inf / 2 {
                    gap_best = open_gap_score[idx - 1] - 1;
                    gap_pos = open_gap_pos[idx - 1];
                }
                if match_score[idx - 1] > neg_inf / 2 {
                    let start = match_score[idx - 1] - 8;
                    if start >= gap_best {
                        gap_best = start;
                        gap_pos = j - 1;
                    }
                }
                open_gap_score[idx] = gap_best;
                open_gap_pos[idx] = gap_pos;
            }
        }
    }

    let mut best_score = neg_inf;
    let mut best_pos = 0usize;
    for j in (m - 1)..n {
        let cell = match_score[(m - 1) * n + j];
        if cell > best_score {
            best_score = cell;
            best_pos = j;
        }
    }
    if best_score <= neg_inf / 2 {
        return None;
    }
    let mut indices = Vec::with_capacity(m);
    let mut cur = best_pos;
    for i in (0..m).rev() {
        indices.push(cur);
        if i > 0 {
            cur = prev_match[i * n + cur];
        }
    }
    indices.reverse();
    Some((
        ref_finalize_score(best_score, &indices, m, n, basename_start),
        indices,
    ))
}

fn ref_fuzzy_match(query: &str, candidate: &str) -> Option<(i64, Vec<usize>)> {
    let tokens: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|t| t.chars().map(ref_fold_char_lower).collect())
        .collect();
    if tokens.is_empty() {
        return Some((0, Vec::new()));
    }
    if candidate.is_empty() {
        return None;
    }
    let chars: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = chars.iter().copied().map(ref_fold_char_lower).collect();
    let basename = ref_basename_start(&chars);
    let mut total = 0i64;
    let mut indices = Vec::new();
    for token in &tokens {
        let (score, idxs) = ref_fuzzy_match_token(token, &chars, &lower, basename)?;
        total = total.saturating_add(score);
        indices.extend(idxs);
    }
    indices.sort_unstable();
    indices.dedup();
    Some((total, indices))
}

#[test]
fn unicode_non_ascii_chars_folding_to_ascii_are_only_u0130_and_u212a() {
    let mut folded_to_ascii = Vec::new();
    for ch in '\u{80}'..=char::MAX {
        if let Some(first) = ch.to_lowercase().next()
            && first.is_ascii()
        {
            folded_to_ascii.push((ch, first));
        }
    }
    assert_eq!(folded_to_ascii, vec![('\u{0130}', 'i'), ('\u{212A}', 'k')]);
}

#[test]
fn fuzzy_match_and_ranking_keep_exact_score_and_index_parity_across_ascii_and_unicode() {
    let long_ascii_512 = format!("{}target.rs", "dir/".repeat(125));
    let long_ascii_520 = format!("{}target.rs", "dir/".repeat(130));
    let candidates: [&str; 14] = [
        "",
        "sidebar.rs",
        "crates/owo-mux-core/src/palette.rs",
        "crates/owo-mux-app/src/panels/sidebar.rs",
        "src/my_side.rs",
        "CockpitShell",
        "a_01234567890123456789_a_b",
        "local · repo",
        "Breathing Moiré",
        "docs/i18n/İndex_notes.md",
        "physics/Kelvin_scale.rs",
        "日本語/パス/palette_設定.rs",
        &long_ascii_512,
        &long_ascii_520,
    ];
    let queries = [
        "",
        "   ",
        "p",
        "s",
        "side",
        "pal",
        "PALETTE.RS",
        "core pal rs",
        "cps",
        "ab",
        "repo",
        "moiré",
        "MOIRÉ",
        "index",
        "kelvin",
        "設定",
        "target",
        "zzzznomatch",
    ];

    for query in queries {
        for candidate in candidates {
            let actual = fuzzy_match(query, candidate).map(|m| (m.score, m.matched_indices));
            let expected = ref_fuzzy_match(query, candidate);
            assert_eq!(
                actual, expected,
                "parity mismatch for query={query:?} candidate={candidate:?}"
            );
        }
    }

    let mut items = Vec::new();
    for idx in 0..200 {
        let title = match idx {
            0 => "docs/i18n/İndex_notes.md".to_string(),
            1 => "physics/Kelvin_scale.rs".to_string(),
            2 => "docs/design/Breathing Moiré.md".to_string(),
            3 | 4 => "crates/core/src/tie_file.rs".to_string(),
            _ => format!(
                "crates/mod_{:02}/src/component_{:03}/palette_handler_{idx:03}.rs",
                idx % 12,
                idx % 25
            ),
        };
        items.push(PaletteItem {
            id: format!("artifact:local:{idx}"),
            category: PaletteCategory::Artifact,
            title: title.clone(),
            subtitle: "local · repo".into(),
            keywords: "artifact local".into(),
            shortcut: None,
            default_priority: if idx == 3 || idx == 4 { 7 } else { idx as u32 },
            kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                session_id: SessionId::new(1),
                dedup_key: format!("local:{idx}"),
            }),
        });
    }

    for query in [
        "p", "pal", "rs", "index", "kelvin", "moiré", "repo tie", "tie_file",
    ] {
        let ranked = rank_palette_items(query, &items, 25);
        let expected = ref_rank_palette_items(query, &items, 25);
        assert!(!ranked.is_empty(), "expected matches for {query:?}");
        let actual_summary: Vec<(&str, i64, &[usize], &[usize])> = ranked
            .iter()
            .map(|row| {
                (
                    row.item.id.as_str(),
                    row.score,
                    row.title_matched_indices.as_slice(),
                    row.subtitle_matched_indices.as_slice(),
                )
            })
            .collect();
        let expected_summary: Vec<(&str, i64, &[usize], &[usize])> = expected
            .iter()
            .map(|(idx, score, title_idx, sub_idx)| {
                (
                    items[*idx].id.as_str(),
                    *score,
                    title_idx.as_slice(),
                    sub_idx.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            actual_summary, expected_summary,
            "hoisted FuzzyScratch rank_palette_items diverged from reference for query={query:?}"
        );
    }

    let ties = rank_palette_items("tie_file", &items, 10);
    assert_eq!(ties.len(), 2);
    assert_eq!(ties[0].item.id, "artifact:local:3");
    assert_eq!(ties[1].item.id, "artifact:local:4");
    assert_eq!(ties[0].score, ties[1].score);
    assert_eq!(rank_palette_items("p", &items, 0).len(), 0);
}

fn ref_score_fields(
    tokens: &[Vec<char>],
    title: &str,
    subtitle: &str,
    keywords: &str,
) -> Option<(i64, Vec<usize>, Vec<usize>)> {
    let title_chars: Vec<char> = title.chars().collect();
    let title_lower: Vec<char> = title_chars
        .iter()
        .copied()
        .map(ref_fold_char_lower)
        .collect();
    let title_base = ref_basename_start(&title_chars);

    let sub_chars: Vec<char> = subtitle.chars().collect();
    let sub_lower: Vec<char> = sub_chars.iter().copied().map(ref_fold_char_lower).collect();
    let sub_base = ref_basename_start(&sub_chars);

    let kw_chars: Vec<char> = keywords.chars().collect();
    let kw_lower: Vec<char> = kw_chars.iter().copied().map(ref_fold_char_lower).collect();

    let mut total = 0i64;
    let mut title_indices = Vec::new();
    let mut subtitle_indices = Vec::new();
    for token in tokens {
        if !title.is_empty()
            && let Some((score, idxs)) =
                ref_fuzzy_match_token(token, &title_chars, &title_lower, title_base)
        {
            total = total.saturating_add(score).saturating_add(32);
            title_indices.extend(idxs);
            continue;
        }
        if !subtitle.is_empty()
            && let Some((score, idxs)) =
                ref_fuzzy_match_token(token, &sub_chars, &sub_lower, sub_base)
        {
            total = total.saturating_add((score / 2).max(1));
            subtitle_indices.extend(idxs);
            continue;
        }
        if !keywords.is_empty()
            && let Some((score, _)) = ref_fuzzy_match_token(token, &kw_chars, &kw_lower, 0)
        {
            total = total.saturating_add((score / 3).max(1));
            continue;
        }
        return None;
    }
    title_indices.sort_unstable();
    title_indices.dedup();
    subtitle_indices.sort_unstable();
    subtitle_indices.dedup();
    Some((total, title_indices, subtitle_indices))
}

fn ref_rank_palette_items(
    raw_query: &str,
    items: &[PaletteItem],
    max_results: usize,
) -> Vec<(usize, i64, Vec<usize>, Vec<usize>)> {
    let parsed = parse_palette_query(raw_query);
    let tokens: Vec<Vec<char>> = parsed
        .terms
        .split_whitespace()
        .map(|t| t.chars().map(ref_fold_char_lower).collect())
        .collect();
    let mut scored: Vec<(usize, i64, Vec<usize>, Vec<usize>)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| parsed.filter.matches_category(item.category))
        .filter_map(|(idx, item)| {
            let (mut score, title_idxs, sub_idxs) =
                ref_score_fields(&tokens, &item.title, &item.subtitle, &item.keywords)?;
            if item.category == PaletteCategory::History {
                score = score.saturating_sub(32).max(1);
            }
            Some((idx, score, title_idxs, sub_idxs))
        })
        .collect();
    scored.sort_by(|a, b| {
        let rank = |category: PaletteCategory| -> u8 {
            match category {
                PaletteCategory::Action => 0,
                PaletteCategory::Session => 1,
                PaletteCategory::Artifact => 2,
                PaletteCategory::Ticket => 3,
                PaletteCategory::History => 4,
                PaletteCategory::TerminalText => 5,
                PaletteCategory::File => 6,
            }
        };
        rank(items[a.0].category)
            .cmp(&rank(items[b.0].category))
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| {
                items[a.0]
                    .default_priority
                    .cmp(&items[b.0].default_priority)
            })
            .then_with(|| items[a.0].title.cmp(&items[b.0].title))
    });
    scored.truncate(max_results);
    scored
}

#[test]
fn terminal_snapshot_extraction_normalizes_skips_noise_dedups_most_recent_and_caps() {
    let raw = vec![
        "   ".to_string(),
        "a".to_string(),
        "a b".to_string(),
        "──────────────────────────".to_string(),
        "==========================".to_string(),
        "+-----+-----+-----+".to_string(),
        "⠋⠙⠹⠸⠼".to_string(),
        "$ > %".to_string(),
        format!("{}abc", "─".repeat(MAX_TERMINAL_SNAPSHOT_LINE_CHARS + 5)),
        "\x1b[31merror[E0308]:\x1b[0m   mismatched   types".to_string(),
        "older unique line".to_string(),
        "error[E0308]: mismatched types".to_string(),
        format!(
            "{}tail-beyond-cap",
            "x".repeat(MAX_TERMINAL_SNAPSHOT_LINE_CHARS + 20)
        ),
        "é".repeat(MAX_TERMINAL_SNAPSHOT_LINE_CHARS + 10),
    ];

    let extracted = extract_terminal_snapshot_lines_from_raw(&raw, 10);
    assert_eq!(extracted.len(), 4);
    assert_eq!(
        extracted[0].chars().count(),
        MAX_TERMINAL_SNAPSHOT_LINE_CHARS,
        "UTF-8 long line must cap cleanly at MAX_TERMINAL_SNAPSHOT_LINE_CHARS without panic"
    );
    assert_eq!(
        extracted[1].chars().count(),
        MAX_TERMINAL_SNAPSHOT_LINE_CHARS,
        "ASCII long line must cap cleanly at MAX_TERMINAL_SNAPSHOT_LINE_CHARS"
    );
    assert_eq!(
        extracted[2], "error[E0308]: mismatched types",
        "dedup must keep the most recent occurrence ahead of older unique lines"
    );
    assert_eq!(extracted[3], "older unique line");

    let capped_exact = extract_terminal_snapshot_lines_from_raw(&raw, 2);
    assert_eq!(capped_exact.len(), 2);
    assert_eq!(capped_exact[0], extracted[0]);
    assert_eq!(capped_exact[1], extracted[1]);

    assert!(extract_terminal_snapshot_lines_from_raw(&raw, 0).is_empty());

    let mut snapshot = TerminalSnapshot::blank(12, 4);
    let write_row = |snap: &mut TerminalSnapshot, row: usize, text: &str, wrapped: bool| {
        if let Some(cells) = snap.row_cells_mut(row) {
            for (col, ch) in text.chars().enumerate() {
                if let Some(cell) = cells.get_mut(col) {
                    *cell = TerminalCell::from_char(ch, TerminalCellStyle::default(), 1);
                }
            }
        }
        if let Some(meta) = snap.row_meta.get_mut(row) {
            meta.wrapped = wrapped;
        }
    };
    write_row(&mut snapshot, 0, "hello-world-", true);
    write_row(&mut snapshot, 1, "branch-220", false);
    write_row(&mut snapshot, 2, "────────────", false);
    write_row(&mut snapshot, 3, "cargo test", false);

    let from_snapshot =
        extract_terminal_snapshot_palette_lines(&snapshot, MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION);
    assert_eq!(
        from_snapshot,
        vec![
            "cargo test".to_string(),
            "hello-world-branch-220".to_string()
        ],
        "soft-wrapped rows must join into one searchable line and skip border chrome"
    );
}

#[test]
fn build_terminal_text_palette_items_caps_fairly_and_ranks_with_empty_query_gating() {
    let mut items = sample_palette_items();
    let sessions = vec![
        SessionTerminalTextSnapshot {
            session_id: SessionId::new(1),
            session_title: "owo-mux main".into(),
            host_label: "local".into(),
            raw_lines: vec![
                "running 42 tests".into(),
                "error[E0308]: mismatched types in palette.rs".into(),
                "git checkout cde/220-cmd-k-terminal-text-snapshots".into(),
            ],
        },
        SessionTerminalTextSnapshot {
            session_id: SessionId::new(2),
            session_title: "devbox worker".into(),
            host_label: "devbox".into(),
            raw_lines: vec![
                "New Session".into(),
                "dial tcp 10.0.0.5:5432: connection refused".into(),
                "PR #220 ready for review".into(),
            ],
        },
    ];

    let text_items = build_terminal_text_palette_items(
        &sessions,
        MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION,
        MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS,
    );
    assert_eq!(text_items.len(), 6);
    assert!(
        text_items
            .iter()
            .all(|item| item.category == PaletteCategory::TerminalText)
    );
    assert_eq!(text_items[0].category.label(), "Text");
    assert_eq!(text_items[0].subtitle, "owo-mux main · local");
    assert_eq!(
        text_items[0].kind,
        PaletteItemKind::TerminalText {
            session_id: SessionId::new(1)
        }
    );

    items.extend(text_items);

    let empty_all = rank_palette_items("", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(
        !empty_all
            .iter()
            .any(|entry| entry.item.category == PaletteCategory::TerminalText),
        "empty query in All mode must hide TerminalText so Sessions and Quick Actions stay clean"
    );

    let empty_text_filter = rank_palette_items("$", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(empty_text_filter.len(), 6);
    assert!(
        empty_text_filter
            .iter()
            .all(|entry| entry.item.category == PaletteCategory::TerminalText),
        "$ filter with empty terms must list only TerminalText snapshots"
    );

    let exact_action_beats_text =
        rank_palette_items("New Session", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!exact_action_beats_text.is_empty());
    assert_eq!(
        exact_action_beats_text[0].item.category,
        PaletteCategory::Action,
        "exact Action title must outrank an identical TerminalText line"
    );

    let error_hits = rank_palette_items("connection refused", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!error_hits.is_empty());
    assert_eq!(error_hits[0].item.category, PaletteCategory::TerminalText);
    assert_eq!(
        error_hits[0].item.kind,
        PaletteItemKind::TerminalText {
            session_id: SessionId::new(2)
        }
    );
    assert_eq!(error_hits[0].item.subtitle, "devbox worker · devbox");
    assert!(!error_hits[0].title_matched_indices.is_empty());

    let cross_field = rank_palette_items("devbox #220", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert!(!cross_field.is_empty());
    assert_eq!(
        cross_field[0].item.kind,
        PaletteItemKind::TerminalText {
            session_id: SessionId::new(2)
        }
    );
    assert!(!cross_field[0].title_matched_indices.is_empty());
    assert!(!cross_field[0].subtitle_matched_indices.is_empty());

    let filtered_text = rank_palette_items("$ E0308", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(filtered_text.len(), 1);
    assert_eq!(
        filtered_text[0].item.kind,
        PaletteItemKind::TerminalText {
            session_id: SessionId::new(1)
        }
    );

    let many_sessions: Vec<SessionTerminalTextSnapshot> = (1..=4)
        .map(|idx| SessionTerminalTextSnapshot {
            session_id: SessionId::new(idx),
            session_title: format!("Session {idx}"),
            host_label: "local".into(),
            raw_lines: (0..10)
                .map(|line| format!("s{idx}-output-line-{line}"))
                .collect(),
        })
        .collect();
    let capped = build_terminal_text_palette_items(&many_sessions, 10, 8);
    assert_eq!(capped.len(), 8);
    for idx in 1..=4 {
        let count = capped
            .iter()
            .filter(|item| {
                item.kind
                    == PaletteItemKind::TerminalText {
                        session_id: SessionId::new(idx),
                    }
            })
            .count();
        assert_eq!(
            count, 2,
            "fair total cap must allocate evenly so every open Session keeps its most recent lines"
        );
    }
}

#[test]
fn rank_palette_items_strictly_prioritizes_commands_sessions_artifacts_and_excludes_files() {
    let items = vec![
        PaletteItem {
            id: "file:exact".into(),
            category: PaletteCategory::File,
            title: "audit".into(),
            subtitle: "local · repo".into(),
            keywords: "file audit".into(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::File {
                host_id: HostId::new("local"),
                root_dir: "/workspace/repo".into(),
                relative_path: "audit".into(),
                is_remote: false,
            },
        },
        PaletteItem {
            id: "term:exact".into(),
            category: PaletteCategory::TerminalText,
            title: "audit".into(),
            subtitle: "Session 1 · local".into(),
            keywords: "terminal text".into(),
            shortcut: None,
            default_priority: 30_000,
            kind: PaletteItemKind::TerminalText {
                session_id: SessionId::new(1),
            },
        },
        PaletteItem {
            id: "history:exact".into(),
            category: PaletteCategory::History,
            title: "audit".into(),
            subtitle: "local · 1m ago".into(),
            keywords: "reopen".into(),
            shortcut: None,
            default_priority: 20_000,
            kind: PaletteItemKind::ReopenSession(SessionHistoryEntry {
                session_id: Some("s-9".into()),
                title: "audit".into(),
                host_id: HostId::new("local"),
                working_directory: Some("/workspace/repo".into()),
                tmux_pane_id: None,
                buddy_species: None,
                buddy_icon: None,
                linked_ticket_id: None,
                agent_session_id: None,
                closed_at_ms: 1_700_000_000_000,
            }),
        },
        PaletteItem {
            id: "ticket:exact".into(),
            category: PaletteCategory::Ticket,
            title: "audit".into(),
            subtitle: "owo-workshop/owo-mux · ready".into(),
            keywords: "ticket".into(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::Ticket {
                ticket_id: TicketId::new("owo-workshop/owo-mux#312"),
                linked_session_id: None,
            },
        },
        PaletteItem {
            id: "artifact:weak".into(),
            category: PaletteCategory::Artifact,
            title: "Quarterly Audit Overview".into(),
            subtitle: "local · /workspace/docs/quarterly-audit.html".into(),
            keywords: "artifact html".into(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                session_id: SessionId::new(1),
                dedup_key: "file:/workspace/docs/quarterly-audit.html".into(),
            }),
        },
        PaletteItem {
            id: "artifact:exact".into(),
            category: PaletteCategory::Artifact,
            title: "audit".into(),
            subtitle: "local · /workspace/docs/audit.html".into(),
            keywords: "artifact html".into(),
            shortcut: None,
            default_priority: 1,
            kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                session_id: SessionId::new(1),
                dedup_key: "file:/workspace/docs/audit.html".into(),
            }),
        },
        PaletteItem {
            id: "session:weak".into(),
            category: PaletteCategory::Session,
            title: "release audit runner".into(),
            subtitle: "local · working".into(),
            keywords: "session".into(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::Session {
                session_id: SessionId::new(2),
                status: SessionStatus::Running,
                is_active: false,
            },
        },
        PaletteItem {
            id: "session:exact".into(),
            category: PaletteCategory::Session,
            title: "audit".into(),
            subtitle: "local · working".into(),
            keywords: "session".into(),
            shortcut: None,
            default_priority: 1,
            kind: PaletteItemKind::Session {
                session_id: SessionId::new(1),
                status: SessionStatus::Running,
                is_active: true,
            },
        },
        PaletteItem {
            id: "action:keyword".into(),
            category: PaletteCategory::Action,
            title: "Reset Panel Layout".into(),
            subtitle: "Restore default panels".into(),
            keywords: "layout audit".into(),
            shortcut: None,
            default_priority: 2,
            kind: PaletteItemKind::Action(PaletteActionKind::ResetLayout),
        },
        PaletteItem {
            id: "action:title".into(),
            category: PaletteCategory::Action,
            title: "Audit Diagnostics".into(),
            subtitle: "Quick Action".into(),
            keywords: "diagnostics".into(),
            shortcut: None,
            default_priority: 1,
            kind: PaletteItemKind::Action(PaletteActionKind::RefreshTickets),
        },
    ];

    let empty = rank_palette_items("", &items, DEFAULT_MAX_PALETTE_RESULTS);
    let empty_ids: Vec<&str> = empty.iter().map(|entry| entry.item.id.as_str()).collect();
    assert_eq!(
        empty_ids,
        vec![
            "action:title",
            "action:keyword",
            "session:weak",
            "session:exact",
            "artifact:weak",
            "artifact:exact",
        ],
        "empty query must surface Action -> Session -> Artifact ordered by default_priority and exclude File/Ticket/History/TerminalText"
    );

    let search = rank_palette_items("audit", &items, DEFAULT_MAX_PALETTE_RESULTS);
    let search_ids: Vec<&str> = search.iter().map(|entry| entry.item.id.as_str()).collect();
    assert_eq!(
        search_ids,
        vec![
            "action:title",
            "action:keyword",
            "session:exact",
            "session:weak",
            "artifact:exact",
            "artifact:weak",
            "ticket:exact",
            "history:exact",
            "term:exact",
        ],
        "non-empty search must rank strictly by category priority tier (Action -> Session -> Artifact -> Ticket -> History -> TerminalText), sort by fuzzy score inside each tier, and exclude File"
    );

    let path_search = rank_palette_items(
        "/workspace/docs/audit.html",
        &items,
        DEFAULT_MAX_PALETTE_RESULTS,
    );
    assert_eq!(path_search.len(), 2);
    assert_eq!(path_search[0].item.id, "artifact:exact");
    assert_eq!(path_search[1].item.id, "artifact:weak");
    assert!(
        path_search
            .iter()
            .all(|entry| entry.item.category != PaletteCategory::File)
    );
}

#[test]
fn palette_ranks_toggle_debug_mode_action_on_debug_query() {
    let items = vec![
        PaletteItem {
            id: "action:reset-layout".into(),
            category: PaletteCategory::Action,
            title: "Reset Panel Layout".into(),
            subtitle: "Restore default panels".into(),
            keywords: "layout reset".into(),
            shortcut: Some("⌘⇧0"),
            default_priority: 1,
            kind: PaletteItemKind::Action(PaletteActionKind::ResetLayout),
        },
        PaletteItem {
            id: "action:toggle-debug-mode".into(),
            category: PaletteCategory::Action,
            title: "Toggle Debug Mode".into(),
            subtitle: "Currently Off · Unlocks F3 performance HUD & benchmarks".into(),
            keywords: "debug mode developer hud f3 performance benchmark diagnostics".into(),
            shortcut: None,
            default_priority: 2,
            kind: PaletteItemKind::Action(PaletteActionKind::ToggleDebugMode),
        },
    ];

    let ranked = rank_palette_items("debug", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].item.id, "action:toggle-debug-mode");
    assert_eq!(
        ranked[0].item.kind,
        PaletteItemKind::Action(PaletteActionKind::ToggleDebugMode)
    );
}

#[test]
fn palette_ranks_open_settings_and_ui_surface_actions() {
    let items = vec![
        PaletteItem {
            id: "action:open-settings".into(),
            category: PaletteCategory::Action,
            title: "Open Settings".into(),
            subtitle: "Open OwO Mux Settings inside Center Stage".into(),
            keywords: "settings preferences config mux owo ui".into(),
            shortcut: Some("⌘,"),
            default_priority: 1,
            kind: PaletteItemKind::Action(PaletteActionKind::OpenSettings),
        },
        PaletteItem {
            id: "action:open-ui-speak".into(),
            category: PaletteCategory::Action,
            title: "Open OwO Speak".into(),
            subtitle: "Open OwO Speak inside Center Stage (owo-ui://speak/)".into(),
            keywords: "speak dictation voice owo ui".into(),
            shortcut: None,
            default_priority: 2,
            kind: PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(
                owo_mux_core::OwOUiSurface::Speak,
            )),
        },
    ];

    let settings_ranked = rank_palette_items("settings", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(settings_ranked.len(), 1);
    assert_eq!(
        settings_ranked[0].item.kind,
        PaletteItemKind::Action(PaletteActionKind::OpenSettings)
    );

    let speak_ranked = rank_palette_items("speak", &items, DEFAULT_MAX_PALETTE_RESULTS);
    assert_eq!(speak_ranked.len(), 1);
    assert_eq!(
        speak_ranked[0].item.kind,
        PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(
            owo_mux_core::OwOUiSurface::Speak
        ))
    );
}
