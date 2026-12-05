#![cfg(feature = "sim")]

use owo_mux_core::{
    AnchoredSelection, CellGlyph, CockpitRuntime, CoreError, Host, HostId,
    MAX_OSC52_CLIPBOARD_BYTES, SimSessionBackend, SimTerminalBackend, SmartCopyTarget,
    TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle, TerminalCursor,
    TerminalEvent, TerminalGridGeometry, TerminalLinkRowSpan, TerminalLinkSpan, TerminalPalette,
    TerminalRowMeta, TerminalScroll, TerminalScrollback, TerminalScrollbackPoint,
    TerminalSelection, TerminalSelectionMode, TerminalSize, TerminalSnapshot,
    extract_logical_line_at, extract_openable_url_span_at, extract_selected_text,
    extract_smart_target_at, extract_word_at, hit_test_terminal_cell, is_safe_openable_url,
    resolve_cmd_hover_link, resolve_smart_copy_target,
};

fn make_snapshot_from_rows(rows: Vec<(&str, bool)>, cols: usize) -> TerminalSnapshot {
    let row_count = rows.len();
    let mut cells = Vec::with_capacity(row_count * cols);
    let mut row_meta = Vec::with_capacity(row_count);
    for (text, wrapped) in rows {
        let mut pushed = 0usize;
        for ch in text.chars() {
            if pushed >= cols {
                break;
            }
            cells.push(TerminalCell::from_char(ch, TerminalCellStyle::default(), 1));
            pushed += 1;
        }
        while pushed < cols {
            cells.push(TerminalCell::blank());
            pushed += 1;
        }
        row_meta.push(TerminalRowMeta {
            wrapped,
            ..TerminalRowMeta::default()
        });
    }

    TerminalSnapshot {
        cols: cols as u16,
        rows: row_count as u16,
        cells,
        row_meta,
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: TerminalScrollback::default(),
    }
}

fn encode_base64_for_test(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(char::from(TABLE[usize::from(b0 >> 2)]));
        out.push(char::from(
            TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))],
        ));
        if chunk.len() > 1 {
            out.push(char::from(
                TABLE[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))],
            ));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[usize::from(b2 & 0x3F)]));
        } else {
            out.push('=');
        }
    }
    out
}

#[test]
fn hit_test_terminal_cell_maps_pixels_with_origin_padding_and_clamps_edges() {
    let geometry = TerminalGridGeometry::with_uniform_padding(100.0, 50.0, 10.0, 8.0, 19.0, 10, 4);
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, geometry),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(117.9, 78.9, geometry),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(118.0, 79.0, geometry),
        Some(TerminalCellPoint { col: 1, row: 1 })
    );

    assert_eq!(
        hit_test_terminal_cell(0.0, 0.0, geometry),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(999.0, 999.0, geometry),
        Some(TerminalCellPoint { col: 9, row: 3 })
    );

    assert_eq!(hit_test_terminal_cell(f32::NAN, 60.0, geometry), None);
    assert_eq!(
        hit_test_terminal_cell(
            110.0,
            60.0,
            TerminalGridGeometry {
                cell_width_px: 0.0,
                ..geometry
            }
        ),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(
            110.0,
            60.0,
            TerminalGridGeometry {
                line_height_px: -1.0,
                ..geometry
            }
        ),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(
            110.0,
            60.0,
            TerminalGridGeometry {
                cols: 0,
                ..geometry
            }
        ),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(
            110.0,
            60.0,
            TerminalGridGeometry {
                rows: 0,
                ..geometry
            }
        ),
        None
    );
}

#[test]
fn character_selection_handles_forward_backward_and_multiline_ranges() {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("hello world", false),
            ("", false),
            ("rust terminal", false),
        ],
        16,
    );

    let forward = TerminalSelection::new(
        TerminalCellPoint { col: 6, row: 0 },
        TerminalCellPoint { col: 10, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &forward), "world");

    let backward = TerminalSelection::new(
        TerminalCellPoint { col: 10, row: 0 },
        TerminalCellPoint { col: 6, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &backward), "world");

    let upward = TerminalSelection::new(
        TerminalCellPoint { col: 3, row: 2 },
        TerminalCellPoint { col: 6, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &upward), "world\n\nrust");
}

