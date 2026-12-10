//! Headless GPUI 0.2.2 regression test for `#665`:
//! printable typing must not be silently dropped when `CockpitShell.focus_handle` holds focus
//! instead of `center_terminal_pane.focus_handle`, while normal focused `TerminalPane` typing
//! still delegates cleanly to `EntityInputHandler` with zero double-send.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("terminal_focus_typing_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{
        Application, Bounds, KeyDownEvent, Keystroke, Modifiers, WindowBounds, WindowOptions,
        point, px, size,
    };
    use owo_mux_app::macos_capture::set_headless_activation_policy;
    use owo_mux_app::{CockpitShell, SimFixture};

    fn printable_key_down(key: &str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: key.to_owned(),
                key_char: Some(key.to_owned()),
            },
            is_held: false,
        }
    }

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("FAIL: set_headless_activation_policy: {err}");
        std::process::exit(1);
    }

    Application::headless().run(|cx| {
        let fixture = match SimFixture::showcase() {
            Ok(fixture) => fixture,
            Err(err) => {
                eprintln!("FAIL: SimFixture::showcase failed: {err}");
                std::process::exit(1);
            }
        };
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
                let active_id = window_handle
                    .update(cx, |shell, window, cx| {
                        let active_id = shell
                            .sim_session_ids()
                            .first()
                            .copied()
                            .ok_or_else(|| "no simulated session".to_owned())?;
                        shell
                            .sim_focus_session(active_id, cx)
                            .map_err(|err| format!("sim_focus_session failed: {err}"))?;
                        shell.sim_focus_shell_root(window);
                        if shell.sim_is_center_pane_focused(window, cx) {
                            return Err(
                                "setup error: center pane should be blurred when shell root is focused"
                                    .to_owned(),
                            );
                        }
                        Ok::<_, String>(active_id)
                    })
                    .map_err(|err| format!("setup update failed: {err}"))??;

                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_dispatch_key_down(&printable_key_down("a"), window, cx);
                        let written = shell.sim_written_input(active_id);
                        if written != b"a" {
                            return Err(format!(
                                "Scenario 1: expected printable 'a' to be written when shell root held focus, got {:?}",
                                String::from_utf8_lossy(&written)
                            ));
                        }
                        if !shell.sim_is_center_pane_focused(window, cx) {
                            return Err(
                                "Scenario 1: expected center_terminal_pane to regain GPUI focus"
                                    .to_owned(),
                            );
                        }
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 1 update failed: {err}"))??;

                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_dispatch_key_down(&printable_key_down("b"), window, cx);
                        let written_after_keydown = shell.sim_written_input(active_id);
                        if written_after_keydown != b"a" {
                            return Err(format!(
                                "Scenario 2: focused pane must delegate 'b' to EntityInputHandler without double-send, got {:?}",
                                String::from_utf8_lossy(&written_after_keydown)
                            ));
                        }
                        shell.sim_replace_center_text("b", window, cx);
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 2a update failed: {err}"))??;

                window_handle
                    .update(cx, |shell, window, cx| {
                        let written_after_ime = shell.sim_written_input(active_id);
                        if written_after_ime != b"ab" {
                            return Err(format!(
                                "Scenario 2: expected EntityInputHandler to write 'b' once, got {:?}",
                                String::from_utf8_lossy(&written_after_ime)
                            ));
                        }

                        shell.sim_set_center_ime_marked_text(Some("´"), window, cx);
                        shell.sim_dispatch_key_down(&printable_key_down("e"), window, cx);
                        let written_during_ime = shell.sim_written_input(active_id);
                        if written_during_ime != b"ab" {
                            return Err(format!(
                                "Scenario 2: active IME marked text must delegate cleanly, got {:?}",
                                String::from_utf8_lossy(&written_during_ime)
                            ));
                        }
                        shell.sim_set_center_ime_marked_text(None, window, cx);
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 2b update failed: {err}"))??;

                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_focus_shell_root(window);
                        shell.sim_schedule_pane_focus(true, cx);
                        if shell.sim_pending_focus_flags() != (false, true) {
                            return Err(format!(
                                "Scenario 3: expected helper pending focus (false, true), got {:?}",
                                shell.sim_pending_focus_flags()
                            ));
                        }
                        shell.sim_schedule_pane_focus(false, cx);
                        if shell.sim_pending_focus_flags() != (true, false) {
                            return Err(format!(
                                "Scenario 3: expected center pending focus (true, false), got {:?}",
                                shell.sim_pending_focus_flags()
                            ));
                        }
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 3 update failed: {err}"))??;

                window_handle
                    .update(cx, |shell, window, cx| {
                        // Scenario 4 (#666): commit_pane_ime_text ignores Helper commits when Helper is hidden.
                        let helper_id = shell
                            .sim_ensure_helper_session(window, cx)
                            .ok_or_else(|| "Scenario 4: failed to ensure helper session".to_owned())?;
                        let before_len = shell.sim_written_input(helper_id).len();
                        shell.sim_commit_helper_ime_text("stray-ime", cx);
                        let after_len = shell.sim_written_input(helper_id).len();
                        if after_len != before_len {
                            return Err(format!(
                                "Scenario 4: hidden Helper must ignore commit_pane_ime_text (before={before_len}, after={after_len})"
                            ));
                        }

                        // Scenario 5 (#666): stale sidebar_context_menu / buddy_picker are cleared in place.
                        let missing_id = owo_mux_core::SessionId::new(999_999);
                        shell.sim_seed_stale_target_overlays(missing_id);
                        if shell.sim_overlay_state(cx) != (true, true, true) {
                            return Err(format!(
                                "Scenario 5: expected seeded stale overlays to report open, got {:?}",
                                shell.sim_overlay_state(cx)
                            ));
                        }
                        shell.sim_prune_stale_target_overlays();
                        if shell.sim_overlay_state(cx) != (false, false, false) {
                            return Err(format!(
                                "Scenario 5: expected stale overlays to be cleared in place, got {:?}",
                                shell.sim_overlay_state(cx)
                            ));
                        }

                        // Scenario 6 (#666): switching sessions clears stale center IME marked text.
                        let session_ids = shell.sim_session_ids();
                        if session_ids.len() >= 2 {
                            let target_id = session_ids[1];
                            shell.sim_set_center_ime_marked_text(Some("´"), window, cx);
                            if !shell.sim_has_center_ime_marked_text(cx) {
                                return Err(
                                    "Scenario 6: setup failed to set center IME marked text"
                                        .to_owned(),
                                );
                            }
                            shell.sim_focus_session_with_window(target_id, window, cx);
                            if shell.sim_has_center_ime_marked_text(cx) {
                                return Err(
                                    "Scenario 6: switching sessions must clear center IME marked text"
                                        .to_owned(),
                                );
                            }
                        }

                        // Scenario 7 (#666): ensure_window_first_responder succeeds on the live headless NSWindow.
                        if !shell.sim_ensure_window_first_responder(window) {
                            return Err(
                                "Scenario 7: ensure_window_first_responder returned false on live headless window"
                                    .to_owned(),
                            );
                        }
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenarios 4-7 update failed: {err}"))??;

                Ok(())
            })();

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            match outcome {
                Ok(()) => {
                    println!("terminal_focus_typing_headless: ok");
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
