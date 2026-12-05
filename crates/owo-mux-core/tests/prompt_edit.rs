use owo_mux_core::{
    CellGlyph, CellSemanticContent, ClickCursorContext, ClickCursorPlan, ClickCursorTrigger,
    CockpitRuntime, CoreError, CursorSource, EffectiveCursor, Host, HostId, KeyModifiers,
    MAX_SELECTION_DELETE_STEPS, PENDING_CURSOR_MOVE_TIMEOUT_MS, PendingCursorResolution,
    PromptRegionLayer, PromptShellState, SELECTION_DELETE_TIMEOUT_MS, SelectionDeletePhase,
    SelectionDeletePlan, SelectionDeleteStep, SessionId, SimSessionBackend, SimTerminalBackend,
    TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle, TerminalCursor,
    TerminalKeyInput, TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent,
    TerminalMouseSurface, TerminalPalette, TerminalRgb, TerminalRowMeta, TerminalScroll,
    TerminalSelection, TerminalSelectionMode, TerminalSize, TerminalSnapshot,
    advance_selection_delete, detect_active_prompt_region, detect_osc133_prompt_region,
    detect_prompt_region, detect_tui_prompt_box_at, encode_primary_screen_cmd_shortcut,
    evaluate_pending_cursor_move, locate_effective_cursor, plan_click_cursor_move,
    plan_selection_delete, resolve_pending_cursor_move,
};

fn safe_context() -> ClickCursorContext {
    ClickCursorContext {
        mouse_tracking_enabled: false,
        active_screen_is_alternate: false,
        viewport_is_active: true,
        application_cursor_keys: false,
        cursor_pending_wrap: false,
    }
}

fn shell_running_cmd() -> PromptShellState {
    PromptShellState {
        shell_integration_active: true,
        cursor_at_prompt: false,
    }
}

fn shell_at_prompt() -> PromptShellState {
    PromptShellState {
        shell_integration_active: true,
        cursor_at_prompt: true,
    }
}

fn snapshot_from_lines(lines: &[&str], cols: u16, cursor: TerminalCursor) -> TerminalSnapshot {
    let mut snapshot = TerminalSnapshot::blank(cols, u16::try_from(lines.len()).unwrap_or(1));
    snapshot.cursor = cursor;
    for (row_idx, line) in lines.iter().enumerate() {
        if let Some(row_cells) = snapshot.row_cells_mut(row_idx) {
            for (col_idx, ch) in line.chars().enumerate() {
                if let Some(cell) = row_cells.get_mut(col_idx) {
                    cell.glyph = CellGlyph::from_char(ch);
                }
            }
        }
    }
    snapshot
}

fn set_cell_inverse(snapshot: &mut TerminalSnapshot, row: usize, col: usize) {
    if let Some(row_cells) = snapshot.row_cells_mut(row)
        && let Some(cell) = row_cells.get_mut(col)
    {
        cell.style.inverse = true;
    }
    if let Some(meta) = snapshot.row_meta.get_mut(row) {
        meta.has_bg_or_inverse = true;
    }
}

fn shade_row_range(
    snapshot: &mut TerminalSnapshot,
    row: usize,
    start_col: usize,
    end_col: usize,
    bg: TerminalRgb,
) {
    if let Some(row_cells) = snapshot.row_cells_mut(row) {
        for col in start_col..=end_col {
            if let Some(cell) = row_cells.get_mut(col) {
                cell.style.bg = Some(bg);
            }
        }
    }
    if let Some(meta) = snapshot.row_meta.get_mut(row) {
        meta.has_bg_or_inverse = true;
    }
}

fn build_sim_runtime(
    cols: u16,
    rows: u16,
) -> Result<
    (
        CockpitRuntime<SimSessionBackend, SimTerminalBackend>,
        SessionId,
    ),
    CoreError,
> {
    let size = TerminalSize::new(cols, rows, 8, 16)?;
    let host_id = HostId::new("local");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id, "Local"),
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
    );
    let session_id = runtime.spawn_local_session("agent".into(), None)?;
    Ok((runtime, session_id))
}