#[test]
fn word_selection_expands_paths_urls_delimiters_and_soft_wrapped_words() {
    let snapshot =
        make_snapshot_from_rows(vec![("see (crates/core/src/lib.rs:42), ok", false)], 36);

    let path_sel = TerminalSelection::new(
        TerminalCellPoint { col: 12, row: 0 },
        TerminalCellPoint { col: 12, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(
        extract_selected_text(&snapshot, &path_sel),
        "crates/core/src/lib.rs:42"
    );

    let delim_sel = TerminalSelection::new(
        TerminalCellPoint { col: 4, row: 0 },
        TerminalCellPoint { col: 4, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(extract_selected_text(&snapshot, &delim_sel), "(");

    let wrapped_snapshot = make_snapshot_from_rows(
        vec![("go https://exam", true), ("ple.com/x?a=1 ok", false)],
        15,
    );
    let url_sel = TerminalSelection::new(
        TerminalCellPoint { col: 5, row: 0 },
        TerminalCellPoint { col: 5, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(
        extract_selected_text(&wrapped_snapshot, &url_sel),
        "https://example.com/x?a=1"
    );

    let multi_word = TerminalSelection::new(
        TerminalCellPoint { col: 1, row: 0 },
        TerminalCellPoint { col: 10, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(
        extract_selected_text(&snapshot, &multi_word),
        "see (crates/core/src/lib.rs:42"
    );
}

#[test]
fn line_selection_spans_contiguous_soft_wrapped_rows_and_shift_click_extends_both_directions() {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("first hard", false),
            ("alpha beta", true),
            (" gamma del", true),
            ("ta end", false),
            ("last line", false),
        ],
        10,
    );

    for row in 1..=3 {
        let line_sel = TerminalSelection::new(
            TerminalCellPoint { col: 2, row },
            TerminalCellPoint { col: 2, row },
            TerminalSelectionMode::Line,
        );
        assert_eq!(
            line_sel.normalized_bounds(&snapshot),
            Some((
                TerminalCellPoint { col: 0, row: 1 },
                TerminalCellPoint { col: 9, row: 3 },
            ))
        );
        assert_eq!(
            extract_selected_text(&snapshot, &line_sel),
            "alpha beta gamma delta end"
        );
    }

    let base = TerminalSelection::new(
        TerminalCellPoint { col: 6, row: 0 },
        TerminalCellPoint { col: 9, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &base), "hard");

    let extended_backward = base.extend_to(TerminalCellPoint { col: 0, row: 0 });
    assert_eq!(
        extract_selected_text(&snapshot, &extended_backward),
        "first h"
    );

    let extended_forward = base.extend_to(TerminalCellPoint { col: 4, row: 2 });
    assert_eq!(
        extract_selected_text(&snapshot, &extended_forward),
        "hard\nalpha beta gamm"
    );
}

#[test]
fn selection_handles_wide_cjk_spacer_head_invisible_cells_and_select_all() {
    let mut cells = vec![
        TerminalCell::from_char('h', TerminalCellStyle::default(), 1),
        TerminalCell::from_char('i', TerminalCellStyle::default(), 1),
        TerminalCell::from_char('漢', TerminalCellStyle::default(), 2),
        TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: TerminalCellStyle::default(),
            display_width: 0,
            ..TerminalCell::blank()
        },
        TerminalCell::from_char('a', TerminalCellStyle::default(), 1),
        TerminalCell::from_char(
            's',
            TerminalCellStyle {
                invisible: true,
                ..TerminalCellStyle::default()
            },
            1,
        ),
        TerminalCell::from_char('z', TerminalCellStyle::default(), 1),
        TerminalCell::blank(),
    ];
    cells.extend(std::iter::repeat_n(TerminalCell::blank(), 16));
    let snapshot = TerminalSnapshot {
        cols: 8,
        rows: 3,
        cells,
        row_meta: vec![TerminalRowMeta::default(); 3],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };

    let from_spacer = TerminalSelection::new(
        TerminalCellPoint { col: 3, row: 0 },
        TerminalCellPoint { col: 4, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(from_spacer.row_col_range(&snapshot, 0), Some((2, 4)));
    assert_eq!(extract_selected_text(&snapshot, &from_spacer), "漢a");

    let to_lead = TerminalSelection::new(
        TerminalCellPoint { col: 0, row: 0 },
        TerminalCellPoint { col: 2, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(to_lead.row_col_range(&snapshot, 0), Some((0, 3)));
    assert_eq!(extract_selected_text(&snapshot, &to_lead), "hi漢");

    let all = TerminalSelection::select_all(&snapshot);
    assert!(all.is_some());
    if let Some(sel) = all {
        assert_eq!(sel.row_col_range(&snapshot, 0), Some((0, 7)));
        assert_eq!(sel.row_col_range(&snapshot, 2), Some((0, 7)));
        assert_eq!(extract_selected_text(&snapshot, &sel), "hi漢a z");
    }

    let spacer_head_snapshot = TerminalSnapshot {
        cols: 4,
        rows: 2,
        cells: vec![
            TerminalCell::from_char('a', TerminalCellStyle::default(), 1),
            TerminalCell::from_char('b', TerminalCellStyle::default(), 1),
            TerminalCell::from_char('c', TerminalCellStyle::default(), 1),
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle::default(),
                display_width: 0,
                ..TerminalCell::blank()
            },
            TerminalCell::from_char('漢', TerminalCellStyle::default(), 2),
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle::default(),
                display_width: 0,
                ..TerminalCell::blank()
            },
            TerminalCell::blank(),
            TerminalCell::blank(),
        ],
        row_meta: vec![
            TerminalRowMeta {
                wrapped: true,
                ..TerminalRowMeta::default()
            },
            TerminalRowMeta::default(),
        ],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };
    let word_on_spacer_head = TerminalSelection::new(
        TerminalCellPoint { col: 3, row: 0 },
        TerminalCellPoint { col: 3, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(
        extract_selected_text(&spacer_head_snapshot, &word_on_spacer_head),
        "abc漢"
    );
}

#[test]
fn sim_terminal_backend_tracks_soft_wrap_and_enforces_write_only_osc52_bounds()
-> Result<(), CoreError> {
    let size = TerminalSize::new(6, 4, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    terminal.feed_bytes(b"abcdefghij\r\n123456\r\nok")?;
    let snapshot = terminal.snapshot()?;
    assert!(snapshot.row_meta[0].wrapped);
    assert!(!snapshot.row_meta[1].wrapped);
    assert!(!snapshot.row_meta[2].wrapped);

    let all = TerminalSelection::select_all(&snapshot);
    assert!(all.is_some());
    if let Some(sel) = all {
        assert_eq!(
            extract_selected_text(&snapshot, &sel),
            "abcdefghij\n123456\nok"
        );
    }

    let exact_limit_text = "x".repeat(MAX_OSC52_CLIPBOARD_BYTES);
    let exact_limit_seq = format!(
        "\x1b]52;c;{}\x07",
        encode_base64_for_test(exact_limit_text.as_bytes())
    );
    terminal.feed_bytes(exact_limit_seq.as_bytes())?;
    assert_eq!(
        terminal.drain_events(),
        vec![TerminalEvent::ClipboardWrite(exact_limit_text)]
    );

    let over_limit_text = "y".repeat(MAX_OSC52_CLIPBOARD_BYTES + 1);
    let over_limit_seq = format!(
        "\x1b]52;c;{}\x07",
        encode_base64_for_test(over_limit_text.as_bytes())
    );
    terminal.feed_bytes(over_limit_seq.as_bytes())?;
    assert!(terminal.drain_events().is_empty());

    terminal.feed_bytes(b"\x1b]52;c;AA=\x07\x1b]52;c;?\x07\x1b]52;;?\x1b\\")?;
    assert!(terminal.drain_events().is_empty());

    terminal.resize(TerminalSize::new(6, 1, 8, 16)?)?;
    assert!(!terminal.snapshot()?.row_meta[0].wrapped);

    Ok(())
}

#[test]
fn flat_snapshot_inlines_scalars_interns_clusters_and_compacts_overwritten_graphemes() {
    let mut snapshot = TerminalSnapshot::blank(4, 2);
    let ascii = snapshot.intern_grapheme("A");
    assert_eq!(ascii.inline_char(), Some('A'));
    assert!(!ascii.is_grapheme_cluster());
    assert!(snapshot.graphemes.is_empty());

    assert_eq!(snapshot.intern_grapheme(" "), CellGlyph::EMPTY);
    assert_eq!(snapshot.intern_grapheme(""), CellGlyph::EMPTY);

    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let accent = "e\u{0301}";
    let g0 = snapshot.intern_grapheme(family);
    let g1 = snapshot.intern_grapheme(accent);
    assert!(g0.is_grapheme_cluster());
    assert!(g1.is_grapheme_cluster());
    assert_eq!(snapshot.graphemes.len(), 2);

    if let Some(row0) = snapshot.row_cells_mut(0) {
        row0[0] = TerminalCell {
            glyph: g0,
            style: TerminalCellStyle::default(),
            display_width: 2,
            ..TerminalCell::blank()
        };
        row0[1] = TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: TerminalCellStyle::default(),
            display_width: 0,
            ..TerminalCell::blank()
        };
    }
    snapshot.row_meta[0].has_graphemes = true;
    if let Some(row1) = snapshot.row_cells_mut(1) {
        row1[0] = TerminalCell {
            glyph: g1,
            style: TerminalCellStyle::default(),
            display_width: 1,
            ..TerminalCell::blank()
        };
    }
    snapshot.row_meta[1].has_graphemes = true;
    assert_eq!(snapshot.row_text_trimmed(0), family);
    assert_eq!(snapshot.row_text_trimmed(1), accent);

    if let Some(row0) = snapshot.row_cells_mut(0) {
        row0.fill(TerminalCell::blank());
    }
    snapshot.compact_graphemes();
    assert!(!snapshot.row_meta[0].has_graphemes);
    assert!(snapshot.row_meta[1].has_graphemes);
    assert_eq!(snapshot.graphemes.len(), 1);
    assert_eq!(snapshot.row_text_trimmed(1), accent);
}

#[test]
fn cockpit_runtime_only_accepts_osc52_clipboard_writes_from_effectively_focused_session()
-> Result<(), CoreError> {
    let host = Host::local(HostId::new("local"), "Local");
    let size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(host, SimSessionBackend::new(), size, |sz| {
        Ok(SimTerminalBackend::new(sz))
    });

    let session_a = runtime.spawn_local_session("shell 1".into(), None)?;
    let session_b = runtime.spawn_local_session("shell 2".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(session_b));

    let bg_osc = format!(
        "\x1b]52;c;{}\x07",
        encode_base64_for_test(b"background-secret")
    );
    runtime
        .session_backend_mut()
        .push_output(session_a, bg_osc.into_bytes())?;
    runtime.pump_events_at(100)?;
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    runtime.set_window_focused(false)?;
    let blurred_osc = format!(
        "\x1b]52;c;{}\x07",
        encode_base64_for_test(b"unfocused-copy")
    );
    runtime
        .session_backend_mut()
        .push_output(session_b, blurred_osc.into_bytes())?;
    runtime.pump_events_at(150)?;
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    runtime.set_window_focused(true)?;
    let fg_osc = format!("\x1b]52;c;{}\x1b\\", encode_base64_for_test(b"active-copy"));
    runtime
        .session_backend_mut()
        .push_output(session_b, fg_osc.into_bytes())?;
    runtime.pump_events_at(200)?;
    assert_eq!(
        runtime.take_pending_clipboard_write().as_deref(),
        Some("active-copy")
    );
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    let stale_osc = format!("\x1b]52;c;{}\x07", encode_base64_for_test(b"stale-copy"));
    runtime
        .session_backend_mut()
        .push_output(session_b, stale_osc.into_bytes())?;
    runtime.pump_events_at(250)?;
    runtime.focus_session(session_a)?;
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    Ok(())
}

#[test]
fn smart_copy_extractors_extract_word_and_logical_line_across_soft_wraps_and_bounds() {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("alpha beta", true),
            (" gamma_42 ", false),
            ("", false),
            ("hi   ok", false),
        ],
        10,
    );

    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 1, row: 0 }).as_deref(),
        Some("alpha")
    );
    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 3, row: 1 }).as_deref(),
        Some("gamma_42")
    );
    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 3, row: 3 }),
        None
    );
    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 0, row: 2 }),
        None
    );
    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 99, row: 0 }),
        None
    );
    assert_eq!(
        extract_word_at(&snapshot, TerminalCellPoint { col: 0, row: 99 }),
        None
    );

    assert_eq!(
        extract_logical_line_at(&snapshot, TerminalCellPoint { col: 0, row: 0 }).as_deref(),
        Some("alpha beta gamma_42")
    );
    assert_eq!(
        extract_logical_line_at(&snapshot, TerminalCellPoint { col: 5, row: 1 }).as_deref(),
        Some("alpha beta gamma_42")
    );
    assert_eq!(
        extract_logical_line_at(&snapshot, TerminalCellPoint { col: 0, row: 2 }),
        None
    );
    assert_eq!(
        extract_logical_line_at(&snapshot, TerminalCellPoint { col: 0, row: 99 }),
        None
    );

    let wrapped_word_snapshot =
        make_snapshot_from_rows(vec![("ok alpha_w", true), ("rap_42 end", false)], 10);
    assert_eq!(
        extract_word_at(&wrapped_word_snapshot, TerminalCellPoint { col: 5, row: 0 }).as_deref(),
        Some("alpha_wrap_42")
    );
    assert_eq!(
        extract_word_at(&wrapped_word_snapshot, TerminalCellPoint { col: 2, row: 1 }).as_deref(),
        Some("alpha_wrap_42")
    );

    let cjk_snapshot = TerminalSnapshot {
        cols: 6,
        rows: 1,
        cells: vec![
            TerminalCell {
                glyph: CellGlyph::from_char('a'),
                style: TerminalCellStyle::default(),
                display_width: 1,
                ..TerminalCell::blank()
            },
            TerminalCell {
                glyph: CellGlyph::from_char('漢'),
                style: TerminalCellStyle::default(),
                display_width: 2,
                ..TerminalCell::blank()
            },
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle::default(),
                display_width: 0,
                ..TerminalCell::blank()
            },
            TerminalCell {
                glyph: CellGlyph::from_char('z'),
                style: TerminalCellStyle::default(),
                display_width: 1,
                ..TerminalCell::blank()
            },
            TerminalCell::blank(),
            TerminalCell::blank(),
        ],
        row_meta: vec![TerminalRowMeta::default()],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };
    assert_eq!(
        extract_word_at(&cjk_snapshot, TerminalCellPoint { col: 2, row: 0 }).as_deref(),
        Some("a漢z")
    );
}

