use code_buddy_core::{
    CellGlyph, CellSemanticContent, ClickCursorContext, ClickCursorPlan, ClickCursorTrigger,
    CockpitRuntime, CoreError, CursorSource, EffectiveCursor, Host, HostId, KeyModifiers,
    PENDING_CURSOR_MOVE_TIMEOUT_MS, PendingCursorResolution, PromptRegionLayer, PromptShellState,
    SessionId, SimSessionBackend, SimTerminalBackend, TerminalBackend, TerminalCell,
    TerminalCellPoint, TerminalCellStyle, TerminalCursor, TerminalKeyInput, TerminalMouseAction,
    TerminalMouseButton, TerminalMouseEvent, TerminalMouseSurface, TerminalPalette, TerminalRgb,
    TerminalRowMeta, TerminalScroll, TerminalSize, TerminalSnapshot, detect_active_prompt_region,
    detect_osc133_prompt_region, detect_prompt_region, detect_tui_prompt_box_at,
    encode_primary_screen_cmd_shortcut, evaluate_pending_cursor_move, locate_effective_cursor,
    plan_click_cursor_move, resolve_pending_cursor_move,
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
    let host_id = HostId::new("mbp");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id, "MacBook Pro"),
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
        TerminalCursor {
            col: 0,
            row: 5,
            visible: false,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 14,
            row: 4,
            visible: true,
        },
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
        TerminalCursor {
            col: 10,
            row: 1,
            visible: true,
        },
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
        let box_snap = snapshot_from_lines(
            &[top, mid, bot],
            24,
            TerminalCursor {
                col: 8,
                row: 1,
                visible: true,
            },
        );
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
        TerminalCursor {
            col: 8,
            row: 2,
            visible: true,
        },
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
        TerminalCursor {
            col: 5,
            row: 1,
            visible: true,
        },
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
        TerminalCursor {
            col: 5,
            row: 1,
            visible: true,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        b"\x1b]133;A\x07$ \x1b]133;B\x07cargo build\x1b]133;C\x07\r\n   Compiling code-buddy"
            .to_vec(),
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

    let surface = TerminalMouseSurface {
        width_px: 320,
        height_px: 128,
        cell_width_px: 8,
        cell_height_px: 16,
        padding_px: 0,
    };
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
        cursor: TerminalCursor {
            col: 5,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 0,
            row: 0,
            visible: false,
        },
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
        TerminalCursor {
            col: 10,
            row: 1,
            visible: true,
        },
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
        TerminalCursor {
            col: 18,
            row: 0,
            visible: true,
        },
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
        TerminalCursor {
            col: 5,
            row: 0,
            visible: true,
        },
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