#[test]
fn detects_claude_code_ruled_box_and_unique_inverse_software_cursor() -> Result<(), CoreError> {
    let rule = "─".repeat(40);
    let mut snapshot = snapshot_from_lines(
        &[
            "Agent output line above",
            rule.as_str(),
            "❯ first line of prompt",
            "  second line here",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 5, false),
    );
    set_cell_inverse(&mut snapshot, 2, 10);

    let region = detect_tui_prompt_box_at(&snapshot, 2)
        .ok_or_else(|| CoreError::backend("test", "expected claude code box"))?;
    assert_eq!(region.layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(region.box_top, 2);
    assert_eq!(region.box_bottom, 3);
    assert_eq!(
        region.row_span(2).map(|s| (s.min_col, s.max_col)),
        Some((2, 39))
    );
    assert_eq!(
        region.row_span(3).map(|s| (s.min_col, s.max_col)),
        Some((2, 39))
    );

    assert_eq!(detect_tui_prompt_box_at(&snapshot, 0), None);
    assert_eq!(detect_tui_prompt_box_at(&snapshot, 1), None);
    assert_eq!(detect_tui_prompt_box_at(&snapshot, 4), None);
    assert_eq!(detect_tui_prompt_box_at(&snapshot, 5), None);

    let cursor = locate_effective_cursor(&snapshot, &region);
    assert_eq!(
        cursor,
        Some(EffectiveCursor {
            point: TerminalCellPoint { col: 10, row: 2 },
            source: CursorSource::SoftwareInverse,
        })
    );

    let mut multi_inverse = snapshot.clone();
    set_cell_inverse(&mut multi_inverse, 2, 11);
    assert_eq!(locate_effective_cursor(&multi_inverse, &region), None);

    let mut two_separate_inverse = snapshot.clone();
    set_cell_inverse(&mut two_separate_inverse, 3, 5);
    assert_eq!(
        locate_effective_cursor(&two_separate_inverse, &region),
        None
    );

    let mut wide_inverse = snapshot_from_lines(
        &[rule.as_str(), "❯ a  b", rule.as_str()],
        40,
        TerminalCursor::new(0, 0, false),
    );
    if let Some(row_cells) = wide_inverse.row_cells_mut(1) {
        if let Some(lead) = row_cells.get_mut(3) {
            *lead = TerminalCell {
                glyph: CellGlyph::from_char('漢'),
                style: TerminalCellStyle {
                    inverse: true,
                    ..TerminalCellStyle::default()
                },
                display_width: 2,
                semantic_content: CellSemanticContent::Output,
            };
        }
        if let Some(spacer) = row_cells.get_mut(4) {
            *spacer = TerminalCell {
                glyph: CellGlyph::EMPTY,
                style: TerminalCellStyle {
                    inverse: true,
                    ..TerminalCellStyle::default()
                },
                display_width: 0,
                semantic_content: CellSemanticContent::Output,
            };
        }
    }
    let wide_region = detect_tui_prompt_box_at(&wide_inverse, 1)
        .ok_or_else(|| CoreError::backend("test", "expected wide inverse box"))?;
    assert_eq!(
        locate_effective_cursor(&wide_inverse, &wide_region),
        Some(EffectiveCursor {
            point: TerminalCellPoint { col: 3, row: 1 },
            source: CursorSource::SoftwareInverse,
        })
    );
    Ok(())
}

#[test]
fn detects_codex_shaded_composer_and_all_unicode_box_families_with_gutter_clamping()
-> Result<(), CoreError> {
    let shade = TerminalRgb {
        r: 0x24,
        g: 0x29,
        b: 0x36,
    };
    let mut codex = snapshot_from_lines(
        &[
            "diff output",
            "",
            "",
            " › explain this crate",
            "   second line",
            "",
            "",
            "status footer",
        ],
        36,
        TerminalCursor::new(14, 4, true),
    );
    for row in 1..=6 {
        shade_row_range(&mut codex, row, 0, 35, shade);
    }

    let codex_region = detect_tui_prompt_box_at(&codex, 3)
        .ok_or_else(|| CoreError::backend("test", "expected codex shaded box"))?;
    assert_eq!(codex_region.layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(codex_region.box_top, 3);
    assert_eq!(codex_region.box_bottom, 4);
    assert_eq!(
        codex_region.row_span(3).map(|s| (s.min_col, s.max_col)),
        Some((3, 35))
    );
    assert_eq!(
        codex_region.row_span(4).map(|s| (s.min_col, s.max_col)),
        Some((3, 35))
    );
    assert_eq!(detect_tui_prompt_box_at(&codex, 1), None);
    assert_eq!(detect_tui_prompt_box_at(&codex, 2), None);
    assert_eq!(detect_tui_prompt_box_at(&codex, 5), None);
    assert_eq!(detect_tui_prompt_box_at(&codex, 6), None);

    let agy = snapshot_from_lines(
        &[
            "╭────────────────────────╮",
            "│ > hello world          │",
            "│   short                │",
            "│   third line here      │",
            "╰────────────────────────╯",
        ],
        26,
        TerminalCursor::new(10, 1, true),
    );
    let agy_region = detect_tui_prompt_box_at(&agy, 1)
        .ok_or_else(|| CoreError::backend("test", "expected agy unicode box"))?;
    assert_eq!(agy_region.layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(agy_region.box_top, 1);
    assert_eq!(agy_region.box_bottom, 3);
    assert_eq!(
        agy_region.row_span(1).map(|s| (s.min_col, s.max_col)),
        Some((4, 24))
    );

    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &agy,
            TerminalCellPoint { col: 10, row: 0 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &agy,
            TerminalCellPoint { col: 10, row: 4 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let click_gutter = plan_click_cursor_move(
        SessionId::new(1),
        &agy,
        TerminalCellPoint { col: 1, row: 1 },
        ClickCursorTrigger::PlainClick,
        safe_context(),
        shell_running_cmd(),
        100,
    );
    assert_eq!(
        click_gutter,
        Some(ClickCursorPlan::Immediate(b"\x1b[D".repeat(6)))
    );

    let click_past_text = plan_click_cursor_move(
        SessionId::new(1),
        &agy,
        TerminalCellPoint { col: 24, row: 1 },
        ClickCursorTrigger::PlainClick,
        safe_context(),
        shell_running_cmd(),
        100,
    );
    assert_eq!(
        click_past_text,
        Some(ClickCursorPlan::Immediate(b"\x1b[C".repeat(5)))
    );

    for (top, mid, bot) in [
        (
            "┌──────────────────────┐",
            "│ > square box         │",
            "└──────────────────────┘",
        ),
        (
            "┏━━━━━━━━━━━━━━━━━━━━━━┓",
            "┃ > heavy box          ┃",
            "┗━━━━━━━━━━━━━━━━━━━━━━┛",
        ),
        (
            "╔══════════════════════╗",
            "║ > double box         ║",
            "╚══════════════════════╝",
        ),
    ] {
        let box_snap = snapshot_from_lines(&[top, mid, bot], 24, TerminalCursor::new(8, 1, true));
        let region = detect_tui_prompt_box_at(&box_snap, 1)
            .ok_or_else(|| CoreError::backend("test", "expected unicode box family"))?;
        assert_eq!(region.box_top, 1);
        assert_eq!(region.box_bottom, 1);
        assert_eq!(
            region.row_span(1).map(|s| (s.min_col, s.max_col)),
            Some((4, 22))
        );
    }
    Ok(())
}

#[test]
fn soft_wrapped_rows_never_emit_up_down_and_box_bounds_block_out_of_box_moves()
-> Result<(), CoreError> {
    let mut wrapped_in_box = snapshot_from_lines(
        &[
            "────────────────────",
            "❯ 0123456789abcdefgh",
            "  ijklmn",
            "────────────────────",
        ],
        20,
        TerminalCursor::new(8, 2, true),
    );
    if let Some(meta) = wrapped_in_box.row_meta.get_mut(1) {
        meta.wrapped = true;
    }

    let plan = plan_click_cursor_move(
        SessionId::new(1),
        &wrapped_in_box,
        TerminalCellPoint { col: 4, row: 1 },
        ClickCursorTrigger::PlainClick,
        safe_context(),
        shell_running_cmd(),
        50,
    );
    let Some(ClickCursorPlan::Immediate(bytes)) = plan else {
        return Err(CoreError::backend(
            "test",
            format!("expected Immediate Left arrows, got {plan:?}"),
        ));
    };
    assert!(!bytes.windows(3).any(|w| w == b"\x1b[A" || w == b"\x1b[B"));
    assert!(bytes.starts_with(b"\x1b[D"));

    let mut intermediate_wrap = snapshot_from_lines(
        &[
            "────────────────────",
            "❯ first line",
            "  wrapped middle row",
            "  continuation tail",
            "────────────────────",
        ],
        20,
        TerminalCursor::new(5, 1, true),
    );
    if let Some(meta) = intermediate_wrap.row_meta.get_mut(2) {
        meta.wrapped = true;
    }
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &intermediate_wrap,
            TerminalCellPoint { col: 5, row: 3 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            50,
        ),
        None
    );

    let box_bounds_snap = snapshot_from_lines(
        &[
            "────────────────────",
            "❯ top line",
            "  bottom line",
            "────────────────────",
        ],
        20,
        TerminalCursor::new(5, 1, true),
    );
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &box_bounds_snap,
            TerminalCellPoint { col: 5, row: 0 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            50,
        ),
        None
    );

    let mut at_bottom = box_bounds_snap;
    at_bottom.cursor.row = 2;
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &at_bottom,
            TerminalCellPoint { col: 5, row: 3 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            50,
        ),
        None
    );
    Ok(())
}

#[test]
fn two_phase_move_converges_over_short_intermediate_row_checks_timeout_boundaries_and_aborts_on_mismatch()
-> Result<(), CoreError> {
    let rule = "─".repeat(40);
    let mut initial = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ a very long first line of prompt",
            "  hi",
            "  another very long third line here",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(0, 0, false),
    );
    set_cell_inverse(&mut initial, 1, 30);

    let plan = plan_click_cursor_move(
        SessionId::new(7),
        &initial,
        TerminalCellPoint { col: 25, row: 3 },
        ClickCursorTrigger::PlainClick,
        safe_context(),
        shell_running_cmd(),
        1_000,
    )
    .ok_or_else(|| CoreError::backend("test", "expected 2-phase plan"))?;

    let (initial_bytes, pending) = match plan {
        ClickCursorPlan::TwoPhase {
            initial_bytes,
            pending,
        } => (initial_bytes, pending),
        ClickCursorPlan::Immediate(_) => {
            return Err(CoreError::backend("test", "expected TwoPhase plan"));
        }
    };
    assert_eq!(initial_bytes, b"\x1b[B\x1b[B");
    assert_eq!(pending.deadline_ms, 1_000 + PENDING_CURSOR_MOVE_TIMEOUT_MS);

    assert_eq!(
        evaluate_pending_cursor_move(&pending, &initial, safe_context(), 1_020),
        PendingCursorResolution::Waiting
    );

    let mut redrawn = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ a very long first line of prompt",
            "  hi",
            "  another very long third line here",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(0, 0, false),
    );
    set_cell_inverse(&mut redrawn, 3, 4);

    assert_eq!(
        resolve_pending_cursor_move(
            &pending,
            &redrawn,
            safe_context(),
            1_000 + PENDING_CURSOR_MOVE_TIMEOUT_MS - 1,
        ),
        Some(b"\x1b[C".repeat(21))
    );
    assert_eq!(
        resolve_pending_cursor_move(
            &pending,
            &redrawn,
            safe_context(),
            1_000 + PENDING_CURSOR_MOVE_TIMEOUT_MS,
        ),
        None
    );

    let mut wrong_row = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ a very long first line of prompt",
            "  hi",
            "  another very long third line here",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(0, 0, false),
    );
    set_cell_inverse(&mut wrong_row, 2, 4);
    assert_eq!(
        evaluate_pending_cursor_move(&pending, &wrong_row, safe_context(), 1_050),
        PendingCursorResolution::Abort
    );
    assert_eq!(
        resolve_pending_cursor_move(&pending, &wrong_row, safe_context(), 1_050),
        None
    );
    Ok(())
}