#[test]
fn smart_copy_target_detects_urls_paths_osc8_priority_and_rejects_false_positives() {
    let url_snapshot = make_snapshot_from_rows(
        vec![
            ("see (https://example.com/a?x=1&y=2).", false),
            (
                "[docs](https://en.wikipedia.org/wiki/Rust_(lang)), ok",
                false,
            ),
            ("open file:///home/user/report.html;", false),
        ],
        54,
    );
    let wrapped_url_snapshot = make_snapshot_from_rows(
        vec![("go https://wrap", true), ("ped.dev/path/1 ok", false)],
        15,
    );

    assert_eq!(
        extract_smart_target_at(&url_snapshot, TerminalCellPoint { col: 10, row: 0 }),
        Some(SmartCopyTarget::Url(
            "https://example.com/a?x=1&y=2".to_string()
        ))
    );
    assert_eq!(
        extract_smart_target_at(&url_snapshot, TerminalCellPoint { col: 15, row: 1 }),
        Some(SmartCopyTarget::Url(
            "https://en.wikipedia.org/wiki/Rust_(lang)".to_string()
        ))
    );
    assert_eq!(
        extract_smart_target_at(&url_snapshot, TerminalCellPoint { col: 2, row: 1 }),
        None
    );
    assert_eq!(
        extract_smart_target_at(&url_snapshot, TerminalCellPoint { col: 10, row: 2 }),
        Some(SmartCopyTarget::Url(
            "file:///home/user/report.html".to_string()
        ))
    );
    assert_eq!(
        extract_smart_target_at(&wrapped_url_snapshot, TerminalCellPoint { col: 2, row: 1 }),
        Some(SmartCopyTarget::Url(
            "https://wrapped.dev/path/1".to_string()
        ))
    );

    let path_snapshot = make_snapshot_from_rows(
        vec![
            ("at \"crates/owo-mux-core/src/selection.rs:42\",", false),
            ("run ./scripts/ci.sh or ~/Documents/notes.md.", false),
            ("edit /etc/hosts and lib.rs:10:5 --cfg=../Cargo.toml", false),
            (
                "ratio 12/12 date 2026/12/01 opt yes/no time 12:34 //x",
                false,
            ),
            ("click here", false),
        ],
        54,
    );

    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 15, row: 0 }),
        Some(SmartCopyTarget::Path(
            "crates/owo-mux-core/src/selection.rs:42".to_string()
        ))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 8, row: 1 }),
        Some(SmartCopyTarget::Path("./scripts/ci.sh".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 28, row: 1 }),
        Some(SmartCopyTarget::Path("~/Documents/notes.md".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 8, row: 2 }),
        Some(SmartCopyTarget::Path("/etc/hosts".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 23, row: 2 }),
        Some(SmartCopyTarget::Path("lib.rs:10:5".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 42, row: 2 }),
        Some(SmartCopyTarget::Path("../Cargo.toml".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&path_snapshot, TerminalCellPoint { col: 34, row: 2 }),
        None
    );

    for col in [7u16, 20, 35, 46, 51] {
        assert_eq!(
            extract_smart_target_at(&path_snapshot, TerminalCellPoint { col, row: 3 }),
            None,
            "unexpected path match at col {col}"
        );
    }

    let edge_snapshot = make_snapshot_from_rows(
        vec![
            ("ip 127.0.0.1:8080 proto HTTP/1.1 frac 12/31.5", false),
            ("path=\"/etc/hosts\" real /tmp/a=b/foo.rs ok", false),
            ("nothttp://example.com my_file:///etc/passwd", false),
            (
                "http://(https://example.com) ~/日本語 /tmp/メモ.md:10",
                false,
            ),
        ],
        54,
    );
    for col in [5u16, 26, 40] {
        assert_eq!(
            extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col, row: 0 }),
            None,
            "unexpected false positive on row 0 col {col}"
        );
    }
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 1, row: 1 }),
        None
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 8, row: 1 }),
        Some(SmartCopyTarget::Path("/etc/hosts".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 34, row: 1 }),
        Some(SmartCopyTarget::Path("/tmp/a=b/foo.rs".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 10, row: 2 }),
        None
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 30, row: 2 }),
        None
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 14, row: 3 }),
        Some(SmartCopyTarget::Url("https://example.com".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 31, row: 3 }),
        Some(SmartCopyTarget::Path("~/日本語".to_string()))
    );
    assert_eq!(
        extract_smart_target_at(&edge_snapshot, TerminalCellPoint { col: 40, row: 3 }),
        Some(SmartCopyTarget::Path("/tmp/メモ.md:10".to_string()))
    );

    assert_eq!(
        resolve_smart_copy_target(
            &path_snapshot,
            TerminalCellPoint { col: 1, row: 4 },
            Some("https://github.com/owo-workshop/owo-mux/issues/48"),
        ),
        Some(SmartCopyTarget::Url(
            "https://github.com/owo-workshop/owo-mux/issues/48".to_string()
        ))
    );
    assert_eq!(
        resolve_smart_copy_target(
            &path_snapshot,
            TerminalCellPoint { col: 15, row: 0 },
            Some("   \n\x07 "),
        ),
        Some(SmartCopyTarget::Path(
            "crates/owo-mux-core/src/selection.rs:42".to_string()
        ))
    );

    assert!(is_safe_openable_url("https://example.com/a?b=1"));
    assert!(is_safe_openable_url("http://127.0.0.1:8080/health"));
    assert!(is_safe_openable_url("https://[::1]:8080/health"));
    assert!(is_safe_openable_url("HTTPS://Example.ORG"));
    assert!(!is_safe_openable_url("file:///home/user/report.html"));
    assert!(!is_safe_openable_url("javascript:alert(1)"));
    assert!(!is_safe_openable_url("ssh://devbox"));
    assert!(!is_safe_openable_url("https://"));
    assert!(!is_safe_openable_url("http:///no-host"));
    assert!(!is_safe_openable_url("https://\\"));
    assert!(!is_safe_openable_url("https://[::1"));
    assert!(!is_safe_openable_url("https://[]:80"));
    assert!(!is_safe_openable_url("https://example.com:notaport"));
    assert!(!is_safe_openable_url("https://..."));
    assert!(!is_safe_openable_url("https://example.com/\"q\""));
    assert!(!is_safe_openable_url("https://example.com/bad path"));
    assert!(!is_safe_openable_url("https://example.com/\x1b]0;x"));
}

