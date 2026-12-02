#![cfg(feature = "sim")]

use code_buddy_core::{
    CellSemanticContent, ClickCursorContext, ClickCursorTrigger, CockpitRuntime, CoreError, Host,
    HostId, KeyModifiers, MAX_ALT_SCROLL_STEPS, MAX_CLICK_CURSOR_ARROW_STEPS, SimSessionBackend,
    SimTerminalBackend, TerminalBackend, TerminalCell, TerminalCellPoint, TerminalCellStyle,
    TerminalCursor, TerminalEvent, TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent,
    TerminalMouseFormat, TerminalMouseSurface, TerminalMouseTrackingMode, TerminalPalette,
    TerminalRow, TerminalScroll, TerminalSize, TerminalSnapshot, encode_alt_scroll_bytes,
    encode_mouse_event_pure, plan_click_to_cursor_bytes,
};

fn make_cell(text: &str, display_width: u8, semantic_content: CellSemanticContent) -> TerminalCell {
    TerminalCell {
        text: text.to_string(),
        style: TerminalCellStyle::default(),
        display_width,
        semantic_content,
    }
}

fn make_snapshot_from_rows(
    rows: Vec<(&str, bool)>,
    cols: usize,
    cursor: TerminalCursor,
) -> TerminalSnapshot {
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
                    cells.push(make_cell(&ch.to_string(), 1, CellSemanticContent::Output));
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
        cursor,
        palette: TerminalPalette::default(),
    }
}

fn mouse_event(
    action: TerminalMouseAction,
    button: Option<TerminalMouseButton>,
    col: u16,
    row: u16,
    modifiers: KeyModifiers,
    any_button_pressed: bool,
) -> TerminalMouseEvent {
    TerminalMouseEvent {
        action,
        button,
        modifiers,
        surface_x_px: f32::from(col) * 8.0 + 4.0,
        surface_y_px: f32::from(row) * 16.0 + 8.0,
        cell: TerminalCellPoint { col, row },
        any_button_pressed,
    }
}

struct MinimalMockTerminal {
    size: TerminalSize,
}

impl TerminalBackend for MinimalMockTerminal {
    fn feed_bytes(&mut self, _bytes: &[u8]) -> Result<(), CoreError> {
        Ok(())
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), CoreError> {
        self.size = size;
        Ok(())
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&mut self) -> Result<TerminalSnapshot, CoreError> {
        Ok(TerminalSnapshot {
            cols: self.size.cols(),
            rows: self.size.rows(),
            rows_data: Vec::new(),
            cursor: TerminalCursor {
                col: 0,
                row: 0,
                visible: false,
            },
            palette: TerminalPalette::default(),
        })
    }

    fn scroll_viewport(&mut self, _scroll: TerminalScroll) -> Result<(), CoreError> {
        Ok(())
    }

    fn drain_events(&mut self) -> Vec<TerminalEvent> {
        Vec::new()
    }

    fn bracketed_paste_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    fn application_cursor_keys_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }

    fn focus_reporting_enabled(&self) -> Result<bool, CoreError> {
        Ok(false)
    }
}

#[test]
fn terminal_backend_default_mouse_and_screen_methods_stay_compatible_for_minimal_mocks()
-> Result<(), CoreError> {
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut mock = MinimalMockTerminal { size };
    assert!(!mock.mouse_tracking_enabled()?);
    assert!(!mock.active_screen_is_alternate()?);
    assert!(mock.viewport_is_active()?);
    assert!(!mock.cursor_at_prompt()?);
    assert!(!mock.cursor_pending_wrap()?);
    assert!(!mock.alt_scroll_enabled()?);
    let press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        0,
        0,
        KeyModifiers::default(),
        true,
    );
    let surface = TerminalMouseSurface {
        width_px: 640,
        height_px: 384,
        cell_width_px: 8,
        cell_height_px: 16,
        padding_px: 0,
    };
    assert!(mock.encode_mouse_event(&press, surface)?.is_empty());
    Ok(())
}

