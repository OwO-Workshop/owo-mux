#![cfg(feature = "sim")]

use code_buddy_core::{
    CellGlyph, CockpitRuntime, CoreError, Host, HostId, MAX_OSC52_CLIPBOARD_BYTES,
    SimSessionBackend, SimTerminalBackend, TerminalBackend, TerminalCell, TerminalCellPoint,
    TerminalCellStyle, TerminalCursor, TerminalEvent, TerminalGridGeometry, TerminalPalette,
    TerminalRowMeta, TerminalSelection, TerminalSelectionMode, TerminalSize, TerminalSnapshot,
    extract_selected_text, hit_test_terminal_cell,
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
        cursor: TerminalCursor {
            col: 0,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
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
    let geometry = TerminalGridGeometry {
        bounds_origin_x: 100.0,
        bounds_origin_y: 50.0,
        padding_px: 10.0,
        cell_width_px: 8.0,
        line_height_px: 19.0,
        cols: 10,
        rows: 4,
    };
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
        cursor: TerminalCursor {
            col: 0,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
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
        cursor: TerminalCursor {
            col: 0,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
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
    let host = Host::local(HostId::new("mbp"), "MacBook Pro");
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