#[test]
fn cockpit_runtime_delegates_active_hyperlink_and_output_block_queries() -> Result<(), CoreError> {
    struct SmartCopyTestBackend {
        inner: SimTerminalBackend,
    }

    impl TerminalBackend for SmartCopyTestBackend {
        fn feed_bytes(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
            self.inner.feed_bytes(bytes)
        }
        fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
            self.inner.resize(size)
        }
        fn size(&self) -> TerminalSize {
            self.inner.size()
        }
        fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
            self.inner.snapshot()
        }
        fn scroll_viewport(&mut self, scroll: TerminalScroll) -> Result<(), CoreError> {
            self.inner.scroll_viewport(scroll)
        }
        fn drain_events(&mut self) -> Vec<TerminalEvent> {
            self.inner.drain_events()
        }
        fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
            self.inner.bracketed_paste_enabled()
        }
        fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
            self.inner.application_cursor_keys_enabled()
        }
        fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
            self.inner.focus_reporting_enabled()
        }
        fn hyperlink_at(&self, col: u16, row: u16) -> Result<Option<String>, CoreError> {
            if (col, row) == (2, 1) {
                Ok(Some("https://example.com/osc8".to_string()))
            } else {
                Ok(None)
            }
        }
        fn output_block_at(&self, row: Option<u16>) -> Result<Option<String>, CoreError> {
            match row {
                Some(0) | None => Ok(Some("line 1\nline 2".to_string())),
                Some(_) => Ok(None),
            }
        }
    }

    let host = Host::local(HostId::new("local"), "Local");
    let size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(host, SimSessionBackend::new(), size, |sz| {
        Ok(SmartCopyTestBackend {
            inner: SimTerminalBackend::new(sz),
        })
    });

    assert_eq!(runtime.active_hyperlink_at(2, 1)?, None);
    assert_eq!(runtime.active_output_block_at(None)?, None);

    runtime.spawn_local_session("shell 1".into(), None)?;
    assert_eq!(
        runtime.active_hyperlink_at(2, 1)?.as_deref(),
        Some("https://example.com/osc8")
    );
    assert_eq!(runtime.active_hyperlink_at(0, 0)?, None);
    assert_eq!(
        runtime.active_output_block_at(Some(0))?.as_deref(),
        Some("line 1\nline 2")
    );
    assert_eq!(
        runtime.active_output_block_at(None)?.as_deref(),
        Some("line 1\nline 2")
    );
    assert_eq!(runtime.active_output_block_at(Some(4))?, None);

    let sim_terminal = SimTerminalBackend::new(size);
    assert_eq!(sim_terminal.hyperlink_at(0, 0)?, None);
    assert_eq!(sim_terminal.output_block_at(None)?, None);

    Ok(())
}

