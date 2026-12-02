use code_buddy_app::GhosttyTerminalBackend;
use code_buddy_core::{
    CellSemanticContent, ClickCursorContext, ClickCursorPlan, ClickCursorTrigger, CoreError,
    CursorSource, EffectiveCursor, KeyModifiers, PromptRegionLayer, PromptShellState, SessionId,
    SimTerminalBackend, TerminalBackend, TerminalCellPoint, TerminalMouseAction,
    TerminalMouseButton, TerminalMouseEvent, TerminalMouseSurface, TerminalScroll, TerminalSize,
    detect_tui_prompt_box_at, locate_effective_cursor, plan_click_cursor_move,
    plan_click_to_cursor_bytes, resolve_pending_cursor_move,
};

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
        surface_x_px: f32::from(col) * 8.0 + 14.0,
        surface_y_px: f32::from(row) * 16.0 + 18.0,
        cell: TerminalCellPoint { col, row },
        any_button_pressed,
    }
}

fn default_surface(size: TerminalSize) -> TerminalMouseSurface {
    TerminalMouseSurface {
        width_px: u32::from(size.cols()) * size.cell_width_px() + 20,
        height_px: u32::from(size.rows()) * size.cell_height_px() + 20,
        cell_width_px: size.cell_width_px(),
        cell_height_px: size.cell_height_px(),
        padding_px: 10,
    }
}