#[test]
fn pure_sgr_1006_and_x10_mouse_encoding_cover_buttons_modifiers_motion_wheel_and_boundaries() {
    let none_press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        0,
        0,
        KeyModifiers::default(),
        true,
    );
    assert!(
        encode_mouse_event_pure(
            &none_press,
            TerminalMouseTrackingMode::None,
            TerminalMouseFormat::Sgr
        )
        .is_empty()
    );

    let left_press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        4,
        2,
        KeyModifiers::default(),
        true,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &left_press,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<0;5;3M"
    );

    let left_release = mouse_event(
        TerminalMouseAction::Release,
        Some(TerminalMouseButton::Left),
        4,
        2,
        KeyModifiers::default(),
        false,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &left_release,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<0;5;3m"
    );

    let middle_press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Middle),
        9,
        1,
        KeyModifiers {
            alt: true,
            control: true,
            ..KeyModifiers::default()
        },
        true,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &middle_press,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<25;10;2M"
    );

    let right_release = mouse_event(
        TerminalMouseAction::Release,
        Some(TerminalMouseButton::Right),
        12,
        7,
        KeyModifiers::default(),
        false,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &right_release,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<2;13;8m"
    );

    let scroll_up = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::ScrollUp),
        3,
        6,
        KeyModifiers::default(),
        false,
    );
    let scroll_down = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::ScrollDown),
        3,
        6,
        KeyModifiers::default(),
        false,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &scroll_up,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<64;4;7M"
    );
    assert_eq!(
        encode_mouse_event_pure(
            &scroll_down,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<65;4;7M"
    );

    let scroll_release = mouse_event(
        TerminalMouseAction::Release,
        Some(TerminalMouseButton::ScrollUp),
        3,
        6,
        KeyModifiers::default(),
        false,
    );
    assert!(
        encode_mouse_event_pure(
            &scroll_release,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        )
        .is_empty()
    );

    let drag_motion = mouse_event(
        TerminalMouseAction::Motion,
        Some(TerminalMouseButton::Left),
        10,
        5,
        KeyModifiers::default(),
        true,
    );
    let hover_motion = mouse_event(
        TerminalMouseAction::Motion,
        None,
        10,
        5,
        KeyModifiers::default(),
        false,
    );
    assert!(
        encode_mouse_event_pure(
            &drag_motion,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        )
        .is_empty()
    );
    assert_eq!(
        encode_mouse_event_pure(
            &drag_motion,
            TerminalMouseTrackingMode::ButtonEvent,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<32;11;6M"
    );
    assert!(
        encode_mouse_event_pure(
            &hover_motion,
            TerminalMouseTrackingMode::ButtonEvent,
            TerminalMouseFormat::Sgr
        )
        .is_empty()
    );
    assert_eq!(
        encode_mouse_event_pure(
            &hover_motion,
            TerminalMouseTrackingMode::AnyEvent,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<35;11;6M"
    );

    assert_eq!(
        encode_mouse_event_pure(
            &left_press,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::X10
        ),
        vec![0x1b, b'[', b'M', 32, 37, 35]
    );
    assert_eq!(
        encode_mouse_event_pure(
            &left_release,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::X10
        ),
        vec![0x1b, b'[', b'M', 35, 37, 35]
    );

    let x10_with_mods = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        0,
        0,
        KeyModifiers {
            shift: true,
            control: true,
            ..KeyModifiers::default()
        },
        true,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &x10_with_mods,
            TerminalMouseTrackingMode::X10,
            TerminalMouseFormat::X10
        ),
        vec![0x1b, b'[', b'M', 32, 33, 33]
    );
    assert!(
        encode_mouse_event_pure(
            &left_release,
            TerminalMouseTrackingMode::X10,
            TerminalMouseFormat::X10
        )
        .is_empty()
    );

    let x10_max_ok = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        222,
        222,
        KeyModifiers::default(),
        true,
    );
    let x10_over_max = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        223,
        0,
        KeyModifiers::default(),
        true,
    );
    assert_eq!(
        encode_mouse_event_pure(
            &x10_max_ok,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::X10
        ),
        vec![0x1b, b'[', b'M', 32, 255, 255]
    );
    assert!(
        encode_mouse_event_pure(
            &x10_over_max,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::X10
        )
        .is_empty()
    );
    assert_eq!(
        encode_mouse_event_pure(
            &x10_over_max,
            TerminalMouseTrackingMode::Normal,
            TerminalMouseFormat::Sgr
        ),
        b"\x1b[<0;224;1M"
    );
}