#[test]
fn extract_openable_url_span_handles_http_https_www_wrapping_punctuation_wide_glyphs_and_rejects_unsafe()
 {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("see (https://example.com/a?x=1&y=2).", false),
            (
                "[docs](https://en.wikipedia.org/wiki/Rust_(lang)), ok",
                false,
            ),
            (
                "visit www.example.com/docs/intro. and http://127.0.0.1:8080/ok!",
                false,
            ),
            (
                "bad file:///etc/passwd javascript:alert(1) data:text/html,hi",
                false,
            ),
            (
                "no foo.www.example.com a_www.example.com /www.example.com www.rs",
                false,
            ),
        ],
        66,
    );

    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 10, row: 0 }),
        Some(TerminalLinkSpan {
            url: "https://example.com/a?x=1&y=2".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 0,
                start_col: 5,
                end_col: 33,
            }],
        })
    );
    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 4, row: 0 }),
        None
    );
    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 34, row: 0 }),
        None
    );

    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 15, row: 1 }),
        Some(TerminalLinkSpan {
            url: "https://en.wikipedia.org/wiki/Rust_(lang)".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 1,
                start_col: 7,
                end_col: 47,
            }],
        })
    );

    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 10, row: 2 }),
        Some(TerminalLinkSpan {
            url: "https://www.example.com/docs/intro".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 2,
                start_col: 6,
                end_col: 31,
            }],
        })
    );
    assert_eq!(
        extract_smart_target_at(&snapshot, TerminalCellPoint { col: 10, row: 2 }),
        Some(SmartCopyTarget::Url(
            "https://www.example.com/docs/intro".to_string()
        ))
    );
    assert_eq!(
        extract_openable_url_span_at(&snapshot, TerminalCellPoint { col: 42, row: 2 }),
        Some(TerminalLinkSpan {
            url: "http://127.0.0.1:8080/ok".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 2,
                start_col: 38,
                end_col: 61,
            }],
        })
    );

    for col in [6u16, 28, 48] {
        assert_eq!(
            extract_openable_url_span_at(&snapshot, TerminalCellPoint { col, row: 3 }),
            None,
            "unsafe URL scheme must be rejected at col {col}"
        );
    }
    for col in [8u16, 27, 45, 60] {
        assert_eq!(
            extract_openable_url_span_at(&snapshot, TerminalCellPoint { col, row: 4 }),
            None,
            "invalid bare www boundary must be rejected at col {col}"
        );
    }

    let wrapped = make_snapshot_from_rows(
        vec![("prefix www.exampl", true), ("e.com/a_(b). ok", false)],
        17,
    );
    let expected_wrapped = TerminalLinkSpan {
        url: "https://www.example.com/a_(b)".to_string(),
        segments: vec![
            TerminalLinkRowSpan {
                row: 0,
                start_col: 7,
                end_col: 16,
            },
            TerminalLinkRowSpan {
                row: 1,
                start_col: 0,
                end_col: 10,
            },
        ],
    };
    assert_eq!(
        extract_openable_url_span_at(&wrapped, TerminalCellPoint { col: 8, row: 0 }),
        Some(expected_wrapped.clone())
    );
    assert_eq!(
        extract_openable_url_span_at(&wrapped, TerminalCellPoint { col: 5, row: 1 }),
        Some(expected_wrapped)
    );

    let mut wide_cells = vec![
        TerminalCell::from_char('見', TerminalCellStyle::default(), 2),
        TerminalCell {
            glyph: CellGlyph::EMPTY,
            style: TerminalCellStyle::default(),
            display_width: 0,
            ..TerminalCell::blank()
        },
        TerminalCell::from_char(' ', TerminalCellStyle::default(), 1),
    ];
    for ch in "https://example.com/".chars() {
        wide_cells.push(TerminalCell::from_char(ch, TerminalCellStyle::default(), 1));
    }
    wide_cells.push(TerminalCell::from_char(
        '漢',
        TerminalCellStyle::default(),
        2,
    ));
    wide_cells.push(TerminalCell {
        glyph: CellGlyph::EMPTY,
        style: TerminalCellStyle::default(),
        display_width: 0,
        ..TerminalCell::blank()
    });
    wide_cells.push(TerminalCell::from_char(
        'a',
        TerminalCellStyle::default(),
        1,
    ));
    wide_cells.push(TerminalCell::blank());
    let wide_cols = wide_cells.len() as u16;
    let wide_snapshot = TerminalSnapshot {
        cols: wide_cols,
        rows: 1,
        cells: wide_cells,
        row_meta: vec![TerminalRowMeta::default()],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };
    let expected_wide = TerminalLinkSpan {
        url: "https://example.com/漢a".to_string(),
        segments: vec![TerminalLinkRowSpan {
            row: 0,
            start_col: 3,
            end_col: 25,
        }],
    };
    assert_eq!(
        extract_openable_url_span_at(&wide_snapshot, TerminalCellPoint { col: 24, row: 0 }),
        Some(expected_wide)
    );

    let extra_www = make_snapshot_from_rows(
        vec![(
            "url=\"www.example.com:8080/p\" bad www.example.com:99999/x",
            false,
        )],
        60,
    );
    assert_eq!(
        extract_openable_url_span_at(&extra_www, TerminalCellPoint { col: 10, row: 0 }),
        Some(TerminalLinkSpan {
            url: "https://www.example.com:8080/p".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 0,
                start_col: 5,
                end_col: 26,
            }],
        })
    );
    assert_eq!(
        extract_openable_url_span_at(&extra_www, TerminalCellPoint { col: 40, row: 0 }),
        None
    );
}