#[test]
fn ghostty_terminal_backend_encodes_all_decset_mouse_modes_formats_and_matches_sim_parity()
-> Result<(), CoreError> {
    let size = TerminalSize::new(40, 10, 8, 16)?;
    let surface = default_surface(size);
    let mut ghostty = GhosttyTerminalBackend::new(size)?;
    let mut sim = SimTerminalBackend::new(size);

    assert!(!ghostty.mouse_tracking_enabled()?);
    assert!(!ghostty.active_screen_is_alternate()?);
    assert!(ghostty.viewport_is_active()?);
    assert!(!ghostty.cursor_at_prompt()?);
    assert!(!ghostty.cursor_pending_wrap()?);

    ghostty.feed_bytes(b"\x1b[?1002h\x1b[?1006h")?;
    sim.feed_bytes(b"\x1b[?1002h\x1b[?1006h")?;
    assert!(ghostty.mouse_tracking_enabled()?);
    assert!(sim.mouse_tracking_enabled()?);

    let cases = [
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::Left),
            4,
            2,
            KeyModifiers::default(),
            true,
        ),
        mouse_event(
            TerminalMouseAction::Motion,
            Some(TerminalMouseButton::Left),
            5,
            2,
            KeyModifiers::default(),
            true,
        ),
        mouse_event(
            TerminalMouseAction::Motion,
            Some(TerminalMouseButton::Left),
            5,
            2,
            KeyModifiers::default(),
            true,
        ),
        mouse_event(
            TerminalMouseAction::Release,
            Some(TerminalMouseButton::Left),
            5,
            2,
            KeyModifiers::default(),
            false,
        ),
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::Middle),
            7,
            3,
            KeyModifiers {
                alt: true,
                control: true,
                ..KeyModifiers::default()
            },
            true,
        ),
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::Right),
            1,
            0,
            KeyModifiers::default(),
            true,
        ),
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::ScrollUp),
            9,
            4,
            KeyModifiers::default(),
            false,
        ),
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::ScrollDown),
            9,
            4,
            KeyModifiers::default(),
            false,
        ),
        mouse_event(
            TerminalMouseAction::Motion,
            None,
            10,
            4,
            KeyModifiers::default(),
            false,
        ),
        mouse_event(
            TerminalMouseAction::Press,
            Some(TerminalMouseButton::Left),
            99,
            99,
            KeyModifiers::default(),
            true,
        ),
    ];

    for event in cases {
        let ghostty_bytes = ghostty.encode_mouse_event(&event, surface)?;
        let sim_bytes = sim.encode_mouse_event(&event, surface)?;
        assert_eq!(
            ghostty_bytes, sim_bytes,
            "drift between GhosttyTerminalBackend and SimTerminalBackend for {event:?}"
        );
    }

    ghostty.feed_bytes(b"\x1b[?1003h\x1b[?1006h")?;
    let hover = mouse_event(
        TerminalMouseAction::Motion,
        None,
        12,
        5,
        KeyModifiers::default(),
        false,
    );
    assert_eq!(
        ghostty.encode_mouse_event(&hover, surface)?,
        b"\x1b[<35;13;6M"
    );

    ghostty.feed_bytes(b"\x1b[?1003l\x1b[?1006l\x1b[?9h")?;
    let x10_press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        4,
        2,
        KeyModifiers {
            shift: true,
            control: true,
            ..KeyModifiers::default()
        },
        true,
    );
    let x10_release = mouse_event(
        TerminalMouseAction::Release,
        Some(TerminalMouseButton::Left),
        4,
        2,
        KeyModifiers::default(),
        false,
    );
    assert_eq!(
        ghostty.encode_mouse_event(&x10_press, surface)?,
        vec![0x1b, b'[', b'M', 32, 37, 35]
    );
    assert!(
        ghostty
            .encode_mouse_event(&x10_release, surface)?
            .is_empty()
    );

    ghostty.feed_bytes(b"\x1b[?9l\x1b[?1000h\x1b[?1005h")?;
    let utf8_press = mouse_event(
        TerminalMouseAction::Press,
        Some(TerminalMouseButton::Left),
        4,
        2,
        KeyModifiers::default(),
        true,
    );
    assert_eq!(
        ghostty.encode_mouse_event(&utf8_press, surface)?,
        vec![0x1b, b'[', b'M', 32, 37, 35]
    );

    ghostty.feed_bytes(b"\x1b[?1005l\x1b[?1015h")?;
    assert_eq!(
        ghostty.encode_mouse_event(&utf8_press, surface)?,
        b"\x1b[32;5;3M"
    );

    ghostty.feed_bytes(b"\x1b[?1015l\x1b[?1016h")?;
    let pixel_click = TerminalMouseEvent {
        action: TerminalMouseAction::Press,
        button: Some(TerminalMouseButton::Left),
        modifiers: KeyModifiers::default(),
        surface_x_px: 35.0,
        surface_y_px: 42.0,
        cell: TerminalCellPoint { col: 3, row: 2 },
        any_button_pressed: true,
    };
    assert_eq!(
        ghostty.encode_mouse_event(&pixel_click, surface)?,
        b"\x1b[<0;25;32M"
    );

    let tiny_surface = TerminalMouseSurface {
        width_px: 4,
        height_px: 4,
        cell_width_px: 8,
        cell_height_px: 16,
        padding_px: 10,
    };
    let tiny_pixel_click = TerminalMouseEvent {
        surface_x_px: 2.0,
        surface_y_px: 2.0,
        ..pixel_click
    };
    assert_eq!(
        ghostty.encode_mouse_event(&tiny_pixel_click, tiny_surface)?,
        b"\x1b[<0;1;1M"
    );

    ghostty.feed_bytes(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1016l")?;
    assert!(!ghostty.mouse_tracking_enabled()?);
    assert!(ghostty.encode_mouse_event(&utf8_press, surface)?.is_empty());
    Ok(())
}

