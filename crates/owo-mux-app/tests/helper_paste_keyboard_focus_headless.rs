//! Headless GPUI 0.2.2 + real macOS `NSEvent` -> `GPUIView` regression test for `#668`:
//! copying from docked `OwO Helper`, pasting into Center Session, and typing printable
//! characters + Backspace must never freeze printable keyboard input.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("helper_paste_keyboard_focus_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use std::ffi::c_void;

    use gpui::{Application, Bounds, KeyBinding, WindowBounds, WindowOptions, point, px, size};
    use objc2::class;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, ProtocolObject};
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSPoint, NSString};
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };
    use owo_mux_app::{
        CockpitShell, EditCopy, EditCut, EditPaste, EditSelectAll, SimFixture, build_app_menus,
        on_window_action,
    };

    const NS_EVENT_TYPE_KEY_DOWN: usize = 10;
    const NS_COMMAND_KEY_MASK: u64 = 1 << 20;
    const KVK_ANSI_A: u16 = 0x00;
    const KVK_ANSI_B: u16 = 0x0B;
    const KVK_ANSI_V: u16 = 0x09;
    const KVK_DELETE: u16 = 0x33;
    const NSPB_TYPE_STRING: &str = "public.utf8-plain-text";

    struct PasteboardSnapshot {
        items: Vec<Vec<(String, Vec<u8>)>>,
    }

    impl PasteboardSnapshot {
        fn capture_general() -> Self {
            let pboard = NSPasteboard::generalPasteboard();
            let mut items = Vec::new();
            if let Some(pb_items) = pboard.pasteboardItems() {
                for item in pb_items {
                    let mut reps = Vec::new();
                    for ty in item.types() {
                        if let Some(data) = item.dataForType(&ty) {
                            reps.push((ty.to_string(), data.to_vec()));
                        }
                    }
                    if !reps.is_empty() {
                        items.push(reps);
                    }
                }
            }
            Self { items }
        }

        fn restore_general(&self) {
            let pboard = NSPasteboard::generalPasteboard();
            pboard.clearContents();
            if self.items.is_empty() {
                return;
            }
            let mut objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
                Vec::with_capacity(self.items.len());
            for reps in &self.items {
                let item = NSPasteboardItem::new();
                for (ty, bytes) in reps {
                    let ns_ty = NSString::from_str(ty);
                    let ns_data = NSData::with_bytes(bytes);
                    let _ = item.setData_forType(&ns_data, &ns_ty);
                }
                objects.push(ProtocolObject::from_retained(item));
            }
            let array = NSArray::from_retained_slice(&objects);
            let _ = pboard.writeObjects(&array);
        }
    }

    fn write_plain_text_clipboard(text: &str) -> Result<(), String> {
        let pboard = NSPasteboard::generalPasteboard();
        pboard.clearContents();
        let item = NSPasteboardItem::new();
        let ns_data = NSData::with_bytes(text.as_bytes());
        if !item.setData_forType(&ns_data, &NSString::from_str(NSPB_TYPE_STRING)) {
            return Err("NSPasteboardItem::setData_forType failed".to_owned());
        }
        let writable: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(item);
        let array = NSArray::from_retained_slice(&[writable]);
        if !pboard.writeObjects(&array) {
            return Err("NSPasteboard::writeObjects failed".to_owned());
        }
        Ok(())
    }

    fn build_ns_key_down(
        ns_view: *mut c_void,
        key_code: u16,
        characters: &str,
        modifier_flags: u64,
    ) -> Result<Retained<AnyObject>, String> {
        let view = ns_view as *mut AnyObject;
        let win: *mut AnyObject = unsafe { msg_send![view, window] };
        if win.is_null() {
            return Err("[GPUIView window] returned nil".to_owned());
        }
        let window_number: isize = unsafe { msg_send![win, windowNumber] };
        let chars = NSString::from_str(characters);
        let null_ctx: *mut AnyObject = std::ptr::null_mut();
        let loc = NSPoint::new(0.0, 0.0);
        let ev: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                class!(NSEvent),
                keyEventWithType: NS_EVENT_TYPE_KEY_DOWN,
                location: loc,
                modifierFlags: modifier_flags,
                timestamp: 0.0f64,
                windowNumber: window_number,
                context: null_ctx,
                characters: &*chars,
                charactersIgnoringModifiers: &*chars,
                isARepeat: Bool::NO,
                keyCode: key_code
            ]
        };
        ev.ok_or_else(|| format!("[NSEvent keyEventWithType:] returned nil for {key_code:#x}"))
    }

    fn send_cmd_v(ns_view: *mut c_void) -> Result<(), String> {
        let ev = build_ns_key_down(ns_view, KVK_ANSI_V, "v", NS_COMMAND_KEY_MASK)?;
        let view = ns_view as *mut AnyObject;
        let handled: Bool = unsafe { msg_send![view, performKeyEquivalent: &*ev] };
        if !handled.as_bool() {
            return Err("expected GPUIView::performKeyEquivalent:(Cmd+V) to return YES".to_owned());
        }
        Ok(())
    }

    fn send_key_down(ns_view: *mut c_void, key_code: u16, characters: &str) -> Result<(), String> {
        let ev = build_ns_key_down(ns_view, key_code, characters, 0)?;
        let view = ns_view as *mut AnyObject;
        unsafe {
            let _: () = msg_send![view, keyDown: &*ev];
        }
        Ok(())
    }

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("FAIL: set_headless_activation_policy: {err}");
        std::process::exit(1);
    }

    Application::headless().run(|cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-x", EditCut, Some("EditMenu")),
            KeyBinding::new("cmd-c", EditCopy, Some("EditMenu")),
            KeyBinding::new("cmd-v", EditPaste, Some("EditMenu")),
            KeyBinding::new("cmd-a", EditSelectAll, Some("EditMenu")),
        ]);
        cx.set_menus(build_app_menus());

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

        on_window_action::<EditPaste, _>(window_handle, cx, |shell, window, cx| {
            shell.menu_edit_paste(window, cx);
        });

        cx.spawn(async move |cx| {
            let saved_clipboard = PasteboardSnapshot::capture_general();
            let outcome: Result<(), String> = (|| {
                let (ns_view, center_id, helper_id) = window_handle
                    .update(cx, |shell, window, cx| {
                        let center_id = shell
                            .sim_session_ids()
                            .first()
                            .copied()
                            .ok_or_else(|| "no simulated center session".to_owned())?;
                        shell
                            .sim_focus_session(center_id, cx)
                            .map_err(|err| format!("sim_focus_session failed: {err}"))?;
                        let helper_id = shell
                            .sim_open_and_focus_helper(window, cx)
                            .ok_or_else(|| "sim_open_and_focus_helper returned None".to_owned())?;
                        cx.notify();
                        window.refresh();
                        let ptr = extract_ns_view_ptr(window)
                            .map_err(|err| format!("extract_ns_view_ptr failed: {err}"))?;
                        Ok::<_, String>((ptr, center_id, helper_id))
                    })
                    .map_err(|err| format!("initial setup failed: {err}"))??;

                // Draw frame with Helper focused so RightDrawerPanelView caches Helper's EntityInputHandler.
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw helper-focused frame failed: {err}"))?;

                // Scenario 1: Copy from Helper -> focus Center (with pending_scoped_shell_notify race
                // where a prior scoped notify could skip notify_all_cached_panels) -> draw -> Cmd+V ->
                // type printable 'a' + Backspace.
                let copied_text = "from-helper";
                write_plain_text_clipboard(copied_text)?;
                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_set_pending_scoped_shell_notify(true);
                        shell.sim_focus_center_terminal(window, cx);
                        cx.notify();
                    })
                    .map_err(|err| format!("focus center update failed: {err}"))?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw center-focused frame failed: {err}"))?;

                send_cmd_v(ns_view)?;
                send_key_down(ns_view, KVK_ANSI_A, "a")?;
                send_key_down(ns_view, KVK_DELETE, "\x7f")?;
                // Flush deferred EntityInputHandler::replace_text_in_range commit via a frame draw.
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw post-type frame 1 failed: {err}"))?;

                let (center_bytes_1, helper_bytes_1) = window_handle
                    .update(cx, |shell, _window, _cx| {
                        (
                            shell.sim_written_input(center_id),
                            shell.sim_written_input(helper_id),
                        )
                    })
                    .map_err(|err| format!("read sim_written_input 1 failed: {err}"))?;
                let expected_1 = format!("{copied_text}a\x7f");
                if center_bytes_1 != expected_1.as_bytes() {
                    return Err(format!(
                        "Scenario 1: expected Center PTY bytes {:?}, got {:?} (Helper PTY got {:?})",
                        expected_1,
                        String::from_utf8_lossy(&center_bytes_1),
                        String::from_utf8_lossy(&helper_bytes_1),
                    ));
                }
                if !helper_bytes_1.is_empty() {
                    return Err(format!(
                        "Scenario 1: expected Helper PTY to remain empty, got {:?}",
                        String::from_utf8_lossy(&helper_bytes_1),
                    ));
                }

                // Scenario 2: Shell root owns focus instead of Center TerminalPane (so platform
                // input_handler is None while focused_terminal_role falls back to Center).
                // Cmd+V, printable 'a', Backspace, and follow-up printable 'b' must ALL reach Center PTY
                // and native focus must self-heal onto Center TerminalPane.
                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_focus_shell_root(window);
                        cx.notify();
                    })
                    .map_err(|err| format!("focus shell root update failed: {err}"))?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw shell-root-focused frame failed: {err}"))?;

                let pasted_2 = "paste2";
                write_plain_text_clipboard(pasted_2)?;
                send_cmd_v(ns_view)?;
                send_key_down(ns_view, KVK_ANSI_A, "a")?;
                send_key_down(ns_view, KVK_DELETE, "\x7f")?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw post-heal frame failed: {err}"))?;
                send_key_down(ns_view, KVK_ANSI_B, "b")?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw post-b frame failed: {err}"))?;

                let (center_bytes_2, center_focused) = window_handle
                    .update(cx, |shell, window, cx| {
                        (
                            shell.sim_written_input(center_id),
                            shell.sim_is_center_pane_focused(window, cx),
                        )
                    })
                    .map_err(|err| format!("read sim_written_input 2 failed: {err}"))?;
                let expected_2 = format!("{expected_1}{pasted_2}a\x7fb");
                if center_bytes_2 != expected_2.as_bytes() {
                    return Err(format!(
                        "Scenario 2: expected Center PTY bytes {:?}, got {:?}",
                        expected_2,
                        String::from_utf8_lossy(&center_bytes_2),
                    ));
                }
                if !center_focused {
                    return Err(
                        "Scenario 2: expected Center TerminalPane focus handle to self-heal"
                            .to_owned(),
                    );
                }

                window_handle
                    .update(cx, |shell, window, cx| {
                        shell.sim_select_tickets_drawer(cx);
                        if shell.sim_is_coupled_browser_driver_active() {
                            return Err(
                                "Scenario 3: PTY session must render Purple utility drawers, not coupled driver"
                                    .to_owned(),
                            );
                        }
                        if shell.sim_is_docked_helper_visible() {
                            return Err(
                                "Scenario 3: Tickets tab on PTY session should not mark docked helper visible"
                                    .to_owned(),
                            );
                        }
                        shell
                            .sim_open_browser_session(
                                owo_mux_core::MuxBuiltInSurface::Kanban,
                                window,
                                cx,
                            )
                            .map_err(|err| format!("sim_open_browser_session failed: {err}"))?;
                        if !shell.sim_is_coupled_browser_driver_active() {
                            return Err(
                                "Scenario 3: Browser session must switch Col 3 to Brass+Brass coupled driver"
                                    .to_owned(),
                            );
                        }
                        if !shell.sim_is_docked_helper_visible() {
                            return Err(
                                "Scenario 3: Coupled Browser Driver must mark right-column pure terminal visible"
                                    .to_owned(),
                            );
                        }
                        shell.sim_focus_docked_helper_pane(window, cx);
                        cx.notify();
                        window.refresh();
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 3 browser switch failed: {err}"))??;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw coupled-driver frame failed: {err}"))?;

                let diag = window_handle
                    .update(cx, |shell, window, cx| {
                        let (cached, handle) = shell.sim_helper_focus_state(window, cx);
                        format!(
                            "coupled={} visible={} cached_focused={} handle_focused={}",
                            shell.sim_is_coupled_browser_driver_active(),
                            shell.sim_is_docked_helper_visible(),
                            cached,
                            handle,
                        )
                    })
                    .map_err(|err| format!("diag update failed: {err}"))?;

                let driver_paste = "driver-cmd";
                write_plain_text_clipboard(driver_paste)?;
                send_cmd_v(ns_view)
                    .map_err(|err| format!("Scenario 3 send_cmd_v failed ({diag}): {err}"))?;
                send_key_down(ns_view, KVK_ANSI_A, "a")?;
                send_key_down(ns_view, KVK_DELETE, "\x7f")?;
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("draw post-driver-type frame failed: {err}"))?;

                let helper_bytes_3 = window_handle
                    .update(cx, |shell, _window, _cx| shell.sim_written_input(helper_id))
                    .map_err(|err| format!("read sim_written_input 3 failed: {err}"))?;
                let expected_3 = format!("{driver_paste}a\x7f");
                if helper_bytes_3 != expected_3.as_bytes() {
                    return Err(format!(
                        "Scenario 3: expected Coupled Driver PTY bytes {:?}, got {:?}",
                        expected_3,
                        String::from_utf8_lossy(&helper_bytes_3),
                    ));
                }

                window_handle
                    .update(cx, |shell, _window, cx| {
                        shell
                            .sim_focus_session(center_id, cx)
                            .map_err(|err| format!("return to PTY session failed: {err}"))?;
                        if shell.sim_is_coupled_browser_driver_active() {
                            return Err(
                                "Scenario 3: returning to PTY session must restore Purple utility drawers"
                                    .to_owned(),
                            );
                        }
                        if shell.sim_is_docked_helper_visible() {
                            return Err(
                                "Scenario 3: returning to PTY session must preserve prior non-Helper drawer tab"
                                    .to_owned(),
                            );
                        }
                        Ok::<_, String>(())
                    })
                    .map_err(|err| format!("scenario 3 return-to-pty failed: {err}"))??;

                Ok(())
            })();

            saved_clipboard.restore_general();
            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            match outcome {
                Ok(()) => {
                    println!("helper_paste_keyboard_focus_headless: ok");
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