#[test]
fn resolve_cmd_hover_link_prefers_safe_osc8_spans_across_wraps_and_blocks_unsafe_osc8() {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("012345678901234567 Open ", true),
            ("Docs now", false),
            ("https://example.com/safe", false),
        ],
        24,
    );

    let osc8_lookup = |col: u16, row: u16| -> Option<String> {
        let on_first_link =
            (row == 0 && (19..=23).contains(&col)) || (row == 1 && (0..=3).contains(&col));
        if on_first_link {
            Some("https://example.com/docs".to_string())
        } else if row == 1 && (5..=7).contains(&col) {
            Some("https://example.com/other".to_string())
        } else {
            None
        }
    };

    let expected_osc8 = TerminalLinkSpan {
        url: "https://example.com/docs".to_string(),
        segments: vec![
            TerminalLinkRowSpan {
                row: 0,
                start_col: 19,
                end_col: 23,
            },
            TerminalLinkRowSpan {
                row: 1,
                start_col: 0,
                end_col: 3,
            },
        ],
    };
    assert_eq!(
        resolve_cmd_hover_link(&snapshot, TerminalCellPoint { col: 1, row: 1 }, osc8_lookup),
        Some(expected_osc8)
    );

    assert_eq!(
        resolve_cmd_hover_link(&snapshot, TerminalCellPoint { col: 2, row: 2 }, |_, _| {
            Some("javascript:alert(1)".to_string())
        }),
        None
    );
    assert_eq!(
        resolve_cmd_hover_link(&snapshot, TerminalCellPoint { col: 2, row: 2 }, |_, _| {
            Some("file:///etc/passwd".to_string())
        }),
        None
    );
    assert_eq!(
        resolve_cmd_hover_link(&snapshot, TerminalCellPoint { col: 2, row: 2 }, |_, _| None),
        Some(TerminalLinkSpan {
            url: "https://example.com/safe".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 2,
                start_col: 0,
                end_col: 23,
            }],
        })
    );
    assert_eq!(
        resolve_cmd_hover_link(&snapshot, TerminalCellPoint { col: 2, row: 2 }, |_, _| {
            Some("   ".to_string())
        }),
        Some(TerminalLinkSpan {
            url: "https://example.com/safe".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 2,
                start_col: 0,
                end_col: 23,
            }],
        })
    );

    let wide_osc8 = TerminalSnapshot {
        cols: 6,
        rows: 1,
        cells: vec![
            TerminalCell::from_char(' ', TerminalCellStyle::default(), 1),
            TerminalCell::from_char('漢', TerminalCellStyle::default(), 2),
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle::default(),
                display_width: 0,
                ..TerminalCell::blank()
            },
            TerminalCell::from_char('字', TerminalCellStyle::default(), 2),
            TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle::default(),
                display_width: 0,
                ..TerminalCell::blank()
            },
            TerminalCell::from_char(' ', TerminalCellStyle::default(), 1),
        ],
        row_meta: vec![TerminalRowMeta::default()],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(0, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };
    assert_eq!(
        resolve_cmd_hover_link(
            &wide_osc8,
            TerminalCellPoint { col: 2, row: 0 },
            |col, row| {
                (row == 0 && (col == 1 || col == 3)).then(|| "https://example.com/cjk".to_string())
            }
        ),
        Some(TerminalLinkSpan {
            url: "https://example.com/cjk".to_string(),
            segments: vec![TerminalLinkRowSpan {
                row: 0,
                start_col: 1,
                end_col: 4,
            }],
        })
    );
}