#[test]
fn alt_scroll_encodes_bounded_up_down_arrows_respecting_decckm_on_both_sides_of_cap() {
    assert!(encode_alt_scroll_bytes(0, false).is_empty());
    assert_eq!(encode_alt_scroll_bytes(3, false), b"\x1b[A\x1b[A\x1b[A");
    assert_eq!(encode_alt_scroll_bytes(-2, false), b"\x1b[B\x1b[B");
    assert_eq!(encode_alt_scroll_bytes(2, true), b"\x1bOA\x1bOA");
    assert_eq!(encode_alt_scroll_bytes(-3, true), b"\x1bOB\x1bOB\x1bOB");

    let exact_cap = encode_alt_scroll_bytes(MAX_ALT_SCROLL_STEPS as isize, false);
    let over_cap = encode_alt_scroll_bytes((MAX_ALT_SCROLL_STEPS + 1) as isize, false);
    assert_eq!(exact_cap.len(), MAX_ALT_SCROLL_STEPS * 3);
    assert_eq!(over_cap, exact_cap);
    assert_eq!(
        encode_alt_scroll_bytes(isize::MIN, true).len(),
        MAX_ALT_SCROLL_STEPS * 3
    );
}

#[test]
fn click_to_cursor_plans_same_line_soft_wrap_wide_spacer_head_pending_wrap_decckm_and_osc133() {
    let default_ctx = ClickCursorContext {
        mouse_tracking_enabled: false,
        active_screen_is_alternate: false,
        viewport_is_active: true,
        application_cursor_keys: false,
        cursor_pending_wrap: false,
    };

    let snapshot = make_snapshot_from_rows(
        vec![("$ echo hello", false), ("other line", false)],
        20,
        TerminalCursor {
            col: 12,
            row: 0,
            visible: true,
        },
    );
    assert_eq!(
        plan_click_to_cursor_bytes(&snapshot, TerminalCellPoint { col: 2, row: 0 }, default_ctx),
        Some(b"\x1b[D".repeat(10))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &snapshot,
            TerminalCellPoint { col: 18, row: 0 },
            default_ctx
        ),
        None
    );

    let mid_cursor_snapshot = make_snapshot_from_rows(
        vec![("$ echo hello", false)],
        20,
        TerminalCursor {
            col: 5,
            row: 0,
            visible: true,
        },
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &mid_cursor_snapshot,
            TerminalCellPoint { col: 19, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[C".repeat(7))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &mid_cursor_snapshot,
            TerminalCellPoint { col: 2, row: 0 },
            ClickCursorContext {
                application_cursor_keys: true,
                ..default_ctx
            }
        ),
        Some(b"\x1bOD".repeat(3))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &mid_cursor_snapshot,
            TerminalCellPoint { col: 8, row: 0 },
            ClickCursorContext {
                application_cursor_keys: true,
                ..default_ctx
            }
        ),
        Some(b"\x1bOC".repeat(3))
    );

    let wrapped_snapshot = make_snapshot_from_rows(
        vec![("0123456789", true), ("abcd", false), ("next line", false)],
        10,
        TerminalCursor {
            col: 4,
            row: 1,
            visible: true,
        },
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &wrapped_snapshot,
            TerminalCellPoint { col: 0, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(14))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &wrapped_snapshot,
            TerminalCellPoint { col: 0, row: 2 },
            default_ctx
        ),
        None
    );

    let pending_wrap_snapshot = make_snapshot_from_rows(
        vec![("0123456789", false)],
        10,
        TerminalCursor {
            col: 9,
            row: 0,
            visible: true,
        },
    );
    let pending_ctx = ClickCursorContext {
        cursor_pending_wrap: true,
        ..default_ctx
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &pending_wrap_snapshot,
            TerminalCellPoint { col: 9, row: 0 },
            pending_ctx
        ),
        Some(b"\x1b[D".to_vec())
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &pending_wrap_snapshot,
            TerminalCellPoint { col: 0, row: 0 },
            pending_ctx
        ),
        Some(b"\x1b[D".repeat(10))
    );

    let wide_snapshot = TerminalSnapshot {
        cols: 10,
        rows: 1,
        rows_data: vec![TerminalRow {
            cells: vec![
                make_cell("$", 1, CellSemanticContent::Output),
                TerminalCell::blank(),
                make_cell("漢", 2, CellSemanticContent::Output),
                make_cell("", 0, CellSemanticContent::Output),
                make_cell("字", 2, CellSemanticContent::Output),
                make_cell("", 0, CellSemanticContent::Output),
                make_cell("a", 1, CellSemanticContent::Output),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
            ],
            wrapped: false,
        }],
        cursor: TerminalCursor {
            col: 7,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &wide_snapshot,
            TerminalCellPoint { col: 2, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(3))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &wide_snapshot,
            TerminalCellPoint { col: 3, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(3))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &wide_snapshot,
            TerminalCellPoint { col: 5, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(2))
    );

    let spacer_head_snapshot = TerminalSnapshot {
        cols: 4,
        rows: 2,
        rows_data: vec![
            TerminalRow {
                cells: vec![
                    make_cell("a", 1, CellSemanticContent::Output),
                    make_cell("b", 1, CellSemanticContent::Output),
                    make_cell("c", 1, CellSemanticContent::Output),
                    make_cell("", 0, CellSemanticContent::Output),
                ],
                wrapped: true,
            },
            TerminalRow {
                cells: vec![
                    make_cell("漢", 2, CellSemanticContent::Output),
                    make_cell("", 0, CellSemanticContent::Output),
                    make_cell("z", 1, CellSemanticContent::Output),
                    TerminalCell::blank(),
                ],
                wrapped: false,
            },
        ],
        cursor: TerminalCursor {
            col: 3,
            row: 1,
            visible: true,
        },
        palette: TerminalPalette::default(),
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &spacer_head_snapshot,
            TerminalCellPoint { col: 3, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(2))
    );

    let osc133_snapshot = TerminalSnapshot {
        cols: 20,
        rows: 1,
        rows_data: vec![TerminalRow {
            cells: vec![
                make_cell("$", 1, CellSemanticContent::Prompt),
                make_cell("", 1, CellSemanticContent::Prompt),
                make_cell("e", 1, CellSemanticContent::Input),
                make_cell("c", 1, CellSemanticContent::Input),
                make_cell("h", 1, CellSemanticContent::Input),
                make_cell("o", 1, CellSemanticContent::Input),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                make_cell("1", 1, CellSemanticContent::Prompt),
                make_cell("2", 1, CellSemanticContent::Prompt),
                make_cell(":", 1, CellSemanticContent::Prompt),
                make_cell("0", 1, CellSemanticContent::Prompt),
                make_cell("0", 1, CellSemanticContent::Prompt),
            ],
            wrapped: false,
        }],
        cursor: TerminalCursor {
            col: 4,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &osc133_snapshot,
            TerminalCellPoint { col: 0, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(2))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &osc133_snapshot,
            TerminalCellPoint { col: 17, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[C".repeat(2))
    );

    let empty_prompt_with_rprompt = TerminalSnapshot {
        cols: 12,
        rows: 1,
        rows_data: vec![TerminalRow {
            cells: vec![
                make_cell("$", 1, CellSemanticContent::Prompt),
                make_cell("", 1, CellSemanticContent::Prompt),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                TerminalCell::blank(),
                make_cell("1", 1, CellSemanticContent::Prompt),
                make_cell("2", 1, CellSemanticContent::Prompt),
                make_cell(":", 1, CellSemanticContent::Prompt),
                make_cell("0", 1, CellSemanticContent::Prompt),
                make_cell("0", 1, CellSemanticContent::Prompt),
            ],
            wrapped: false,
        }],
        cursor: TerminalCursor {
            col: 2,
            row: 0,
            visible: true,
        },
        palette: TerminalPalette::default(),
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &empty_prompt_with_rprompt,
            TerminalCellPoint { col: 0, row: 0 },
            default_ctx
        ),
        None
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &empty_prompt_with_rprompt,
            TerminalCellPoint { col: 10, row: 0 },
            default_ctx
        ),
        None
    );

    let long_rows = (0..10)
        .map(|idx| ("abcdefghij".repeat(6), idx < 9))
        .collect::<Vec<_>>();
    let long_refs: Vec<(&str, bool)> = long_rows
        .iter()
        .map(|(text, wrapped)| (text.as_str(), *wrapped))
        .collect();
    let long_snapshot = make_snapshot_from_rows(
        long_refs,
        60,
        TerminalCursor {
            col: 33,
            row: 8,
            visible: true,
        },
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &long_snapshot,
            TerminalCellPoint { col: 1, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(MAX_CLICK_CURSOR_ARROW_STEPS))
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &long_snapshot,
            TerminalCellPoint { col: 0, row: 0 },
            default_ctx
        ),
        Some(b"\x1b[D".repeat(MAX_CLICK_CURSOR_ARROW_STEPS))
    );
}