#[test]
fn runtime_fixes_osc133_c_lockout_survives_same_size_resize_and_spinner_ticks_and_cancels_correctly()
-> Result<(), CoreError> {
    let (mut runtime, session_id) = build_sim_runtime(40, 8)?;
    let rule = "─".repeat(36);

    let claude_frame = format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07claude\x1b]133;C\x07\x1b[2J\x1b[?25l\
         \x1b[1;1HAgent output row\
         \x1b[2;1H{rule}\
         \x1b[3;1H❯ first line of \x1b[7mp\x1b[27mrompt\
         \x1b[4;1H  hi\
         \x1b[5;1H  third line long text here\
         \x1b[6;1H{rule}"
    );
    runtime
        .session_backend_mut()
        .push_output(session_id, claude_frame.into_bytes())?;
    runtime.pump_events_at(100)?;

    let snap = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing snapshot"))?;

    assert!(!runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 5, row: 0 },
        &snap,
        ClickCursorTrigger::PlainClick,
    )?);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some([].as_slice())
    );

    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 15, row: 4 },
        &snap,
        ClickCursorTrigger::PlainClick,
    )?);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(b"\x1b[B\x1b[B".as_slice())
    );
    assert!(runtime.has_pending_cursor_move());
    assert_eq!(
        runtime.next_timer_deadline_ms(100),
        Some(100 + PENDING_CURSOR_MOVE_TIMEOUT_MS)
    );

    runtime.resize_viewport(TerminalSize::new(40, 8, 8, 16)?)?;
    assert!(runtime.has_pending_cursor_move());

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b[1;1HAgent output ...".to_vec())?;
    runtime.pump_events_at(120)?;
    assert!(runtime.has_pending_cursor_move());

    let redraw_after_down = "\x1b[3;1H❯ first line of prompt\
         \x1b[5;1H  th\x1b[7mi\x1b[27mrd line long text here";
    runtime
        .session_backend_mut()
        .push_output(session_id, redraw_after_down.as_bytes().to_vec())?;
    runtime.pump_events_at(140)?;

    let expected_total: Vec<u8> = [b"\x1b[B\x1b[B".as_slice(), &b"\x1b[C".repeat(11)].concat();
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(expected_total.as_slice())
    );
    assert!(!runtime.has_pending_cursor_move());

    let snap2 = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing snap2"))?;
    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 5, row: 2 },
        &snap2,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime.has_pending_cursor_move());

    let key_a = TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    };
    runtime.send_key_to_active(&key_a)?;
    assert!(!runtime.has_pending_cursor_move());

    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 5, row: 2 },
        &snap2,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime.has_pending_cursor_move());
    runtime.scroll_active_viewport(TerminalScroll::Delta(-1))?;
    assert!(!runtime.has_pending_cursor_move());
    runtime.scroll_active_viewport(TerminalScroll::Bottom)?;

    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 5, row: 2 },
        &snap2,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime.has_pending_cursor_move());
    runtime.resize_viewport(TerminalSize::new(50, 10, 8, 16)?)?;
    assert!(!runtime.has_pending_cursor_move());

    let (mut runtime2, s1) = build_sim_runtime(40, 8)?;
    let s2 = runtime2.spawn_local_session("second".into(), None)?;
    runtime2.focus_session(s1)?;
    runtime2.session_backend_mut().push_output(
        s1,
        b"\x1b]133;A\x07$ \x1b]133;B\x07cargo build\x1b]133;C\x07\r\n   Compiling owo-mux".to_vec(),
    )?;
    runtime2.pump_events_at(20)?;
    let build_snap = runtime2
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing build snap"))?;
    assert!(!runtime2.click_to_position_active_cursor(
        TerminalCellPoint { col: 5, row: 1 },
        &build_snap,
        ClickCursorTrigger::PlainClick,
    )?);
    assert_eq!(
        runtime2.session_backend().written_input(s1),
        Some([].as_slice())
    );

    let claude_s1 = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1H{rule}\x1b[2;1H❯ alpha\x1b[7m \x1b[27m\x1b[3;1H  beta\x1b[4;1H{rule}"
    );
    runtime2
        .session_backend_mut()
        .push_output(s1, claude_s1.into_bytes())?;
    runtime2.pump_events_at(50)?;
    let claude_snap = runtime2
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing claude snap"))?;
    assert!(runtime2.click_to_position_active_cursor(
        TerminalCellPoint { col: 3, row: 2 },
        &claude_snap,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime2.has_pending_cursor_move());
    runtime2.focus_session(s2)?;
    assert!(!runtime2.has_pending_cursor_move());

    let surface = TerminalMouseSurface::with_uniform_padding(320, 128, 8, 16, 0);
    let mouse_ev = TerminalMouseEvent {
        action: TerminalMouseAction::Press,
        button: Some(TerminalMouseButton::Left),
        modifiers: KeyModifiers::default(),
        surface_x_px: 10.0,
        surface_y_px: 10.0,
        cell: TerminalCellPoint { col: 1, row: 1 },
        any_button_pressed: true,
    };
    let _ = runtime2.send_mouse_event_to_active(&mouse_ev, surface)?;
    Ok(())
}

#[test]
fn cmd_line_editing_shortcuts_emit_emacs_bytes_on_primary_and_ignore_alternate_screen()
-> Result<(), CoreError> {
    let cases = [
        ("backspace", vec![0x15]),
        ("delete", vec![0x0B]),
        ("left", vec![0x01]),
        ("right", vec![0x05]),
    ];

    for (key, expected) in &cases {
        let input = TerminalKeyInput {
            key: (*key).into(),
            key_char: None,
            modifiers: KeyModifiers {
                platform: true,
                ..KeyModifiers::default()
            },
        };
        assert_eq!(
            encode_primary_screen_cmd_shortcut(&input, false),
            Some(expected.clone())
        );
        assert_eq!(encode_primary_screen_cmd_shortcut(&input, true), None);

        let with_shift = TerminalKeyInput {
            modifiers: KeyModifiers {
                platform: true,
                shift: true,
                ..KeyModifiers::default()
            },
            ..input.clone()
        };
        assert_eq!(encode_primary_screen_cmd_shortcut(&with_shift, false), None);
    }

    let cmd_c = TerminalKeyInput {
        key: "c".into(),
        key_char: Some("c".into()),
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    assert_eq!(encode_primary_screen_cmd_shortcut(&cmd_c, false), None);

    let (mut runtime, session_id) = build_sim_runtime(40, 6)?;
    let cmd_left = TerminalKeyInput {
        key: "left".into(),
        key_char: None,
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    let cmd_right = TerminalKeyInput {
        key: "right".into(),
        key_char: None,
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    let cmd_backspace = TerminalKeyInput {
        key: "backspace".into(),
        key_char: None,
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };
    let cmd_delete = TerminalKeyInput {
        key: "delete".into(),
        key_char: None,
        modifiers: KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        },
    };

    assert!(runtime.send_key_to_active(&cmd_left)?);
    assert!(runtime.send_key_to_active(&cmd_right)?);
    assert!(runtime.send_key_to_active(&cmd_backspace)?);
    assert!(runtime.send_key_to_active(&cmd_delete)?);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some([0x01u8, 0x05, 0x15, 0x0B].as_slice())
    );

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b[?1049h".to_vec())?;
    runtime.pump_events_at(10)?;
    assert!(runtime.active_screen_is_alternate()?);
    assert!(!runtime.send_key_to_active(&cmd_left)?);
    assert!(!runtime.send_key_to_active(&cmd_right)?);
    assert!(!runtime.send_key_to_active(&cmd_backspace)?);
    assert!(!runtime.send_key_to_active(&cmd_delete)?);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some([0x01u8, 0x05, 0x15, 0x0B].as_slice())
    );

    let mut osc_snap = TerminalSnapshot {
        cols: 20,
        rows: 1,
        cells: vec![TerminalCell::blank(); 20],
        row_meta: vec![TerminalRowMeta::default()],
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(5, 0, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    };
    if let Some(cell) = osc_snap.cells.get_mut(0) {
        *cell = TerminalCell {
            glyph: CellGlyph::from_char('$'),
            semantic_content: CellSemanticContent::Prompt,
            ..TerminalCell::blank()
        };
    }
    if let Some(cell) = osc_snap.cells.get_mut(2) {
        *cell = TerminalCell {
            glyph: CellGlyph::from_char('h'),
            semantic_content: CellSemanticContent::Input,
            ..TerminalCell::blank()
        };
    }
    assert_eq!(
        detect_prompt_region(
            &osc_snap,
            0,
            ClickCursorTrigger::PlainClick,
            shell_at_prompt()
        )
        .map(|r| r.layer),
        Some(PromptRegionLayer::Osc133)
    );
    Ok(())
}

#[test]
fn verifies_hard_safety_gates_decckm_echoed_boxes_osc133_boundaries_and_shaded_inverse_edges()
-> Result<(), CoreError> {
    let heavy_rule = "━".repeat(30);
    let double_rule = "═".repeat(30);
    let mut echoed_and_live = snapshot_from_lines(
        &[
            heavy_rule.as_str(),
            "❯ old echoed prompt",
            heavy_rule.as_str(),
            "assistant response",
            double_rule.as_str(),
            "❯ live first line",
            "live flush-left second",
            double_rule.as_str(),
        ],
        30,
        TerminalCursor::new(0, 0, false),
    );
    set_cell_inverse(&mut echoed_and_live, 5, 10);

    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &echoed_and_live,
            TerminalCellPoint { col: 5, row: 1 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let live_region = detect_tui_prompt_box_at(&echoed_and_live, 6)
        .ok_or_else(|| CoreError::backend("test", "expected double-rule live box"))?;
    assert_eq!(
        live_region.row_span(6).map(|s| (s.min_col, s.max_col)),
        Some((0, 29))
    );

    let (active_region, active_cursor) = detect_active_prompt_region(&echoed_and_live)
        .ok_or_else(|| CoreError::backend("test", "expected active prompt region"))?;
    assert_eq!(active_region.box_top, 5);
    assert_eq!(active_region.box_bottom, 6);
    assert_eq!(
        active_cursor,
        EffectiveCursor {
            point: TerminalCellPoint { col: 10, row: 5 },
            source: CursorSource::SoftwareInverse,
        }
    );

    let decckm_ctx = ClickCursorContext {
        application_cursor_keys: true,
        ..safe_context()
    };
    let Some(ClickCursorPlan::TwoPhase {
        initial_bytes,
        pending,
    }) = plan_click_cursor_move(
        SessionId::new(1),
        &echoed_and_live,
        TerminalCellPoint { col: 5, row: 6 },
        ClickCursorTrigger::OptionClick,
        decckm_ctx,
        shell_running_cmd(),
        100,
    )
    else {
        return Err(CoreError::backend("test", "expected DECCKM TwoPhase plan"));
    };
    assert_eq!(initial_bytes, b"\x1bOB");

    let mut redrawn_live = snapshot_from_lines(
        &[
            heavy_rule.as_str(),
            "❯ old echoed prompt",
            heavy_rule.as_str(),
            "assistant response",
            double_rule.as_str(),
            "❯ live first line",
            "live flush-left second",
            double_rule.as_str(),
        ],
        30,
        TerminalCursor::new(0, 0, false),
    );
    set_cell_inverse(&mut redrawn_live, 6, 10);
    assert_eq!(
        resolve_pending_cursor_move(&pending, &redrawn_live, decckm_ctx, 150),
        Some(b"\x1bOD".repeat(5))
    );

    for blocked_ctx in [
        ClickCursorContext {
            mouse_tracking_enabled: true,
            ..safe_context()
        },
        ClickCursorContext {
            active_screen_is_alternate: true,
            ..safe_context()
        },
        ClickCursorContext {
            viewport_is_active: false,
            ..safe_context()
        },
    ] {
        assert_eq!(
            plan_click_cursor_move(
                SessionId::new(1),
                &echoed_and_live,
                TerminalCellPoint { col: 5, row: 6 },
                ClickCursorTrigger::OptionClick,
                blocked_ctx,
                shell_running_cmd(),
                100,
            ),
            None
        );
        assert_eq!(
            resolve_pending_cursor_move(&pending, &redrawn_live, blocked_ctx, 150),
            None
        );
    }

    let shade = TerminalRgb {
        r: 0x1E,
        g: 0x24,
        b: 0x30,
    };
    let mut shaded_flush_left = snapshot_from_lines(
        &["› shaded line one", "shaded line two"],
        30,
        TerminalCursor::new(0, 0, false),
    );
    shade_row_range(&mut shaded_flush_left, 0, 0, 29, shade);
    shade_row_range(&mut shaded_flush_left, 1, 0, 29, shade);
    if let Some(cell) = shaded_flush_left
        .row_cells_mut(1)
        .and_then(|row| row.get_mut(0))
    {
        cell.style.bg = None;
        cell.style.inverse = true;
    }
    let shaded_region = detect_tui_prompt_box_at(&shaded_flush_left, 1)
        .ok_or_else(|| CoreError::backend("test", "expected shaded box with flush-left inverse"))?;
    assert_eq!(
        locate_effective_cursor(&shaded_flush_left, &shaded_region),
        Some(EffectiveCursor {
            point: TerminalCellPoint { col: 0, row: 1 },
            source: CursorSource::SoftwareInverse,
        })
    );

    let mut back_to_back_shell = snapshot_from_lines(
        &["$ cd foo", "$ echo bar"],
        20,
        TerminalCursor::new(10, 1, true),
    );
    for row in 0..=1 {
        for col in 0..2 {
            if let Some(cell) = back_to_back_shell
                .row_cells_mut(row)
                .and_then(|r| r.get_mut(col))
            {
                cell.semantic_content = CellSemanticContent::Prompt;
            }
        }
        for col in 2..10 {
            if let Some(cell) = back_to_back_shell
                .row_cells_mut(row)
                .and_then(|r| r.get_mut(col))
            {
                cell.semantic_content = CellSemanticContent::Input;
            }
        }
    }
    assert_eq!(detect_osc133_prompt_region(&back_to_back_shell, 0), None);
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(2),
            &back_to_back_shell,
            TerminalCellPoint { col: 4, row: 0 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_at_prompt(),
            200,
        ),
        None
    );

    let untagged_prompt = snapshot_from_lines(
        &["$ echo after clear"],
        24,
        TerminalCursor::new(18, 0, true),
    );
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(2),
            &untagged_prompt,
            TerminalCellPoint { col: 5, row: 0 },
            ClickCursorTrigger::PlainClick,
            safe_context(),
            shell_at_prompt(),
            200,
        ),
        Some(ClickCursorPlan::Immediate(b"\x1b[D".repeat(13)))
    );

    let mut osc_multiline = snapshot_from_lines(
        &["$ first input", "  second input"],
        20,
        TerminalCursor::new(5, 0, true),
    );
    for col in 0..2 {
        if let Some(cell) = osc_multiline.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..13 {
        if let Some(cell) = osc_multiline.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    for col in 0..14 {
        if let Some(cell) = osc_multiline.row_cells_mut(1).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    let Some(ClickCursorPlan::TwoPhase {
        initial_bytes: osc_phase1,
        pending: osc_pending,
    }) = plan_click_cursor_move(
        SessionId::new(2),
        &osc_multiline,
        TerminalCellPoint { col: 8, row: 1 },
        ClickCursorTrigger::PlainClick,
        safe_context(),
        shell_at_prompt(),
        200,
    )
    else {
        return Err(CoreError::backend(
            "test",
            "expected OSC 133 multi-line TwoPhase plan",
        ));
    };
    assert_eq!(osc_phase1, b"\x1b[B");
    assert_eq!(osc_pending.region_layer, PromptRegionLayer::Osc133);
    osc_multiline.cursor.row = 1;
    osc_multiline.cursor.col = 5;
    assert_eq!(
        resolve_pending_cursor_move(&osc_pending, &osc_multiline, safe_context(), 240),
        Some(b"\x1b[C".repeat(3))
    );

    let mut sim_term = SimTerminalBackend::new(TerminalSize::new(20, 2, 8, 16)?);
    sim_term.feed_bytes(b"\x1b[38;2;7;0;42mA")?;
    let sgr_snap = sim_term.snapshot()?;
    let cell_a = sgr_snap
        .cell(0, 0)
        .ok_or_else(|| CoreError::backend("test", "missing cell A"))?;
    assert!(!cell_a.style.inverse);
    assert_eq!(cell_a.style.bg, None);
    Ok(())
}

#[test]
fn runtime_expires_timed_out_pending_move_and_blocks_cat_and_sleep_under_osc133_c()
-> Result<(), CoreError> {
    let (mut runtime, session_id) = build_sim_runtime(40, 8)?;
    let rule = "─".repeat(36);

    for cmd in ["cat", "sleep 30"] {
        let output =
            format!("\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07{cmd}\x1b]133;C\x07\r\nwaiting");
        runtime
            .session_backend_mut()
            .push_output(session_id, output.into_bytes())?;
        runtime.pump_events_at(10)?;
        let snap = runtime
            .active_snapshot()?
            .ok_or_else(|| CoreError::backend("test", "missing cmd snap"))?;
        assert!(!runtime.click_to_position_active_cursor(
            TerminalCellPoint { col: 2, row: 1 },
            &snap,
            ClickCursorTrigger::PlainClick,
        )?);
    }
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some([].as_slice())
    );

    let frame = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1H{rule}\x1b[2;1H❯ alpha\x1b[7m \x1b[27m\x1b[3;1H  beta gamma\x1b[4;1H{rule}"
    );
    runtime
        .session_backend_mut()
        .push_output(session_id, frame.into_bytes())?;
    runtime.pump_events_at(100)?;
    let snap = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing box snap"))?;
    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 10, row: 2 },
        &snap,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime.has_pending_cursor_move());

    runtime.pump_events_at(100 + PENDING_CURSOR_MOVE_TIMEOUT_MS)?;
    assert!(!runtime.has_pending_cursor_move());

    let late_redraw = "\x1b[2;1H❯ alpha \x1b[3;1H  \x1b[7mb\x1b[27meta gamma";
    runtime
        .session_backend_mut()
        .push_output(session_id, late_redraw.as_bytes().to_vec())?;
    runtime.pump_events_at(100 + PENDING_CURSOR_MOVE_TIMEOUT_MS + 10)?;
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(b"\x1b[B".as_slice())
    );

    let snap2 = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing snap2"))?;
    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 4, row: 1 },
        &snap2,
        ClickCursorTrigger::PlainClick,
    )?);
    assert!(runtime.has_pending_cursor_move());
    runtime.set_window_focused(false)?;
    assert!(!runtime.has_pending_cursor_move());
    Ok(())
}

fn char_selection(start_row: u16, start_col: u16, end_row: u16, end_col: u16) -> TerminalSelection {
    TerminalSelection::new(
        TerminalCellPoint {
            col: start_col,
            row: start_row,
        },
        TerminalCellPoint {
            col: end_col,
            row: end_row,
        },
        TerminalSelectionMode::Character,
    )
}

#[test]
fn plans_atomic_single_line_and_soft_wrapped_selection_delete_with_wide_chars_overshoot_and_step_cap()
-> Result<(), CoreError> {
    let mut osc_snap = snapshot_from_lines(
        &["$ echo hello world"],
        30,
        TerminalCursor::new(18, 0, true),
    );
    for col in 0..2 {
        if let Some(cell) = osc_snap.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..18 {
        if let Some(cell) = osc_snap.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }

    let mut expected_hello = b"\x1b[D".repeat(6);
    expected_hello.extend_from_slice(&[0x7F; 5]);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &osc_snap,
            &char_selection(0, 7, 0, 11),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(expected_hello))
    );

    let mut osc_cursor_start = osc_snap.clone();
    osc_cursor_start.cursor.col = 2;
    let mut expected_world = b"\x1b[C".repeat(16);
    expected_world.extend_from_slice(&[0x7F; 5]);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &osc_cursor_start,
            &char_selection(0, 13, 0, 29),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(expected_world))
    );

    let mut expected_echo = b"\x1b[D".repeat(12);
    expected_echo.extend_from_slice(&[0x7F; 4]);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &osc_snap,
            &char_selection(0, 0, 0, 5),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(expected_echo))
    );

    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &osc_snap,
            &char_selection(0, 0, 0, 1),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        None
    );

    let plain_prompt =
        snapshot_from_lines(&["❯ hello world"], 28, TerminalCursor::new(13, 0, true));
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &plain_prompt,
            &char_selection(0, 0, 0, 27),
            safe_context(),
            PromptShellState::default(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(vec![0x7F; 11]))
    );

    let mut wrapped_wide = TerminalSnapshot::blank(8, 2);
    wrapped_wide.cursor = TerminalCursor::new(4, 1, true);
    if let Some(meta) = wrapped_wide.row_meta.get_mut(0) {
        meta.wrapped = true;
    }
    let row0_cells = [
        ('$', 1, CellSemanticContent::Prompt),
        (' ', 1, CellSemanticContent::Prompt),
        ('a', 1, CellSemanticContent::Input),
        ('漢', 2, CellSemanticContent::Input),
        ('\0', 0, CellSemanticContent::Input),
        ('字', 2, CellSemanticContent::Input),
        ('\0', 0, CellSemanticContent::Input),
        ('b', 1, CellSemanticContent::Input),
    ];
    for (col, (ch, width, semantic)) in row0_cells.into_iter().enumerate() {
        if let Some(cell) = wrapped_wide.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            *cell = TerminalCell {
                glyph: CellGlyph::from_char(ch),
                style: TerminalCellStyle::default(),
                display_width: width,
                semantic_content: semantic,
            };
        }
    }
    let row1_cells = [
        ('🚀', 2, CellSemanticContent::Input),
        ('\0', 0, CellSemanticContent::Input),
        ('c', 1, CellSemanticContent::Input),
        ('d', 1, CellSemanticContent::Input),
    ];
    for (col, (ch, width, semantic)) in row1_cells.into_iter().enumerate() {
        if let Some(cell) = wrapped_wide.row_cells_mut(1).and_then(|r| r.get_mut(col)) {
            *cell = TerminalCell {
                glyph: CellGlyph::from_char(ch),
                style: TerminalCellStyle::default(),
                display_width: width,
                semantic_content: semantic,
            };
        }
    }
    let decckm_ctx = ClickCursorContext {
        application_cursor_keys: true,
        ..safe_context()
    };
    let mut expected_wrapped = b"\x1bOD".to_vec();
    expected_wrapped.extend_from_slice(&[0x7F; 5]);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &wrapped_wide,
            &char_selection(0, 3, 1, 2),
            decckm_ctx,
            shell_at_prompt(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(expected_wrapped))
    );

    let build_wrapped_line = |char_count: usize| -> TerminalSnapshot {
        let cols: u16 = 64;
        let rows_needed = (char_count / usize::from(cols)) + 1;
        let rows_u16 = u16::try_from(rows_needed).unwrap_or(1);
        let mut snap = TerminalSnapshot::blank(cols, rows_u16);
        for idx in 0..char_count {
            let r = idx / usize::from(cols);
            let c = idx % usize::from(cols);
            if let Some(cell) = snap.row_cells_mut(r).and_then(|row| row.get_mut(c)) {
                cell.glyph = CellGlyph::from_char('x');
                cell.semantic_content = CellSemanticContent::Input;
            }
        }
        for r in 0..rows_needed.saturating_sub(1) {
            if let Some(meta) = snap.row_meta.get_mut(r) {
                meta.wrapped = true;
            }
        }
        snap.cursor = TerminalCursor::new(
            u16::try_from(char_count % usize::from(cols)).unwrap_or(0),
            u16::try_from(char_count / usize::from(cols)).unwrap_or(0),
            true,
        );
        snap
    };

    let at_cap_snap = build_wrapped_line(MAX_SELECTION_DELETE_STEPS);
    let last_row_cap = u16::try_from((MAX_SELECTION_DELETE_STEPS - 1) / 64).unwrap_or(0);
    let last_col_cap = u16::try_from((MAX_SELECTION_DELETE_STEPS - 1) % 64).unwrap_or(0);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &at_cap_snap,
            &char_selection(0, 0, last_row_cap, last_col_cap),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(vec![
            0x7F;
            MAX_SELECTION_DELETE_STEPS
        ]))
    );

    let over_cap = MAX_SELECTION_DELETE_STEPS + 1;
    let over_cap_snap = build_wrapped_line(over_cap);
    let last_row_over = u16::try_from((over_cap - 1) / 64).unwrap_or(0);
    let last_col_over = u16::try_from((over_cap - 1) % 64).unwrap_or(0);
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &over_cap_snap,
            &char_selection(0, 0, last_row_over, last_col_over),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        None
    );
    Ok(())
}