/// Four-row, 12-column snapshot whose viewport sits at `viewport_top` with rows below `first_row` evicted.
fn scrolled_snapshot(first_row: u64, viewport_top: u64) -> TerminalSnapshot {
    let mut snapshot = make_snapshot_from_rows(
        vec![
            ("alpha beta", false),
            ("gamma delta", false),
            ("epsilon", false),
            ("zeta eta", false),
        ],
        12,
    );
    snapshot.scrollback = TerminalScrollback {
        first_row,
        viewport_top,
    };
    snapshot
}

/// Shorthand for an absolute scrollback cell.
fn abs(row: u64, col: u16) -> TerminalScrollbackPoint {
    TerminalScrollbackPoint { row, col }
}

#[test]
fn anchored_selection_round_trips_viewport_and_scrollback_coordinates() {
    let snapshot = scrolled_snapshot(10, 20);
    let viewport = TerminalSelection::new(
        TerminalCellPoint { col: 2, row: 1 },
        TerminalCellPoint { col: 4, row: 2 },
        TerminalSelectionMode::Character,
    );
    let anchored = AnchoredSelection::from_viewport(viewport, snapshot.scrollback);
    assert_eq!(anchored.anchor, abs(21, 2));
    assert_eq!(anchored.focus, abs(22, 4));
    assert!(anchored.is_fully_visible(&snapshot));
    assert_eq!(anchored.to_viewport(&snapshot), Some(viewport));

    // New output scrolls the same text up two rows: the selection follows it.
    let scrolled = scrolled_snapshot(10, 21);
    assert_eq!(
        anchored.to_viewport(&scrolled),
        Some(TerminalSelection::new(
            TerminalCellPoint { col: 2, row: 0 },
            TerminalCellPoint { col: 4, row: 1 },
            TerminalSelectionMode::Character,
        ))
    );
}