#[test]
fn click_to_cursor_enforces_all_hard_safety_gates_and_never_emits_up_down() {
    let base_snapshot = make_snapshot_from_rows(
        vec![("prev line", false), ("$ echo hi", false)],
        16,
        TerminalCursor {
            col: 9,
            row: 1,
            visible: true,
        },
    );
    let safe_ctx = ClickCursorContext {
        mouse_tracking_enabled: false,
        active_screen_is_alternate: false,
        viewport_is_active: true,
        application_cursor_keys: false,
        cursor_pending_wrap: false,
    };

    assert_eq!(
        plan_click_to_cursor_bytes(
            &base_snapshot,
            TerminalCellPoint { col: 2, row: 1 },
            ClickCursorContext {
                mouse_tracking_enabled: true,
                ..safe_ctx
            }
        ),
        None
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &base_snapshot,
            TerminalCellPoint { col: 2, row: 1 },
            ClickCursorContext {
                active_screen_is_alternate: true,
                ..safe_ctx
            }
        ),
        None
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &base_snapshot,
            TerminalCellPoint { col: 2, row: 1 },
            ClickCursorContext {
                viewport_is_active: false,
                ..safe_ctx
            }
        ),
        None
    );
    assert_eq!(
        plan_click_to_cursor_bytes(
            &base_snapshot,
            TerminalCellPoint { col: 2, row: 0 },
            safe_ctx
        ),
        None
    );

    let mut hidden_cursor = base_snapshot.clone();
    hidden_cursor.cursor.visible = false;
    assert_eq!(
        plan_click_to_cursor_bytes(
            &hidden_cursor,
            TerminalCellPoint { col: 2, row: 1 },
            safe_ctx
        ),
        None
    );
}

