//! Headless GPUI 0.2.2 regression test for macOS App Menu action dispatch (`#445`).
//!
//! Uses `harness = false` so `main()` executes on the macOS AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` and hidden (`show: false, focus: false`) GPUI windows.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("app_menu_dispatch_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{
        Action, Application, Bounds, Context, FocusHandle, Keystroke, Render, Window, WindowBounds,
        WindowOptions, div, prelude::*, px, size,
    };
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };
    use owo_mux_app::{
        OpenSettings, ResetLayout, ToggleCommandPalette, ToggleSystemMonitor, ToggleTicketsKanban,
        bind_app_keys, build_app_menus, on_window_action,
    };

    struct MenuDispatchTestView {
        focus_handle: FocusHandle,
        handle_open_settings_on_root: bool,
        events: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for MenuDispatchTestView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let root = div()
                .id("menu-dispatch-test-root")
                .track_focus(&self.focus_handle);
            if self.handle_open_settings_on_root {
                root.on_action(cx.listener(|view, _: &OpenSettings, _window, _cx| {
                    view.events.borrow_mut().push("root:OpenSettings");
                }))
            } else {
                root
            }
        }
    }

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("FAIL: set_headless_activation_policy: {err}");
        std::process::exit(1);
    }

    Application::headless().run(|cx| {
        bind_app_keys(cx);
        cx.set_menus(build_app_menus());

        let bounds = Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: size(px(320.0), px(200.0)),
        };
        let events: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let events_for_view = Rc::clone(&events);

        let window_handle = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                show: false,
                focus: false,
                ..Default::default()
            },
            |_window, cx| {
                cx.new(|cx| MenuDispatchTestView {
                    focus_handle: cx.focus_handle(),
                    handle_open_settings_on_root: false,
                    events: events_for_view,
                })
            },
        ) {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("FAIL: open_window failed: {err}");
                std::process::exit(1);
            }
        };

        on_window_action::<OpenSettings, _>(window_handle, cx, |view, _window, _cx| {
            view.events.borrow_mut().push("global:OpenSettings");
        });
        on_window_action::<ResetLayout, _>(window_handle, cx, |view, _window, _cx| {
            view.events.borrow_mut().push("global:ResetLayout");
        });
        on_window_action::<ToggleCommandPalette, _>(window_handle, cx, |view, _window, _cx| {
            view.events.borrow_mut().push("global:ToggleCommandPalette");
        });
        on_window_action::<ToggleTicketsKanban, _>(window_handle, cx, |view, _window, _cx| {
            view.events.borrow_mut().push("global:ToggleTicketsKanban");
        });
        on_window_action::<ToggleSystemMonitor, _>(window_handle, cx, |view, _window, _cx| {
            view.events.borrow_mut().push("global:ToggleSystemMonitor");
        });

        let events_for_task = Rc::clone(&events);
        cx.spawn(async move |cx| {
            let outcome: Result<(), String> = (|| {
                // Scenario A: Dispatch all 5 actions while focus is outside any root handler.
                // GPUI 0.2.2 takes the window out of `cx.windows` during `window_handle.update`,
                // so global `cx.on_action` fallbacks MUST defer `window_handle.update`.
                let actions: [Box<dyn Action>; 5] = [
                    OpenSettings.boxed_clone(),
                    ResetLayout.boxed_clone(),
                    ToggleCommandPalette.boxed_clone(),
                    ToggleTicketsKanban.boxed_clone(),
                    ToggleSystemMonitor.boxed_clone(),
                ];
                for action in actions {
                    window_handle
                        .update(cx, |_view, window, cx| {
                            window.dispatch_action(action, cx);
                        })
                        .map_err(|err| format!("dispatch_action window update failed: {err}"))?;
                }

                let expected_global = vec![
                    "global:OpenSettings",
                    "global:ResetLayout",
                    "global:ToggleCommandPalette",
                    "global:ToggleTicketsKanban",
                    "global:ToggleSystemMonitor",
                ];
                let recorded_global = events_for_task.borrow().clone();
                if recorded_global != expected_global {
                    return Err(format!(
                        "global menu fallback actions did not execute: expected {expected_global:?}, got {recorded_global:?}"
                    ));
                }

                events_for_task.borrow_mut().clear();
                let expected_cmd_k = Keystroke::parse("cmd-k")
                    .map_err(|err| format!("parse cmd-k failed: {err}"))?;
                let expected_cmd_shift_p = Keystroke::parse("cmd-shift-p")
                    .map_err(|err| format!("parse cmd-shift-p failed: {err}"))?;
                let dispatched_cmd_k = window_handle
                    .update(cx, |_view, window, cx| {
                        let bindings = window.bindings_for_action(&ToggleCommandPalette);
                        let first_is_cmd_k = bindings.first().is_some_and(|binding| {
                            binding.keystrokes().len() == 1
                                && binding.keystrokes()[0].inner() == &expected_cmd_k
                        });
                        if !first_is_cmd_k {
                            return Err(format!(
                                "ToggleCommandPalette primary binding must be cmd-k, got {bindings:?}"
                            ));
                        }
                        let has_cmd_shift_p = bindings.iter().any(|binding| {
                            binding.keystrokes().len() == 1
                                && binding.keystrokes()[0].inner() == &expected_cmd_shift_p
                        });
                        if !has_cmd_shift_p {
                            return Err(format!(
                                "ToggleCommandPalette secondary alias cmd-shift-p missing: {bindings:?}"
                            ));
                        }
                        Ok(window.dispatch_keystroke(expected_cmd_k.clone(), cx))
                    })
                    .map_err(|err| format!("cmd-k window update failed: {err}"))??;
                if !dispatched_cmd_k {
                    return Err("window.dispatch_keystroke(cmd-k) was not handled".into());
                }
                let recorded_cmd_k = events_for_task.borrow().clone();
                if recorded_cmd_k != vec!["global:ToggleCommandPalette"] {
                    return Err(format!(
                        "cmd-k keystroke did not dispatch ToggleCommandPalette: got {recorded_cmd_k:?}"
                    ));
                }

                // Scenario B: Enable root `.on_action` for OpenSettings and focus the root view;
                // force a synchronous frame draw so GPUI rebuilds its dispatch tree, then verify
                // OpenSettings hits the root listener without bubbling to the global fallback.
                events_for_task.borrow_mut().clear();
                let ns_view = window_handle
                    .update(cx, |view, window, cx| {
                        view.handle_open_settings_on_root = true;
                        view.focus_handle.focus(window);
                        cx.notify();
                        window.refresh();
                        extract_ns_view_ptr(window)
                    })
                    .map_err(|err| format!("enable root handler failed: {err}"))?
                    .map_err(|err| format!("extract_ns_view_ptr failed: {err}"))?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("sync frame draw failed: {err}"))?;
                window_handle
                    .update(cx, |_view, window, cx| {
                        window.dispatch_action(OpenSettings.boxed_clone(), cx);
                    })
                    .map_err(|err| format!("root OpenSettings dispatch failed: {err}"))?;

                let recorded_root = events_for_task.borrow().clone();
                if recorded_root != vec!["root:OpenSettings"] {
                    return Err(format!(
                        "focused root OpenSettings handler mismatch: expected [\"root:OpenSettings\"], got {recorded_root:?}"
                    ));
                }

                // Scenario C: Closed-window safety — remove the window first, then dispatch a
                // global action so `on_window_action`'s deferred `window_handle.update` actually
                // executes against the closed window without panicking or running the callback.
                events_for_task.borrow_mut().clear();
                window_handle
                    .update(cx, |_view, window, _cx| {
                        window.remove_window();
                    })
                    .map_err(|err| format!("remove_window failed: {err}"))?;
                cx.update(|cx| {
                    cx.dispatch_action(&OpenSettings);
                })
                .map_err(|err| format!("closed-window global dispatch failed: {err}"))?;

                let recorded_closed = events_for_task.borrow().clone();
                if !recorded_closed.is_empty() {
                    return Err(format!(
                        "closed-window global dispatch unexpectedly ran callback: {recorded_closed:?}"
                    ));
                }

                Ok(())
            })();

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            match outcome {
                Ok(()) => {
                    println!("app_menu_dispatch_headless: ok");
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