#[test]
fn ghostty_terminal_backend_reports_alt_screen_alt_scroll_viewport_pending_wrap_and_osc133()
-> Result<(), CoreError> {
    let size = TerminalSize::new(10, 4, 8, 16)?;
    let mut ghostty = GhosttyTerminalBackend::new(size)?;

    ghostty.feed_bytes(b"line1\r\nline2\r\nline3\r\nline4\r\nline5\r\n")?;
    assert!(ghostty.viewport_is_active()?);
    ghostty.scroll_viewport(TerminalScroll::Top)?;
    assert!(!ghostty.viewport_is_active()?);
    ghostty.scroll_viewport(TerminalScroll::Bottom)?;
    assert!(ghostty.viewport_is_active()?);

    ghostty.feed_bytes(b"\x1b[?1049h\x1b[?1007h")?;
    assert!(ghostty.active_screen_is_alternate()?);
    assert!(ghostty.alt_scroll_enabled()?);
    ghostty.feed_bytes(b"\x1b[?1007l\x1b[?1049l")?;
    assert!(!ghostty.active_screen_is_alternate()?);
    assert!(!ghostty.alt_scroll_enabled()?);

    ghostty.feed_bytes(b"\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07\xe6\xbc\xa2ab")?;
    assert!(ghostty.cursor_at_prompt()?);
    let snapshot = ghostty.snapshot()?;
    assert_eq!(
        snapshot.cell(0, 0).map(|cell| cell.semantic_content),
        Some(CellSemanticContent::Prompt)
    );
    assert_eq!(
        snapshot.cell(0, 2).map(|cell| cell.semantic_content),
        Some(CellSemanticContent::Input)
    );

    let ctx = ClickCursorContext {
        mouse_tracking_enabled: ghostty.mouse_tracking_enabled()?,
        active_screen_is_alternate: ghostty.active_screen_is_alternate()?,
        viewport_is_active: ghostty.viewport_is_active()?,
        application_cursor_keys: ghostty.application_cursor_keys_enabled()?,
        cursor_pending_wrap: ghostty.cursor_pending_wrap()?,
    };
    assert_eq!(
        plan_click_to_cursor_bytes(&snapshot, TerminalCellPoint { col: 0, row: 0 }, ctx),
        Some(b"\x1b[D".repeat(3))
    );

    ghostty.feed_bytes(b"\x1b[2J\x1b[H0123456789")?;
    assert!(ghostty.cursor_pending_wrap()?);
    let full_row_snapshot = ghostty.snapshot()?;
    let pending_ctx = ClickCursorContext {
        mouse_tracking_enabled: ghostty.mouse_tracking_enabled()?,
        active_screen_is_alternate: ghostty.active_screen_is_alternate()?,
        viewport_is_active: ghostty.viewport_is_active()?,
        application_cursor_keys: ghostty.application_cursor_keys_enabled()?,
        cursor_pending_wrap: ghostty.cursor_pending_wrap()?,
    };
    assert_eq!(
        plan_click_to_cursor_bytes(
            &full_row_snapshot,
            TerminalCellPoint { col: 9, row: 0 },
            pending_ctx
        ),
        Some(b"\x1b[D".to_vec())
    );

    ghostty.feed_bytes(b"\x1b]133;C\x07\r\ncommand output")?;
    assert!(!ghostty.cursor_at_prompt()?);
    Ok(())
}

