#![cfg(feature = "sim")]

use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, MAX_OSC52_CLIPBOARD_BYTES, SimSessionBackend,
    SimTerminalBackend, TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle,
    TerminalCursor, TerminalEvent, TerminalPalette, TerminalRow, TerminalSelection,
    TerminalSelectionMode, TerminalSize, TerminalSnapshot, extract_selected_text,
    hit_test_terminal_cell,
};

fn make_snapshot_from_rows(rows: Vec<(&str, bool)>, cols: usize) -> TerminalSnapshot {
    let rows_data = rows
        .into_iter()
        .map(|(text, wrapped)| {
            let mut cells = Vec::with_capacity(cols);
            for ch in text.chars() {
                if cells.len() >= cols {
                    break;
                }
                if ch == ' ' {
                    cells.push(TerminalCell::blank());
                } else {
                    cells.push(TerminalCell {
                        text: ch.to_string(),
                        style: TerminalCellStyle::default(),
                        display_width: 1,
                    });
                }
            }
            while cells.len() < cols {
                cells.push(TerminalCell::blank());
            }
            TerminalRow { cells, wrapped }
        })
        .collect::<Vec<_>>();

    TerminalSnapshot {
        cols: cols as u16,
        rows: rows_data.len() as u16,
        rows_data,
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
    // Origin (100, 50), padding 10 -> grid starts at (110, 60); cell 8x19; 10 cols x 4 rows.
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(117.9, 78.9, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(118.0, 79.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        Some(TerminalCellPoint { col: 1, row: 1 })
    );

    // Dragging above/left clamps to (0, 0); below/right clamps to (cols - 1, rows - 1).
    assert_eq!(
        hit_test_terminal_cell(0.0, 0.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        Some(TerminalCellPoint { col: 0, row: 0 })
    );
    assert_eq!(
        hit_test_terminal_cell(999.0, 999.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        Some(TerminalCellPoint { col: 9, row: 3 })
    );

    // Invalid geometry or non-finite coordinates fail cleanly with None.
    assert_eq!(
        hit_test_terminal_cell(f32::NAN, 60.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 4),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, 100.0, 50.0, 10.0, 0.0, 19.0, 10, 4),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, 100.0, 50.0, 10.0, 8.0, -1.0, 10, 4),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, 100.0, 50.0, 10.0, 8.0, 19.0, 0, 4),
        None
    );
    assert_eq!(
        hit_test_terminal_cell(110.0, 60.0, 100.0, 50.0, 10.0, 8.0, 19.0, 10, 0),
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

    // Single-row forward drag: "world"
    let forward = TerminalSelection::new(
        TerminalCellPoint { col: 6, row: 0 },
        TerminalCellPoint { col: 10, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &forward), "world");

    // Single-row backward drag: identical result
    let backward = TerminalSelection::new(
        TerminalCellPoint { col: 10, row: 0 },
        TerminalCellPoint { col: 6, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &backward), "world");

    // Multi-row drag upward preserves intermediate blank line and trims hard-line trailing spaces
    let upward = TerminalSelection::new(
        TerminalCellPoint { col: 3, row: 2 },
        TerminalCellPoint { col: 6, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(extract_selected_text(&snapshot, &upward), "world\n\nrust");
}

#[test]
fn word_selection_expands_paths_urls_delimiters_and_soft_wrapped_words() {
    let snapshot = make_snapshot_from_rows(
        vec![
            ("see (crates/core/src/lib.rs:42), ok", false),
            ("https://example.com/path", true),
            ("/next?a=1&b=2 done", false),
        ],
        36,
    );

    // Double-click inside path stops cleanly at '(' and ')'
    let path_sel = TerminalSelection::new(
        TerminalCellPoint { col: 12, row: 0 },
        TerminalCellPoint { col: 12, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(
        extract_selected_text(&snapshot, &path_sel),
        "crates/core/src/lib.rs:42"
    );

    // Double-click on a delimiter selects only the delimiter cluster
    let delim_sel = TerminalSelection::new(
        TerminalCellPoint { col: 4, row: 0 },
        TerminalCellPoint { col: 4, row: 0 },
        TerminalSelectionMode::Word,
    );
    assert_eq!(extract_selected_text(&snapshot, &delim_sel), "(");

    // Double-click on a soft-wrapped URL selects across the wrapped row boundary!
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

    // Double-click + drag across two words selects both words and space between them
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
fn line_selection_spans_contiguous_soft_wrapped_rows_and_shift_click_extends() {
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

    // Triple-clicking any row in the 3-row soft-wrapped logical line selects all 3 rows joined cleanly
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

    // Shift+click extends a character selection both forward and backward from anchor
    let base = TerminalSelection::new(
        TerminalCellPoint { col: 0, row: 0 },
        TerminalCellPoint { col: 4, row: 0 },
        TerminalSelectionMode::Character,
    );
    let extended = base.extend_to(TerminalCellPoint { col: 9, row: 0 });
    assert_eq!(extract_selected_text(&snapshot, &extended), "first hard");

    let extended_across_wrap = base.extend_to(TerminalCellPoint { col: 4, row: 2 });
    assert_eq!(
        extract_selected_text(&snapshot, &extended_across_wrap),
        "first hard\nalpha beta gamm"
    );
}

#[test]
fn selection_handles_wide_cjk_emoji_and_invisible_cells_and_select_all() {
    // Row 0: "hi漢a" + invisible "secret" + spaces
    let mut row0_cells = vec![
        TerminalCell {
            text: "h".into(),
            style: TerminalCellStyle::default(),
            display_width: 1,
        },
        TerminalCell {
            text: "i".into(),
            style: TerminalCellStyle::default(),
            display_width: 1,
        },
        TerminalCell {
            text: "漢".into(),
            style: TerminalCellStyle::default(),
            display_width: 2,
        },
        TerminalCell {
            text: String::new(),
            style: TerminalCellStyle::default(),
            display_width: 0,
        },
        TerminalCell {
            text: "a".into(),
            style: TerminalCellStyle::default(),
            display_width: 1,
        },
        TerminalCell {
            text: "s".into(),
            style: TerminalCellStyle {
                invisible: true,
                ..TerminalCellStyle::default()
            },
            display_width: 1,
        },
        TerminalCell {
            text: "z".into(),
            style: TerminalCellStyle::default(),
            display_width: 1,
        },
        TerminalCell::blank(),
    ];
    let blank_row = TerminalRow {
        cells: (0..8).map(|_| TerminalCell::blank()).collect(),
        wrapped: false,
    };
    let snapshot = TerminalSnapshot {
        cols: 8,
        rows: 3,
        rows_data: vec![
            TerminalRow {
                cells: std::mem::take(&mut row0_cells),
                wrapped: false,
            },
            blank_row.clone(),
            blank_row,
        ],
        cursor: TerminalCursor {
            col: 0,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
    };

    // Starting on the spacer tail (col 3) snaps left to include the wide lead cell (col 2: "漢")
    let from_spacer = TerminalSelection::new(
        TerminalCellPoint { col: 3, row: 0 },
        TerminalCellPoint { col: 4, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(from_spacer.row_col_range(&snapshot, 0), Some((2, 4)));
    assert_eq!(extract_selected_text(&snapshot, &from_spacer), "漢a");

    // Ending on the wide lead cell (col 2) snaps right to highlight its spacer cell (col 3) too
    let to_lead = TerminalSelection::new(
        TerminalCellPoint { col: 0, row: 0 },
        TerminalCellPoint { col: 2, row: 0 },
        TerminalSelectionMode::Character,
    );
    assert_eq!(to_lead.row_col_range(&snapshot, 0), Some((0, 3)));
    assert_eq!(extract_selected_text(&snapshot, &to_lead), "hi漢");

    // Cmd+A selects all visible rows visually and extracts clean text with invisible cell masked as ' '
    let all = TerminalSelection::select_all(&snapshot);
    assert!(all.is_some());
    if let Some(sel) = all {
        assert_eq!(sel.row_col_range(&snapshot, 0), Some((0, 7)));
        assert_eq!(sel.row_col_range(&snapshot, 2), Some((0, 7)));
        assert_eq!(extract_selected_text(&snapshot, &sel), "hi漢a z");
    }
}

#[test]
fn sim_terminal_backend_tracks_soft_wrap_and_enforces_write_only_osc52_bounds()
-> Result<(), CoreError> {
    let size = TerminalSize::new(6, 4, 8, 16)?;
    let mut terminal = SimTerminalBackend::new(size);

    // 10 chars on 6-col grid soft-wraps row 0 -> row 1; exact 6 chars + \r\n does NOT soft-wrap row 2.
    terminal.feed_bytes(b"abcdefghij\r\n123456\r\nok")?;
    let snapshot = terminal.snapshot()?;
    assert!(snapshot.rows_data[0].wrapped);
    assert!(!snapshot.rows_data[1].wrapped);
    assert!(!snapshot.rows_data[2].wrapped);

    let all = TerminalSelection::select_all(&snapshot);
    assert!(all.is_some());
    if let Some(sel) = all {
        assert_eq!(
            extract_selected_text(&snapshot, &sel),
            "abcdefghij\n123456\nok"
        );
    }

    // Write-only OSC 52 succeeds at exact 256 KiB boundary and drops 256 KiB + 1 byte.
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

    // OSC 52 read query (`?`) must NEVER emit a reply or clipboard write.
    terminal.feed_bytes(b"\x1b]52;c;?\x07\x1b]52;;?\x1b\\")?;
    assert!(terminal.drain_events().is_empty());

    Ok(())
}

#[test]
fn cockpit_runtime_only_accepts_osc52_clipboard_writes_from_active_session() -> Result<(), CoreError>
{
    let host = Host::local(HostId::new("mbp"), "MacBook Pro");
    let size = TerminalSize::new(40, 10, 8, 16)?;
    let mut runtime = CockpitRuntime::new(host, SimSessionBackend::new(), size, |sz| {
        Ok(SimTerminalBackend::new(sz))
    });

    let session_a = runtime.spawn_local_session("shell 1".into(), None)?;
    let session_b = runtime.spawn_local_session("shell 2".into(), None)?;
    assert_eq!(runtime.controller().active_session_id(), Some(session_b));

    // Background session A emits OSC 52 -> MUST be ignored.
    let bg_osc = format!(
        "\x1b]52;c;{}\x07",
        encode_base64_for_test(b"background-secret")
    );
    runtime
        .session_backend_mut()
        .push_output(session_a, bg_osc.into_bytes())?;
    runtime.pump_events_at(100)?;
    assert_eq!(runtime.take_pending_clipboard_write(), None);

    // Active session B emits OSC 52 -> MUST be surfaced once and drained on take.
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

    Ok(())
}