#[test]
fn sim_terminal_and_cockpit_runtime_route_mouse_wheel_alt_scroll_and_prompt_gated_clicks()
-> Result<(), CoreError> {
    let size = TerminalSize::new(20, 4, 8, 16)?;
    let host_id = HostId::new("mbp");
    let mut runtime = CockpitRuntime::new(
        Host::local(host_id.clone(), "MacBook Pro"),
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
    );
    let session_id = runtime.spawn_local_session("shell".into(), None)?;

    runtime.session_backend_mut().push_output(
        session_id,
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo world".to_vec(),
    )?;
    runtime.pump_events_at(10)?;
    assert!(!runtime.active_mouse_tracking_enabled()?);
    assert!(!runtime.active_screen_is_alternate()?);

    let snapshot = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test snapshot", "missing active snapshot"))?;
    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 0 },
        &snapshot,
        ClickCursorTrigger::PlainClick
    )?);
    assert_eq!(
        runtime.session_backend().written_input(session_id),
        Some(b"\x1b[D".repeat(10).as_slice())
    );

    runtime.scroll_active_viewport(TerminalScroll::Delta(-3))?;
    assert!(!runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 0 },
        &snapshot,
        ClickCursorTrigger::OptionClick
    )?);
    runtime.scroll_active_viewport(TerminalScroll::Delta(1))?;
    assert!(!runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 0 },
        &snapshot,
        ClickCursorTrigger::OptionClick
    )?);
    runtime.scroll_active_viewport(TerminalScroll::Bottom)?;

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b]133;C\x07\r\nrunning command".to_vec())?;
    runtime.pump_events_at(15)?;
    let running_snapshot = runtime
        .active_snapshot()?
        .ok_or_else(|| CoreError::backend("test running snapshot", "missing snapshot"))?;
    assert!(!runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 1 },
        &running_snapshot,
        ClickCursorTrigger::PlainClick
    )?);
    assert!(runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 1 },
        &running_snapshot,
        ClickCursorTrigger::OptionClick
    )?);

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b[?1049h\x1b[?1007h\x1b[?1h".to_vec())?;
    runtime.pump_events_at(20)?;
    assert!(runtime.active_screen_is_alternate()?);
    assert!(runtime.active_alt_scroll_enabled()?);
    assert!(runtime.send_alt_scroll_to_active(2)?);
    let written_after_scroll = runtime
        .session_backend()
        .written_input(session_id)
        .ok_or_else(|| CoreError::backend("test written", "missing written bytes"))?;
    assert!(written_after_scroll.ends_with(b"\x1bOA\x1bOA"));

    assert!(!runtime.click_to_position_active_cursor(
        TerminalCellPoint { col: 0, row: 0 },
        &snapshot,
        ClickCursorTrigger::OptionClick
    )?);

    runtime
        .session_backend_mut()
        .push_output(session_id, b"\x1b[?1002h\x1b[?1006h".to_vec())?;
    runtime.pump_events_at(30)?;
    assert!(runtime.active_mouse_tracking_enabled()?);

    let surface = TerminalMouseSurface {
        width_px: 160,
        height_px: 64,
        cell_width_px: 8,
        cell_height_px: 16,
        padding_px: 0,
    };
    let press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        3,
        1,
        KeyModifiers::default(),
        true,
    );
    assert!(runtime.send_mouse_event_to_active(&press, surface)?);
    let written_after_click = runtime
        .session_backend()
        .written_input(session_id)
        .ok_or_else(|| CoreError::backend("test written", "missing written bytes"))?;
    assert!(written_after_click.ends_with(b"\x1b[<0;4;2M"));

    let wheel = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::ScrollUp),
        3,
        1,
        KeyModifiers::default(),
        false,
    );
    assert!(runtime.send_mouse_wheel_to_active(&wheel, surface, 3)?);
    let written_after_wheel = runtime
        .session_backend()
        .written_input(session_id)
        .ok_or_else(|| CoreError::backend("test written", "missing written bytes"))?;
    assert!(written_after_wheel.ends_with(b"\x1b[<64;4;2M\x1b[<64;4;2M\x1b[<64;4;2M"));
    Ok(())
}