#[test]
fn ghostty_terminal_backend_supports_claude_codex_and_agy_prompt_boxes_and_two_phase_cursor()
-> Result<(), CoreError> {
    let size = TerminalSize::new(40, 10, 8, 16)?;
    let mut ghostty = GhosttyTerminalBackend::new(size)?;
    let rule = "─".repeat(36);

    let claude = format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07claude\x1b]133;C\x07\x1b[2J\x1b[?25l\
         \x1b[1;1HAgent reply\
         \x1b[2;1H{rule}\
         \x1b[3;1H❯ long first line of \x1b[7mp\x1b[27mrompt\
         \x1b[4;1H  hi\
         \x1b[5;1H  third line target text\
         \x1b[6;1H{rule}"
    );
    ghostty.feed_bytes(claude.as_bytes())?;
    assert!(!ghostty.cursor_at_prompt()?);

    let claude_snap = ghostty.snapshot()?;
    let claude_region = detect_tui_prompt_box_at(&claude_snap, 2)
        .ok_or_else(|| CoreError::backend("test", "expected ghostty claude box"))?;
    assert_eq!(claude_region.layer, PromptRegionLayer::TuiPromptBox);
    assert_eq!(
        locate_effective_cursor(&claude_snap, &claude_region),
        Some(EffectiveCursor {
            point: TerminalCellPoint { col: 21, row: 2 },
            source: CursorSource::SoftwareInverse,
        })
    );

    let ctx = ClickCursorContext {
        mouse_tracking_enabled: ghostty.mouse_tracking_enabled()?,
        active_screen_is_alternate: ghostty.active_screen_is_alternate()?,
        viewport_is_active: ghostty.viewport_is_active()?,
        application_cursor_keys: ghostty.application_cursor_keys_enabled()?,
        cursor_pending_wrap: ghostty.cursor_pending_wrap()?,
    };
    let shell_state = PromptShellState {
        shell_integration_active: true,
        cursor_at_prompt: false,
    };
    let Some(ClickCursorPlan::TwoPhase {
        initial_bytes,
        pending,
    }) = plan_click_cursor_move(
        SessionId::new(1),
        &claude_snap,
        TerminalCellPoint { col: 18, row: 4 },
        ClickCursorTrigger::PlainClick,
        ctx,
        shell_state,
        500,
    )
    else {
        return Err(CoreError::backend(
            "test",
            "expected TwoPhase plan on ghostty claude box",
        ));
    };
    assert_eq!(initial_bytes, b"\x1b[B\x1b[B");

    let claude_redraw =
        "\x1b[3;1H❯ long first line of prompt\x1b[5;1H  th\x1b[7mi\x1b[27mrd line target text";
    ghostty.feed_bytes(claude_redraw.as_bytes())?;
    let redrawn_snap = ghostty.snapshot()?;
    assert_eq!(
        resolve_pending_cursor_move(&pending, &redrawn_snap, ctx, 540),
        Some(b"\x1b[C".repeat(14))
    );

    let codex_bg = "\x1b[48;2;36;41;54m";
    let pad = " ".repeat(36);
    let codex = format!(
        "\x1b[0m\x1b[2J\x1b[?25h\
         \x1b[2;1H{codex_bg}{pad}\x1b[0m\
         \x1b[3;1H{codex_bg} › codex line one                   \x1b[0m\
         \x1b[4;1H{codex_bg}   codex line two                   \x1b[0m\
         \x1b[5;1H{codex_bg}{pad}\x1b[0m\
         \x1b[3;10H"
    );
    ghostty.feed_bytes(codex.as_bytes())?;
    let codex_snap = ghostty.snapshot()?;
    let codex_region = detect_tui_prompt_box_at(&codex_snap, 2)
        .ok_or_else(|| CoreError::backend("test", "expected ghostty codex shaded box"))?;
    assert_eq!(codex_region.box_top, 2);
    assert_eq!(codex_region.box_bottom, 3);
    assert_eq!(
        locate_effective_cursor(&codex_snap, &codex_region),
        Some(EffectiveCursor {
            point: TerminalCellPoint { col: 9, row: 2 },
            source: CursorSource::Hardware,
        })
    );

    let agy = "\x1b[0m\x1b[2J\x1b[?25h\
         \x1b[1;1H╭────────────────────────╮\
         \x1b[2;1H│ > agy first line       │\
         \x1b[3;1H│   agy second line      │\
         \x1b[4;1H╰────────────────────────╯\
         \x1b[2;10H";
    ghostty.feed_bytes(agy.as_bytes())?;
    let agy_snap = ghostty.snapshot()?;
    let agy_region = detect_tui_prompt_box_at(&agy_snap, 1)
        .ok_or_else(|| CoreError::backend("test", "expected ghostty agy box"))?;
    assert_eq!(agy_region.box_top, 1);
    assert_eq!(agy_region.box_bottom, 2);
    assert_eq!(
        agy_region.row_span(1).map(|s| (s.min_col, s.max_col)),
        Some((4, 24))
    );
    assert_eq!(
        plan_click_cursor_move(
            SessionId::new(1),
            &agy_snap,
            TerminalCellPoint { col: 0, row: 1 },
            ClickCursorTrigger::PlainClick,
            ctx,
            shell_state,
            600,
        ),
        Some(ClickCursorPlan::Immediate(b"\x1b[D".repeat(5)))
    );
    Ok(())
}
