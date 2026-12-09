//! Headless GPUI 0.2.2 integration test for Left Sessions Sidebar drag-and-drop (`#604`).
//!
//! Uses `harness = false` so `main()` executes on the macOS AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` and a hidden (`show: false, focus: false`) GPUI window,
//! exercising live `MouseDownEvent` -> `MouseMoveEvent` -> `MouseUpEvent` dispatch through
//! `CockpitShell`, `AnyView::cached(SidebarPanelView)`, and `sidebar_drag_capture`.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("sidebar_drag_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{
        Application, Bounds, Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, WindowBounds,
        WindowOptions, point, px, size,
    };
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };
    use owo_mux_app::{CockpitShell, SimFixture};
    use owo_mux_core::SidebarMode;

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("FAIL: set_headless_activation_policy: {err}");
        std::process::exit(1);
    }

    Application::headless().run(|cx| {
        let mut fixture = match SimFixture::showcase() {
            Ok(fixture) => fixture,
            Err(err) => {
                eprintln!("FAIL: SimFixture::showcase failed: {err}");
                std::process::exit(1);
            }
        };
        fixture.folders.clear();
        fixture.sessions.truncate(2);
        for session in &mut fixture.sessions {
            session.folder_id = None;
        }
        if let Some(first) = fixture.sessions.first_mut() {
            first.is_active = true;
        }
        if let Some(second) = fixture.sessions.get_mut(1) {
            second.is_active = false;
        }
        fixture.sidebar_mode = SidebarMode::Expanded;
        fixture.right_drawer_tab = None;

        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1200.0), px(800.0)),
        };

        let window_handle = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                show: false,
                focus: false,
                ..Default::default()
            },
            |window, cx| match CockpitShell::new_simulated_entity(fixture, window, cx) {
                Ok(entity) => entity,
                Err(err) => {
                    eprintln!("FAIL: CockpitShell::new_simulated_entity failed: {err}");
                    std::process::exit(1);
                }
            },
        ) {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("FAIL: open_window failed: {err}");
                std::process::exit(1);
            }
        };

        cx.spawn(async move |cx| {
            let outcome: Result<(), String> = (|| {
                let (ns_view, ext_id, initial_ids) = window_handle
                    .update(cx, |shell, window, cx| {
                        let ext_id = shell
                            .sim_register_external_app_session(
                                "OSRS".into(),
                                "com.example.osrs".into(),
                                cx,
                            )
                            .map_err(|err| format!("register external app failed: {err}"))?;
                        let ids = shell.sim_session_ids();
                        window.refresh();
                        let ns_view = extract_ns_view_ptr(window)
                            .map_err(|err| format!("extract_ns_view_ptr failed: {err}"))?;
                        Ok::<_, String>((ns_view, ext_id, ids))
                    })
                    .map_err(|err| format!("initial window update failed: {err}"))??;

                if initial_ids.len() != 3 || initial_ids.last() != Some(&ext_id) {
                    return Err(format!(
                        "expected 3 sessions ending with external app {ext_id}, got {initial_ids:?}"
                    ));
                }

                // Initial synchronous frame draw so GPUI lays out Sidebar rows and populates spans.
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("initial frame draw failed: {err}"))?;

                let spans = window_handle
                    .update(cx, |shell, _window, _cx| shell.sim_sidebar_item_spans())
                    .map_err(|err| format!("read sidebar spans failed: {err}"))?;
                if spans.len() != 3 {
                    return Err(format!("expected 3 painted sidebar spans, got {spans:?}"));
                }
                let (first_top_y, first_bottom_y) = spans[0];
                let (ext_top_y, ext_bottom_y) = spans[2];
                if first_bottom_y <= first_top_y || ext_bottom_y <= ext_top_y {
                    return Err(format!("degenerate sidebar spans: {spans:?}"));
                }
                let ext_mid_y = (ext_top_y + ext_bottom_y) * 0.5;
                let sidebar_x = 120.0;

                // Scenario A: Sub-threshold click on External App Session must NOT activate on
                // mouse_down, and MUST activate on mouse_up.
                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_sidebar_session_mouse_down(ext_id, 2, ext_mid_y, window, cx);
                        let drag_state = shell.sim_sidebar_drag_state();
                        let activated = shell.sim_take_activated_external_app_sessions();
                        if drag_state != (true, false) {
                            return Err(format!(
                                "Scenario A mouse_down: expected armed non-dragging state (true, false), got {drag_state:?}"
                            ));
                        }
                        if !activated.is_empty() {
                            return Err(format!(
                                "Scenario A mouse_down: external app activated prematurely on mouse_down: {activated:?}"
                            ));
                        }
                        window.refresh();
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("Scenario A mouse_down update failed: {err}"))??;

                // Paint frame so `sidebar_drag_capture` is mounted for capture-phase mouse_up.
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("Scenario A armed frame draw failed: {err}"))?;

                window_handle
                    .update(cx, |shell, window, cx| {
                        let consumed = shell.sim_sidebar_drag_mouse_up(
                            &MouseUpEvent {
                                button: MouseButton::Left,
                                position: point(px(sidebar_x), px(ext_mid_y)),
                                modifiers: Modifiers::none(),
                                click_count: 1,
                            },
                            window,
                            cx,
                        );
                        if !consumed {
                            return Err(
                                "Scenario A mouse_up: expected mouse_up to be consumed".into()
                            );
                        }
                        let drag_state = shell.sim_sidebar_drag_state();
                        let activated = shell.sim_take_activated_external_app_sessions();
                        if drag_state != (false, false) {
                            return Err(format!(
                                "Scenario A mouse_up: expected cleared drag state, got {drag_state:?}"
                            ));
                        }
                        if activated != vec![ext_id] {
                            return Err(format!(
                                "Scenario A mouse_up: expected deferred external app activation [{ext_id}], got {activated:?}"
                            ));
                        }
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("Scenario A mouse_up update failed: {err}"))??;

                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("Scenario A post-up frame draw failed: {err}"))?;

                // Scenario B: Dragging the External App Session to the top slot while
                // `pending_scoped_shell_notify` is set on every transition must still repaint
                // `AnyView::cached(SidebarPanelView)`, reorder the session to index 0, and NEVER
                // activate the external app.
                let renders_before_down = window_handle
                    .update(cx, |shell, window, cx| {
                        let renders_before = shell.sim_sidebar_render_count();
                        shell.sim_set_pending_scoped_shell_notify(true);
                        shell.sim_sidebar_session_mouse_down(ext_id, 2, ext_mid_y, window, cx);
                        let activated = shell.sim_take_activated_external_app_sessions();
                        if !activated.is_empty() {
                            return Err(format!(
                                "Scenario B mouse_down: unexpected external app activation: {activated:?}"
                            ));
                        }
                        Ok::<_, String>(renders_before)
                    })
                    .map_err(|err| format!("Scenario B mouse_down failed: {err}"))??;

                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("Scenario B armed frame draw failed: {err}"))?;

                let renders_before_move = window_handle
                    .update(cx, |shell, _window, cx| {
                        let renders_after_down = shell.sim_sidebar_render_count();
                        if renders_after_down <= renders_before_down {
                            return Err(format!(
                                "Scenario B mouse_down: cached SidebarPanelView failed to repaint ({renders_before_down} -> {renders_after_down})"
                            ));
                        }
                        shell.sim_set_pending_scoped_shell_notify(true);
                        let consumed = shell.sim_sidebar_drag_mouse_move(
                            &MouseMoveEvent {
                                position: point(px(sidebar_x), px(first_top_y + 2.0)),
                                pressed_button: Some(MouseButton::Left),
                                modifiers: Modifiers::none(),
                            },
                            cx,
                        );
                        if !consumed {
                            return Err(
                                "Scenario B mouse_move: expected mouse_move to be consumed".into()
                            );
                        }
                        let drag_state = shell.sim_sidebar_drag_state();
                        if drag_state != (true, true) {
                            return Err(format!(
                                "Scenario B mouse_move: expected active drag (true, true), got {drag_state:?}"
                            ));
                        }
                        Ok::<_, String>(renders_after_down)
                    })
                    .map_err(|err| format!("Scenario B mouse_move failed: {err}"))??;

                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("Scenario B dragging frame draw failed: {err}"))?;

                let renders_before_up = window_handle
                    .update(cx, |shell, window, cx| {
                        let renders_after_move = shell.sim_sidebar_render_count();
                        if renders_after_move <= renders_before_move {
                            return Err(format!(
                                "Scenario B mouse_move: cached SidebarPanelView repaint was swallowed by pending_scoped_shell_notify ({renders_before_move} -> {renders_after_move})"
                            ));
                        }
                        shell.sim_set_pending_scoped_shell_notify(true);
                        let consumed = shell.sim_sidebar_drag_mouse_up(
                            &MouseUpEvent {
                                button: MouseButton::Left,
                                position: point(px(sidebar_x), px(first_top_y + 2.0)),
                                modifiers: Modifiers::none(),
                                click_count: 1,
                            },
                            window,
                            cx,
                        );
                        if !consumed {
                            return Err(
                                "Scenario B mouse_up: expected mouse_up to be consumed".into()
                            );
                        }
                        let drag_state = shell.sim_sidebar_drag_state();
                        let activated = shell.sim_take_activated_external_app_sessions();
                        let ordered = shell.sim_session_ids();
                        if drag_state != (false, false) {
                            return Err(format!(
                                "Scenario B mouse_up: expected cleared drag state, got {drag_state:?}"
                            ));
                        }
                        if !activated.is_empty() {
                            return Err(format!(
                                "Scenario B mouse_up: drag drop unexpectedly activated external app: {activated:?}"
                            ));
                        }
                        if ordered.first() != Some(&ext_id) {
                            return Err(format!(
                                "Scenario B mouse_up: expected external app {ext_id} reordered to index 0, got {ordered:?}"
                            ));
                        }
                        Ok::<_, String>(renders_after_move)
                    })
                    .map_err(|err| format!("Scenario B mouse_up failed: {err}"))??;

                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("Scenario B post-drop frame draw failed: {err}"))?;

                let renders_after_up = window_handle
                    .update(cx, |shell, _window, _cx| shell.sim_sidebar_render_count())
                    .map_err(|err| format!("read final render count failed: {err}"))?;
                if renders_after_up <= renders_before_up {
                    return Err(format!(
                        "Scenario B mouse_up: cached SidebarPanelView failed to repaint after drop ({renders_before_up} -> {renders_after_up})"
                    ));
                }

                Ok(())
            })();

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            match outcome {
                Ok(()) => {
                    println!("sidebar_drag_headless: ok");
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("FAIL: {err}");
                    std::process::exit(1);
                }
            }
        })
        .detach();
    });
}