#[test]
fn anchored_selection_clamps_partly_visible_and_hides_fully_offscreen_ranges() {
    let anchored = AnchoredSelection {
        anchor: abs(18, 3),
        focus: abs(30, 1),
        mode: TerminalSelectionMode::Character,
    };
    let snapshot = scrolled_snapshot(0, 20);
    assert!(!anchored.is_fully_visible(&snapshot));
    assert_eq!(
        anchored.to_viewport(&snapshot),
        Some(TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 0 },
            TerminalCellPoint { col: 11, row: 3 },
            TerminalSelectionMode::Character,
        ))
    );

    let above = AnchoredSelection {
        anchor: abs(5, 0),
        focus: abs(19, 9),
        mode: TerminalSelectionMode::Character,
    };
    assert_eq!(above.to_viewport(&snapshot), None);
    let below = AnchoredSelection {
        anchor: abs(24, 0),
        focus: abs(40, 9),
        mode: TerminalSelectionMode::Character,
    };
    assert_eq!(below.to_viewport(&snapshot), None);
}

#[test]
fn anchored_selection_clears_once_scrollback_evicts_its_rows() {
    let anchored = AnchoredSelection {
        anchor: abs(21, 0),
        focus: abs(22, 3),
        mode: TerminalSelectionMode::Character,
    };
    assert!(!anchored.is_evicted(TerminalScrollback {
        first_row: 21,
        viewport_top: 20
    }));
    let evicted = scrolled_snapshot(22, 22);
    assert!(anchored.is_evicted(evicted.scrollback));
    assert_eq!(anchored.to_viewport(&evicted), None);
    assert_eq!(anchored.scrollback_bounds(&evicted), None);
    assert!(!anchored.is_fully_visible(&evicted));
}

#[test]
fn anchored_selection_scrollback_bounds_expand_visible_ends_and_keep_offscreen_pins() {
    let snapshot = scrolled_snapshot(0, 20);
    let word = AnchoredSelection {
        anchor: abs(5, 4),
        focus: abs(21, 8),
        mode: TerminalSelectionMode::Word,
    };
    // Off-screen start keeps its pin; visible end expands to the end of "delta".
    assert_eq!(
        word.scrollback_bounds(&snapshot),
        Some((abs(5, 4), abs(21, 10)))
    );

    let line = AnchoredSelection {
        anchor: abs(21, 4),
        focus: abs(40, 2),
        mode: TerminalSelectionMode::Line,
    };
    assert_eq!(
        line.scrollback_bounds(&snapshot),
        Some((abs(21, 0), abs(40, 11)))
    );

    let visible = AnchoredSelection {
        anchor: abs(20, 6),
        focus: abs(20, 9),
        mode: TerminalSelectionMode::Character,
    };
    assert_eq!(
        visible.scrollback_bounds(&snapshot),
        Some((abs(20, 6), abs(20, 9)))
    );

    // Scrolled wholly out of view: copy still resolves the pinned range.
    let offscreen = AnchoredSelection {
        anchor: abs(3, 2),
        focus: abs(4, 30),
        mode: TerminalSelectionMode::Character,
    };
    assert_eq!(
        offscreen.scrollback_bounds(&snapshot),
        Some((abs(3, 2), abs(4, 11)))
    );
}