#[test]
fn plans_and_converges_3_phase_multi_row_delete_across_claude_codex_agy_and_osc133()
-> Result<(), CoreError> {
    let rule = "─".repeat(40);
    let mut claude_initial = snapshot_from_lines(
        &[
            "Agent response above",
            rule.as_str(),
            "❯ alpha beta",
            "  gamma delta",
            "  epsilon zeta",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 6, false),
    );
    set_cell_inverse(&mut claude_initial, 2, 4);

    let Some(SelectionDeletePlan::ClosedLoop(mut job)) = plan_selection_delete(
        SessionId::new(1),
        &claude_initial,
        &char_selection(2, 8, 4, 8),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected ClosedLoop multi-row delete plan for Claude Code box",
        ));
    };
    assert_eq!(job.region_layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(job.phase, SelectionDeletePhase::Phase1VerticalMove);
    assert_eq!(job.deadline_ms, 100 + SELECTION_DELETE_TIMEOUT_MS);
    assert_eq!(job.n_lower, 22);
    assert_eq!(job.initial_bytes, b"\x1b[B\x1b[B");

    assert_eq!(
        advance_selection_delete(&mut job, &claude_initial, safe_context(), 110),
        SelectionDeleteStep::Waiting
    );

    let mut claude_after_down = snapshot_from_lines(
        &[
            "Agent response above",
            rule.as_str(),
            "❯ alpha beta",
            "  gamma delta",
            "  epsilon zeta",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 6, false),
    );
    set_cell_inverse(&mut claude_after_down, 4, 4);
    assert_eq!(
        advance_selection_delete(&mut job, &claude_after_down, safe_context(), 130),
        SelectionDeleteStep::WriteBytes(b"\x1b[C".repeat(5))
    );
    assert_eq!(job.phase, SelectionDeletePhase::Phase1VerifyArrival);

    let mut claude_at_end = snapshot_from_lines(
        &[
            "Agent response above",
            rule.as_str(),
            "❯ alpha beta",
            "  gamma delta",
            "  epsilon zeta",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 6, false),
    );
    set_cell_inverse(&mut claude_at_end, 4, 9);
    assert_eq!(
        advance_selection_delete(&mut job, &claude_at_end, safe_context(), 160),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 22])
    );
    assert_eq!(job.phase, SelectionDeletePhase::Phase3Converging);

    assert_eq!(
        advance_selection_delete(&mut job, &claude_at_end, safe_context(), 170),
        SelectionDeleteStep::Waiting
    );

    let mut claude_shifted_down_partial = snapshot_from_lines(
        &[
            "Agent response above",
            "blank padding 1",
            "blank padding 2",
            rule.as_str(),
            "❯ alpha be zeta",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 6, false),
    );
    set_cell_inverse(&mut claude_shifted_down_partial, 4, 10);
    assert_eq!(
        advance_selection_delete(&mut job, &claude_shifted_down_partial, safe_context(), 220),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 2])
    );

    let mut claude_converged = snapshot_from_lines(
        &[
            "Agent response above",
            "blank padding 1",
            "blank padding 2",
            rule.as_str(),
            "❯ alpha  zeta",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        40,
        TerminalCursor::new(0, 6, false),
    );
    set_cell_inverse(&mut claude_converged, 4, 8);
    assert_eq!(
        advance_selection_delete(&mut job, &claude_converged, safe_context(), 260),
        SelectionDeleteStep::Complete
    );

    let shade = TerminalRgb {
        r: 0x24,
        g: 0x29,
        b: 0x36,
    };
    let mut codex_initial = snapshot_from_lines(
        &[
            "agent output",
            " › alpha beta gamma",
            "   delta epsilon",
            "   zeta eta",
            "status footer",
        ],
        28,
        TerminalCursor::new(11, 3, true),
    );
    for row in 1..=3 {
        shade_row_range(&mut codex_initial, row, 0, 27, shade);
    }
    let Some(SelectionDeletePlan::ClosedLoop(mut codex_job)) = plan_selection_delete(
        SessionId::new(2),
        &codex_initial,
        &char_selection(2, 6, 3, 10),
        safe_context(),
        shell_running_cmd(),
        200,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected Codex ClosedLoop plan starting directly in Phase 2/3",
        ));
    };
    assert_eq!(codex_job.phase, SelectionDeletePhase::Phase3Converging);
    assert_eq!(codex_job.n_lower, 18);
    assert_eq!(codex_job.initial_bytes, vec![0x7F; 18]);

    let mut codex_reflowed_partial = snapshot_from_lines(
        &[
            "agent output",
            "agent output 2",
            "agent output 3",
            " › alpha beta gamma delt",
            "status footer",
        ],
        28,
        TerminalCursor::new(24, 3, true),
    );
    shade_row_range(&mut codex_reflowed_partial, 3, 0, 27, shade);
    assert_eq!(
        advance_selection_delete(&mut codex_job, &codex_reflowed_partial, safe_context(), 250),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 1])
    );

    let mut codex_reflowed_done = snapshot_from_lines(
        &[
            "agent output",
            "agent output 2",
            "agent output 3",
            " › alpha beta gamma del",
            "status footer",
        ],
        28,
        TerminalCursor::new(23, 3, true),
    );
    shade_row_range(&mut codex_reflowed_done, 3, 0, 27, shade);
    assert_eq!(
        advance_selection_delete(&mut codex_job, &codex_reflowed_done, safe_context(), 280),
        SelectionDeleteStep::Complete
    );

    let agy_box = snapshot_from_lines(
        &[
            "╭────────────────────────╮",
            "│ > first line           │",
            "│   second line          │",
            "╰────────────────────────╯",
        ],
        26,
        TerminalCursor::new(15, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut agy_job)) = plan_selection_delete(
        SessionId::new(3),
        &agy_box,
        &char_selection(1, 10, 2, 14),
        safe_context(),
        shell_running_cmd(),
        300,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected agy Unicode box ClosedLoop plan",
        ));
    };
    assert_eq!(agy_job.n_lower, 15);
    assert_eq!(agy_job.initial_bytes, vec![0x7F; 15]);
    let agy_after = snapshot_from_lines(
        &[
            "╭────────────────────────╮",
            "│ > first                │",
            "╰────────────────────────╯",
        ],
        26,
        TerminalCursor::new(10, 1, true),
    );
    assert_eq!(
        advance_selection_delete(&mut agy_job, &agy_after, safe_context(), 340),
        SelectionDeleteStep::Complete
    );

    let mut osc_multi = snapshot_from_lines(
        &["$ first line", "  second line"],
        24,
        TerminalCursor::new(13, 1, true),
    );
    for col in 0..2 {
        if let Some(cell) = osc_multi.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..12 {
        if let Some(cell) = osc_multi.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    for col in 0..13 {
        if let Some(cell) = osc_multi.row_cells_mut(1).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    let Some(SelectionDeletePlan::ClosedLoop(mut osc_job)) = plan_selection_delete(
        SessionId::new(4),
        &osc_multi,
        &char_selection(0, 8, 1, 12),
        safe_context(),
        shell_at_prompt(),
        400,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected OSC 133 multi-row ClosedLoop plan",
        ));
    };
    assert_eq!(osc_job.region_layer, PromptRegionLayer::Osc133);
    assert_eq!(osc_job.n_lower, 17);
    let mut osc_after_burst =
        snapshot_from_lines(&["$ first l"], 24, TerminalCursor::new(9, 0, true));
    for col in 0..2 {
        if let Some(cell) = osc_after_burst
            .row_cells_mut(0)
            .and_then(|r| r.get_mut(col))
        {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..9 {
        if let Some(cell) = osc_after_burst
            .row_cells_mut(0)
            .and_then(|r| r.get_mut(col))
        {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    assert_eq!(
        advance_selection_delete(&mut osc_job, &osc_after_burst, safe_context(), 430),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 1])
    );
    let mut osc_done = snapshot_from_lines(&["$ first "], 24, TerminalCursor::new(8, 0, true));
    for col in 0..2 {
        if let Some(cell) = osc_done.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..8 {
        if let Some(cell) = osc_done.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    assert_eq!(
        advance_selection_delete(&mut osc_job, &osc_done, safe_context(), 460),
        SelectionDeleteStep::Complete
    );
    Ok(())
}

#[test]
fn refuses_unsafe_modes_read_only_output_collapsed_chips_phase1_mismatch_and_phase3_divergence()
-> Result<(), CoreError> {
    let rule = "─".repeat(44);
    let mut box_snap = snapshot_from_lines(
        &[
            "read-only agent output line",
            rule.as_str(),
            "❯ hello world",
            "  second line",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        44,
        TerminalCursor::new(13, 3, true),
    );

    for blocked_ctx in [
        ClickCursorContext {
            active_screen_is_alternate: true,
            ..safe_context()
        },
        ClickCursorContext {
            mouse_tracking_enabled: true,
            active_screen_is_alternate: true,
            ..safe_context()
        },
        ClickCursorContext {
            viewport_is_active: false,
            ..safe_context()
        },
    ] {
        assert_eq!(
            plan_selection_delete(
                SessionId::new(1),
                &box_snap,
                &char_selection(2, 2, 2, 6),
                blocked_ctx,
                shell_running_cmd(),
                100,
            ),
            None
        );
    }

    let mouse_only_ctx = ClickCursorContext {
        mouse_tracking_enabled: true,
        ..safe_context()
    };
    let mut osc_mouse_snap =
        snapshot_from_lines(&["$ echo hello"], 24, TerminalCursor::new(12, 0, true));
    for col in 0..2 {
        if let Some(cell) = osc_mouse_snap.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..12 {
        if let Some(cell) = osc_mouse_snap.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &osc_mouse_snap,
            &char_selection(0, 2, 0, 11),
            mouse_only_ctx,
            shell_at_prompt(),
            100,
        ),
        None
    );
    let fallback_mouse_snap =
        snapshot_from_lines(&["❯ hello world"], 24, TerminalCursor::new(13, 0, true));
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &fallback_mouse_snap,
            &char_selection(0, 2, 0, 12),
            mouse_only_ctx,
            PromptShellState::default(),
            100,
        ),
        None
    );

    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &box_snap,
            &char_selection(0, 0, 0, 10),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &box_snap,
            &char_selection(0, 5, 2, 6),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &box_snap,
            &char_selection(3, 2, 5, 6),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let paste_chip_snap = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ check [Pasted text #1 +42 lines] now",
            "  more text",
            rule.as_str(),
        ],
        44,
        TerminalCursor::new(11, 2, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &paste_chip_snap,
            &char_selection(1, 8, 1, 33),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &paste_chip_snap,
            &char_selection(1, 10, 2, 5),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let image_chip_snap = snapshot_from_lines(
        &[rule.as_str(), "❯ see [Image #1] please", rule.as_str()],
        44,
        TerminalCursor::new(23, 1, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(1),
            &image_chip_snap,
            &char_selection(1, 6, 1, 15),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    box_snap.cursor = TerminalCursor::new(4, 2, true);
    let Some(SelectionDeletePlan::ClosedLoop(mut mismatch_job)) = plan_selection_delete(
        SessionId::new(1),
        &box_snap,
        &char_selection(2, 2, 3, 12),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend("test", "expected ClosedLoop job"));
    };
    assert_eq!(mismatch_job.phase, SelectionDeletePhase::Phase1VerticalMove);
    let mut wrong_col_after_horiz = box_snap.clone();
    wrong_col_after_horiz.cursor = TerminalCursor::new(4, 3, true);
    assert_eq!(
        advance_selection_delete(
            &mut mismatch_job,
            &wrong_col_after_horiz,
            safe_context(),
            120
        ),
        SelectionDeleteStep::WriteBytes(b"\x1b[C".repeat(9))
    );
    let mut wrong_landing = box_snap.clone();
    wrong_landing.cursor = TerminalCursor::new(8, 3, true);
    assert_eq!(
        advance_selection_delete(&mut mismatch_job, &wrong_landing, safe_context(), 150),
        SelectionDeleteStep::Abort
    );
    assert_eq!(mismatch_job.total_del_sent(), 0);

    box_snap.cursor = TerminalCursor::new(13, 3, true);
    let Some(SelectionDeletePlan::ClosedLoop(mut diverge_job)) = plan_selection_delete(
        SessionId::new(1),
        &box_snap,
        &char_selection(2, 8, 3, 12),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected ClosedLoop diverge job",
        ));
    };
    let overshot_snap = snapshot_from_lines(
        &[
            "read-only agent output line",
            rule.as_str(),
            "❯ hel",
            rule.as_str(),
            "  ? for shortcuts",
        ],
        44,
        TerminalCursor::new(5, 2, true),
    );
    assert_eq!(
        advance_selection_delete(&mut diverge_job, &overshot_snap, safe_context(), 150),
        SelectionDeleteStep::Abort
    );

    let Some(SelectionDeletePlan::ClosedLoop(mut timeout_job)) = plan_selection_delete(
        SessionId::new(1),
        &box_snap,
        &char_selection(2, 8, 3, 12),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected ClosedLoop timeout job",
        ));
    };
    assert_eq!(
        advance_selection_delete(
            &mut timeout_job,
            &box_snap,
            safe_context(),
            100 + SELECTION_DELETE_TIMEOUT_MS,
        ),
        SelectionDeleteStep::Abort
    );
    Ok(())
}

#[test]
fn runtime_drives_3_phase_selection_delete_cmd_x_and_cancels_mid_flight() -> Result<(), CoreError> {
    let (mut runtime, session_id) = build_sim_runtime(44, 10)?;
    let rule = "─".repeat(40);

    let shell_prompt = "\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07echo hello world";
    runtime
        .session_backend_mut()
        .push_output(session_id, shell_prompt.as_bytes().to_vec())?;
    runtime.pump_events_at(10)?;
    let snap = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing shell snap"))?;

    let cut = runtime.cut_active_selection(&char_selection(0, 7, 0, 11), &snap)?;
    assert_eq!(cut.as_deref(), Some("hello"));
    let mut expected_atomic = b"\x1b[D".repeat(6);
    expected_atomic.extend_from_slice(&[0x7F; 5]);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(expected_atomic.as_slice())
    );
    assert!(!runtime.has_pending_selection_delete());

    let chip_frame = format!(
        "\x1b[2J\x1b[H\x1b]133;C\x07agent output\r\n{rule}\r\n❯ [Pasted text #1 +42 lines]\r\n{rule}"
    );
    runtime
        .session_backend_mut()
        .push_output(session_id, chip_frame.into_bytes())?;
    runtime.pump_events_at(20)?;
    let chip_snap = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing chip snap"))?;
    let written_before_noop = runtime
        .session_backend()
        .written_input(session_id)
        .map_or(0, <[u8]>::len);

    assert_eq!(
        runtime.cut_active_selection(&char_selection(0, 0, 0, 5), &chip_snap)?,
        None
    );
    assert_eq!(
        runtime.cut_active_selection(&char_selection(2, 2, 2, 29), &chip_snap)?,
        None
    );
    assert_eq!(
        runtime
            .session_backend()
            .written_input(session_id)
            .map_or(0, <[u8]>::len),
        written_before_noop
    );

    let (mut tui_runtime, tui_session_id) = build_sim_runtime(44, 10)?;
    let tui_frame = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1Houtput above\x1b[2;1H{rule}\x1b[3;1H❯ alpha \x1b[7mb\x1b[27meta\x1b[4;1H  gamma\x1b[5;1H{rule}"
    );
    tui_runtime
        .session_backend_mut()
        .push_output(tui_session_id, tui_frame.into_bytes())?;
    tui_runtime.pump_events_at(100)?;
    let tui_snap = tui_runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing tui snap"))?;

    assert!(tui_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &tui_snap)?);
    assert!(tui_runtime.has_pending_selection_delete());
    assert!(
        tui_runtime
            .next_timer_deadline_ms(100)
            .is_some_and(|d| d <= 100 + SELECTION_DELETE_TIMEOUT_MS)
    );
    assert_eq!(
        tui_runtime.session_backend().written_input(tui_session_id),
        Some(b"\x1b[B".as_slice())
    );

    let after_down = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1Houtput above\x1b[2;1H{rule}\x1b[3;1H❯ alpha beta\x1b[4;1H  gamma\x1b[7m \x1b[27m\x1b[5;1H{rule}"
    );
    tui_runtime
        .session_backend_mut()
        .push_output(tui_session_id, after_down.into_bytes())?;
    tui_runtime.pump_events_at(140)?;
    let mut expected_after_phase2 = b"\x1b[B".to_vec();
    expected_after_phase2.extend_from_slice(&[0x7F; 9]);
    assert_eq!(
        tui_runtime.session_backend().written_input(tui_session_id),
        Some(expected_after_phase2.as_slice())
    );
    assert!(tui_runtime.has_pending_selection_delete());

    let shifted_partial = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1Houtput above\x1b[3;1H{rule}\x1b[4;1H❯ alpha b\x1b[7m \x1b[27m\x1b[5;1H{rule}"
    );
    tui_runtime
        .session_backend_mut()
        .push_output(tui_session_id, shifted_partial.into_bytes())?;
    tui_runtime.pump_events_at(190)?;
    let mut expected_after_phase3 = expected_after_phase2.clone();
    expected_after_phase3.push(0x7F);
    assert_eq!(
        tui_runtime.session_backend().written_input(tui_session_id),
        Some(expected_after_phase3.as_slice())
    );

    let shifted_done = format!(
        "\x1b[2J\x1b[?25l\x1b[1;1Houtput above\x1b[3;1H{rule}\x1b[4;1H❯ alpha \x1b[7m \x1b[27m\x1b[5;1H{rule}"
    );
    tui_runtime
        .session_backend_mut()
        .push_output(tui_session_id, shifted_done.into_bytes())?;
    tui_runtime.pump_events_at(230)?;
    assert!(!tui_runtime.has_pending_selection_delete());
    assert_eq!(
        tui_runtime.session_backend().written_input(tui_session_id),
        Some(expected_after_phase3.as_slice())
    );

    let (mut cancel_runtime, cancel_session_id) = build_sim_runtime(44, 10)?;
    let other_session_id = cancel_runtime.spawn_local_session("other".into(), None)?;
    cancel_runtime.focus_session(cancel_session_id)?;
    let cancel_frame = format!(
        "\x1b[2J\x1b[?25l\x1b[2;1H{rule}\x1b[3;1H❯ alpha \x1b[7mb\x1b[27meta\x1b[4;1H  gamma\x1b[5;1H{rule}"
    );
    cancel_runtime
        .session_backend_mut()
        .push_output(cancel_session_id, cancel_frame.into_bytes())?;
    cancel_runtime.pump_events_at(100)?;
    let cancel_snap = cancel_runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test", "missing cancel snap"))?;

    assert!(cancel_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &cancel_snap)?);
    assert!(cancel_runtime.has_pending_selection_delete());
    cancel_runtime.send_key_to_active(&TerminalKeyInput {
        key: "a".into(),
        key_char: Some("a".into()),
        modifiers: KeyModifiers::default(),
    })?;
    assert!(!cancel_runtime.has_pending_selection_delete());

    assert!(cancel_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &cancel_snap)?);
    assert!(cancel_runtime.has_pending_selection_delete());
    cancel_runtime.focus_session(other_session_id)?;
    assert!(!cancel_runtime.has_pending_selection_delete());
    cancel_runtime.focus_session(cancel_session_id)?;

    assert!(cancel_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &cancel_snap)?);
    assert!(cancel_runtime.has_pending_selection_delete());
    cancel_runtime.scroll_active_viewport(TerminalScroll::Bottom)?;
    assert!(!cancel_runtime.has_pending_selection_delete());

    assert!(cancel_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &cancel_snap)?);
    assert!(cancel_runtime.has_pending_selection_delete());
    cancel_runtime.set_window_focused(false)?;
    assert!(!cancel_runtime.has_pending_selection_delete());
    cancel_runtime.set_window_focused(true)?;

    assert!(cancel_runtime.delete_active_selection(&char_selection(2, 8, 3, 6), &cancel_snap)?);
    assert!(cancel_runtime.has_pending_selection_delete());
    cancel_runtime.resize_viewport(TerminalSize::new(50, 12, 8, 16)?)?;
    assert!(!cancel_runtime.has_pending_selection_delete());
    Ok(())
}

#[test]
fn handles_partial_drain_quiescence_rprompt_trailing_start_reflow_chips_and_phase3_caps()
-> Result<(), CoreError> {
    let rule = "─".repeat(40);

    let initial_partial_drain = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ alpha beta",
            "  gamma delta",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(13, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut drain_job)) = plan_selection_delete(
        SessionId::new(10),
        &initial_partial_drain,
        &char_selection(1, 8, 2, 12),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend("test", "expected drain ClosedLoop job"));
    };
    assert_eq!(drain_job.n_lower, 15);
    let mid_drain_chunk = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha beta", "  gamma ", rule.as_str()],
        40,
        TerminalCursor::new(8, 2, true),
    );
    assert_eq!(
        advance_selection_delete(&mut drain_job, &mid_drain_chunk, safe_context(), 110),
        SelectionDeleteStep::Waiting
    );
    assert_eq!(
        advance_selection_delete(&mut drain_job, &mid_drain_chunk, safe_context(), 130),
        SelectionDeleteStep::Waiting
    );
    assert_eq!(
        advance_selection_delete(&mut drain_job, &mid_drain_chunk, safe_context(), 135),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 10])
    );

    let mut rprompt_empty = snapshot_from_lines(
        &["$             12:00"],
        24,
        TerminalCursor::new(2, 0, true),
    );
    for col in 0..2 {
        if let Some(cell) = rprompt_empty.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 14..19 {
        if let Some(cell) = rprompt_empty.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    assert_eq!(
        plan_selection_delete(
            SessionId::new(11),
            &rprompt_empty,
            &char_selection(0, 2, 0, 20),
            safe_context(),
            shell_at_prompt(),
            100,
        ),
        None
    );

    let trailing_start_snap = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha", "  beta", rule.as_str()],
        40,
        TerminalCursor::new(6, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut trailing_start_job)) = plan_selection_delete(
        SessionId::new(12),
        &trailing_start_snap,
        &char_selection(1, 20, 2, 5),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected trailing-start ClosedLoop job",
        ));
    };
    assert_eq!(trailing_start_job.n_lower, 4);
    let after_trailing_start_burst = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha", "  ", rule.as_str()],
        40,
        TerminalCursor::new(2, 2, true),
    );
    assert_eq!(
        advance_selection_delete(
            &mut trailing_start_job,
            &after_trailing_start_burst,
            safe_context(),
            120,
        ),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 1])
    );
    let after_trailing_start_done = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha", rule.as_str()],
        40,
        TerminalCursor::new(7, 1, true),
    );
    assert_eq!(
        advance_selection_delete(
            &mut trailing_start_job,
            &after_trailing_start_done,
            safe_context(),
            140,
        ),
        SelectionDeleteStep::Complete
    );

    let trailing_space_newline_snap = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha  ", "  beta", rule.as_str()],
        40,
        TerminalCursor::new(6, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut trailing_space_job)) = plan_selection_delete(
        SessionId::new(13),
        &trailing_space_newline_snap,
        &char_selection(1, 7, 2, 5),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected trailing-space newline ClosedLoop job",
        ));
    };
    let cursor_at_row2_col2 = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha  ", "  ", rule.as_str()],
        40,
        TerminalCursor::new(2, 2, true),
    );
    assert_eq!(
        advance_selection_delete(
            &mut trailing_space_job,
            &cursor_at_row2_col2,
            safe_context(),
            120,
        ),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 1])
    );
    let exposed_two_spaces = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha  ", rule.as_str()],
        40,
        TerminalCursor::new(9, 1, true),
    );
    assert_eq!(
        advance_selection_delete(
            &mut trailing_space_job,
            &exposed_two_spaces,
            safe_context(),
            140,
        ),
        SelectionDeleteStep::WriteBytes(vec![0x7F; 2])
    );
    let converged_after_spaces = snapshot_from_lines(
        &[rule.as_str(), "❯ alpha", rule.as_str()],
        40,
        TerminalCursor::new(7, 1, true),
    );
    assert_eq!(
        advance_selection_delete(
            &mut trailing_space_job,
            &converged_after_spaces,
            safe_context(),
            160,
        ),
        SelectionDeleteStep::Complete
    );

    let wrapped_chip_snap = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ intro [Pasted ",
            "  text #1 +42 lines] tail",
            "  third line",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(12, 3, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(14),
            &wrapped_chip_snap,
            &char_selection(2, 2, 3, 11),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let traversed_chip_snap = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ [Image #1]",
            "  second line",
            "  third line",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(12, 1, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(15),
            &traversed_chip_snap,
            &char_selection(2, 2, 3, 11),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let mut round_cap_snap = snapshot_from_lines(
        &[
            rule.as_str(),
            "❯ a",
            "  bcdefghijklmnopqrstuv",
            rule.as_str(),
        ],
        40,
        TerminalCursor::new(23, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut round_cap_job)) = plan_selection_delete(
        SessionId::new(16),
        &round_cap_snap,
        &char_selection(1, 3, 2, 22),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend("test", "expected round-cap job"));
    };
    let mut now_ms = 110u64;
    let mut remaining_chars = 20usize;
    let first_remaining = format!("❯ a{}", "z".repeat(remaining_chars));
    round_cap_snap = snapshot_from_lines(
        &[rule.as_str(), first_remaining.as_str(), rule.as_str()],
        40,
        TerminalCursor::new(u16::try_from(3 + remaining_chars).unwrap_or(0), 1, true),
    );
    assert_eq!(
        advance_selection_delete(&mut round_cap_job, &round_cap_snap, safe_context(), now_ms),
        SelectionDeleteStep::Waiting
    );
    now_ms += 25;
    assert_eq!(
        advance_selection_delete(&mut round_cap_job, &round_cap_snap, safe_context(), now_ms),
        SelectionDeleteStep::WriteBytes(vec![0x7F; remaining_chars])
    );
    for _round in 1..16 {
        remaining_chars -= 1;
        now_ms += 1;
        let line = format!("❯ a{}", "z".repeat(remaining_chars));
        let snap = snapshot_from_lines(
            &[rule.as_str(), line.as_str(), rule.as_str()],
            40,
            TerminalCursor::new(u16::try_from(3 + remaining_chars).unwrap_or(0), 1, true),
        );
        let step = advance_selection_delete(&mut round_cap_job, &snap, safe_context(), now_ms);
        assert_eq!(step, SelectionDeleteStep::Waiting);
        now_ms += 25;
        let settled = advance_selection_delete(&mut round_cap_job, &snap, safe_context(), now_ms);
        assert_eq!(
            settled,
            SelectionDeleteStep::WriteBytes(vec![0x7F; remaining_chars])
        );
    }
    remaining_chars -= 1;
    let line_17 = format!("❯ a{}", "z".repeat(remaining_chars));
    let snap_17 = snapshot_from_lines(
        &[rule.as_str(), line_17.as_str(), rule.as_str()],
        40,
        TerminalCursor::new(u16::try_from(3 + remaining_chars).unwrap_or(0), 1, true),
    );
    now_ms += 1;
    let _ = advance_selection_delete(&mut round_cap_job, &snap_17, safe_context(), now_ms);
    now_ms += 25;
    assert!(now_ms < round_cap_job.deadline_ms);
    assert_eq!(
        advance_selection_delete(&mut round_cap_job, &snap_17, safe_context(), now_ms),
        SelectionDeleteStep::Abort
    );

    let growth_initial = snapshot_from_lines(
        &[rule.as_str(), "❯ hello world", "  foo", rule.as_str()],
        40,
        TerminalCursor::new(5, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(mut growth_job)) = plan_selection_delete(
        SessionId::new(17),
        &growth_initial,
        &char_selection(1, 8, 2, 4),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend("test", "expected growth-abort job"));
    };
    let grown_snap = snapshot_from_lines(
        &[rule.as_str(), "❯ hello world", "  foo extra", rule.as_str()],
        40,
        TerminalCursor::new(11, 2, true),
    );
    assert_eq!(
        advance_selection_delete(&mut growth_job, &grown_snap, safe_context(), 130),
        SelectionDeleteStep::Abort
    );
    Ok(())
}

#[test]
fn clamps_prompt_box_borders_allows_tui_mouse_tracking_and_raises_ssh_headroom()
-> Result<(), CoreError> {
    assert_eq!(SELECTION_DELETE_TIMEOUT_MS, 2_500);
    assert_eq!(MAX_SELECTION_DELETE_STEPS, 4096);

    let rule = "─".repeat(44);
    let agy_paired = snapshot_from_lines(
        &[
            "conversation output above",
            rule.as_str(),
            "> first wrapped prompt line",
            "  second indented wrapped line",
            "  third tail line",
            rule.as_str(),
            "  status footer below",
        ],
        44,
        TerminalCursor::new(17, 4, true),
    );

    let Some(SelectionDeletePlan::ClosedLoop(mut border_job)) = plan_selection_delete(
        SessionId::new(20),
        &agy_paired,
        &char_selection(1, 0, 5, 43),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected border-clamped ClosedLoop plan for paired-rule agy prompt",
        ));
    };
    assert_eq!(border_job.region_layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(border_job.deadline_ms, 2_600);
    assert_eq!(border_job.n_lower, 68);
    assert_eq!(border_job.initial_bytes, vec![0x7F; 68]);

    assert_eq!(
        advance_selection_delete(&mut border_job, &agy_paired, safe_context(), 1_600),
        SelectionDeleteStep::Waiting
    );
    let agy_cleared = snapshot_from_lines(
        &[
            "conversation output above",
            rule.as_str(),
            "> ",
            rule.as_str(),
            "  status footer below",
        ],
        44,
        TerminalCursor::new(2, 2, true),
    );
    assert_eq!(
        advance_selection_delete(&mut border_job, &agy_cleared, safe_context(), 2_599),
        SelectionDeleteStep::Complete
    );

    let Some(SelectionDeletePlan::ClosedLoop(top_only_job)) = plan_selection_delete(
        SessionId::new(21),
        &agy_paired,
        &char_selection(1, 5, 3, 15),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected top-border-clamped ClosedLoop plan",
        ));
    };
    assert_eq!(top_only_job.n_lower, 39);

    let Some(SelectionDeletePlan::ClosedLoop(bottom_only_job)) = plan_selection_delete(
        SessionId::new(22),
        &agy_paired,
        &char_selection(3, 2, 5, 10),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected bottom-border-clamped ClosedLoop plan",
        ));
    };
    assert_eq!(bottom_only_job.n_lower, 43);

    for refused_sel in [
        char_selection(1, 0, 1, 20),
        char_selection(5, 0, 5, 20),
        char_selection(0, 0, 4, 16),
        char_selection(0, 0, 5, 43),
        char_selection(2, 2, 6, 10),
        char_selection(1, 0, 6, 10),
    ] {
        assert_eq!(
            plan_selection_delete(
                SessionId::new(23),
                &agy_paired,
                &refused_sel,
                safe_context(),
                shell_running_cmd(),
                100,
            ),
            None
        );
    }

    let single_row_paired = snapshot_from_lines(
        &[rule.as_str(), "> hello world", rule.as_str()],
        44,
        TerminalCursor::new(13, 1, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(24),
            &single_row_paired,
            &char_selection(0, 0, 2, 43),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        Some(SelectionDeletePlan::Immediate(vec![0x7F; 11]))
    );

    let unicode_box = snapshot_from_lines(
        &[
            "╭────────────────────────╮",
            "│ > alpha line           │",
            "│   beta line            │",
            "╰────────────────────────╯",
        ],
        26,
        TerminalCursor::new(13, 2, true),
    );
    let Some(SelectionDeletePlan::ClosedLoop(unicode_job)) = plan_selection_delete(
        SessionId::new(25),
        &unicode_box,
        &char_selection(0, 0, 3, 25),
        safe_context(),
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected Unicode box border-clamped ClosedLoop plan",
        ));
    };
    assert_eq!(unicode_job.n_lower, 19);

    let unicode_box_with_sidebar = snapshot_from_lines(
        &[
            "      ╭────────────────────────╮",
            "side  │ > alpha line           │",
            "      │   beta line            │",
            "      ╰────────────────────────╯",
        ],
        34,
        TerminalCursor::new(19, 2, true),
    );
    assert_eq!(
        plan_selection_delete(
            SessionId::new(26),
            &unicode_box_with_sidebar,
            &char_selection(0, 6, 3, 31),
            safe_context(),
            shell_running_cmd(),
            100,
        ),
        None
    );

    let mouse_normal_ctx = ClickCursorContext {
        mouse_tracking_enabled: true,
        active_screen_is_alternate: false,
        viewport_is_active: true,
        ..safe_context()
    };
    let Some(SelectionDeletePlan::ClosedLoop(mut mouse_tui_job)) = plan_selection_delete(
        SessionId::new(27),
        &agy_paired,
        &char_selection(1, 0, 5, 43),
        mouse_normal_ctx,
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected normal-screen TuiPromptBox delete to succeed under mouse tracking",
        ));
    };
    assert_eq!(mouse_tui_job.n_lower, 68);
    assert_eq!(
        advance_selection_delete(&mut mouse_tui_job, &agy_cleared, mouse_normal_ctx, 300),
        SelectionDeleteStep::Complete
    );

    let alt_mouse_ctx = ClickCursorContext {
        mouse_tracking_enabled: true,
        active_screen_is_alternate: true,
        viewport_is_active: true,
        ..safe_context()
    };
    assert_eq!(
        plan_selection_delete(
            SessionId::new(28),
            &agy_paired,
            &char_selection(2, 2, 4, 16),
            alt_mouse_ctx,
            shell_running_cmd(),
            100,
        ),
        None
    );

    let Some(SelectionDeletePlan::ClosedLoop(mut alt_abort_job)) = plan_selection_delete(
        SessionId::new(29),
        &agy_paired,
        &char_selection(2, 2, 4, 16),
        mouse_normal_ctx,
        shell_running_cmd(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected ClosedLoop job before alternate-screen abort check",
        ));
    };
    assert_eq!(
        advance_selection_delete(&mut alt_abort_job, &agy_paired, alt_mouse_ctx, 200),
        SelectionDeleteStep::Abort
    );

    let mut osc_multi = snapshot_from_lines(
        &["$ first line", "  second line"],
        24,
        TerminalCursor::new(13, 1, true),
    );
    for col in 0..2 {
        if let Some(cell) = osc_multi.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Prompt;
        }
    }
    for col in 2..12 {
        if let Some(cell) = osc_multi.row_cells_mut(0).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    for col in 0..13 {
        if let Some(cell) = osc_multi.row_cells_mut(1).and_then(|r| r.get_mut(col)) {
            cell.semantic_content = CellSemanticContent::Input;
        }
    }
    let Some(SelectionDeletePlan::ClosedLoop(mut osc_abort_job)) = plan_selection_delete(
        SessionId::new(30),
        &osc_multi,
        &char_selection(0, 8, 1, 12),
        safe_context(),
        shell_at_prompt(),
        100,
    ) else {
        return Err(CoreError::backend(
            "test",
            "expected OSC 133 ClosedLoop job",
        ));
    };
    assert_eq!(
        advance_selection_delete(&mut osc_abort_job, &osc_multi, mouse_normal_ctx, 150),
        SelectionDeleteStep::Abort
    );
    Ok(())
}
