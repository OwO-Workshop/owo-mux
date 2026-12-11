//! Real headless `GPUIWindow` + `CockpitShell` + `NSFilePromiseReceiver` + `WKWebView`
//! macOS drag-and-drop integration test (`#617`).
//!
//! Uses `harness = false` and `sim-harness` so `main()` executes on the AppKit main thread with
//! `NSApplicationActivationPolicyProhibited`, opens a real hidden `GPUIWindow` hosting
//! `CockpitShell::new_simulated_entity`, attaches `TerminalDropObserver` directly to `GPUIView`,
//! and verifies end-to-end delivery into simulated PTY input for:
//! 1. `fileReferenceURL` (`file:///.file/id=...`) resolution
//! 2. `draggingEnded:` hover state cleanup
//! 3. Live `NSFilePromiseProvider` / `NSFilePromiseReceiver` async materialization
//! 4. Mixed local file-URL + `NSFilePromiseProvider` drop
//! 5. Coexistence with real mounted `wry` `WKWebView`s (right-drawer open, center active/blocked,
//!    and center hidden/unblocked).

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("macos_dnd_gpui_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use block2::DynBlock;
    use gpui::{Application, Bounds, WindowBounds, WindowOptions, point, px, size};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send};
    use objc2_app_kit::{
        NSDragOperation, NSFilePromiseProvider, NSFilePromiseProviderDelegate, NSPasteboard,
        NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardTypeFileURL,
        NSPasteboardWriting, NSView,
    };
    use objc2_foundation::{
        NSArray, NSDate, NSError, NSObject, NSObjectProtocol, NSPoint, NSRunLoop, NSString, NSURL,
    };
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };
    use owo_mux_app::macos_window::{
        TerminalDropTarget, sim_notify_pending_file_promises_dragging_ended,
    };
    use owo_mux_app::{CockpitShell, SimFixture};
    use owo_mux_core::{OwOUiSurface, SidebarMode};
    use wry::dpi::{LogicalPosition, LogicalSize};
    use wry::{Rect, WebViewBuilder};

    struct MockDraggingInfoIvars {
        location: Cell<NSPoint>,
        source_mask: Cell<NSDragOperation>,
        pasteboard: Retained<NSPasteboard>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[ivars = MockDraggingInfoIvars]
        struct MockDraggingInfo;

        impl MockDraggingInfo {
            #[unsafe(method(draggingLocation))]
            fn dragging_location(&self) -> NSPoint {
                self.ivars().location.get()
            }

            #[unsafe(method(draggingPasteboard))]
            fn dragging_pasteboard(&self) -> *const NSPasteboard {
                Retained::as_ptr(&self.ivars().pasteboard)
            }

            #[unsafe(method(draggingSourceOperationMask))]
            fn dragging_source_operation_mask(&self) -> NSDragOperation {
                self.ivars().source_mask.get()
            }
        }
    );

    impl MockDraggingInfo {
        fn new(
            location: NSPoint,
            source_mask: NSDragOperation,
            pasteboard: Retained<NSPasteboard>,
        ) -> Retained<Self> {
            let this = Self::alloc().set_ivars(MockDraggingInfoIvars {
                location: Cell::new(location),
                source_mask: Cell::new(source_mask),
                pasteboard,
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    struct TestPromiseDelegateIvars {
        file_name: String,
        payload: Vec<u8>,
        op_queue: Retained<objc2_foundation::NSOperationQueue>,
        file_name_requested: Arc<AtomicBool>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[ivars = TestPromiseDelegateIvars]
        struct TestPromiseDelegate;

        unsafe impl NSObjectProtocol for TestPromiseDelegate {}

        unsafe impl NSFilePromiseProviderDelegate for TestPromiseDelegate {
            #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
            fn file_promise_provider_file_name_for_type(
                &self,
                _provider: &NSFilePromiseProvider,
                _file_type: &NSString,
            ) -> Retained<NSString> {
                self.ivars().file_name_requested.store(true, Ordering::SeqCst);
                NSString::from_str(&self.ivars().file_name)
            }

            #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
            fn file_promise_provider_write_promise_to_url_completion_handler(
                &self,
                _provider: &NSFilePromiseProvider,
                url: &NSURL,
                completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
            ) {
                if let Some(path_ns) = url.path() {
                    let path = PathBuf::from(path_ns.to_string());
                    let _ = std::fs::write(&path, &self.ivars().payload);
                }
                completion_handler.call((ptr::null_mut(),));
            }

            #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
            fn operation_queue_for_file_promise_provider(
                &self,
                _provider: &NSFilePromiseProvider,
            ) -> Retained<objc2_foundation::NSOperationQueue> {
                Retained::clone(&self.ivars().op_queue)
            }
        }
    );

    impl TestPromiseDelegate {
        fn new(
            file_name: &str,
            payload: &[u8],
            file_name_requested: Arc<AtomicBool>,
        ) -> Retained<Self> {
            let this = Self::alloc().set_ivars(TestPromiseDelegateIvars {
                file_name: file_name.to_owned(),
                payload: payload.to_vec(),
                op_queue: objc2_foundation::NSOperationQueue::new(),
                file_name_requested,
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    struct TestPromiseDataProviderIvars {
        file_name: String,
        payload: Vec<u8>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[ivars = TestPromiseDataProviderIvars]
        struct TestPromiseDataProvider;

        unsafe impl NSObjectProtocol for TestPromiseDataProvider {}

        unsafe impl NSPasteboardItemDataProvider for TestPromiseDataProvider {
            #[unsafe(method(pasteboard:item:provideDataForType:))]
            fn pasteboard_item_provide_data_for_type(
                &self,
                pasteboard: Option<&NSPasteboard>,
                item: &NSPasteboardItem,
                pboard_type: &NSString,
            ) {
                let type_str = pboard_type.to_string();
                if type_str == "com.apple.pasteboard.promised-file-url" {
                    let loc_key = NSString::from_str("com.apple.pastelocation");
                    if let Some(loc_str) = pasteboard.and_then(|pb| pb.stringForType(&loc_key))
                        && let Some(dir_url) = NSURL::URLWithString(&loc_str)
                        && let Some(dir_path_ns) = dir_url.path()
                    {
                        let file_path = PathBuf::from(dir_path_ns.to_string())
                            .join(&self.ivars().file_name);
                        let _ = std::fs::write(&file_path, &self.ivars().payload);
                        let file_path_ns = NSString::from_str(&file_path.to_string_lossy());
                        let file_url = NSURL::fileURLWithPath(&file_path_ns);
                        if let Some(abs) = file_url.absoluteString() {
                            let _ = item.setString_forType(&abs, pboard_type);
                        }
                    }
                } else if type_str == "com.apple.pasteboard.promised-file-name" {
                    let name_ns = NSString::from_str(&self.ivars().file_name);
                    let _ = item.setString_forType(&name_ns, pboard_type);
                }
            }
        }
    );

    impl TestPromiseDataProvider {
        fn new(file_name: &str, payload: &[u8]) -> Retained<Self> {
            let this = Self::alloc().set_ivars(TestPromiseDataProviderIvars {
                file_name: file_name.to_owned(),
                payload: payload.to_vec(),
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    fn make_promised_pasteboard_item(
        provider: &TestPromiseDataProvider,
    ) -> Result<Retained<NSPasteboardItem>, String> {
        let item = NSPasteboardItem::new();
        let content_type_key = NSString::from_str("com.apple.pasteboard.promised-file-content-type");
        let content_type_val = NSString::from_str("public.plain-text");
        if !item.setString_forType(&content_type_val, &content_type_key) {
            return Err("failed setting promised-file-content-type".into());
        }
        let url_key = NSString::from_str("com.apple.pasteboard.promised-file-url");
        let name_key = NSString::from_str("com.apple.pasteboard.promised-file-name");
        let types = NSArray::from_retained_slice(&[url_key, name_key]);
        if !item.setDataProvider_forTypes(ProtocolObject::from_ref(provider), &types) {
            return Err("failed attaching NSPasteboardItemDataProvider".into());
        }
        Ok(item)
    }

    fn gpui_top_left_to_window_point(ns_view_ptr: *mut std::ffi::c_void, x: f64, y: f64) -> NSPoint {
        let ns_view = unsafe { &*(ns_view_ptr.cast::<NSView>()) };
        let local_y = if ns_view.isFlipped() {
            y
        } else {
            ns_view.bounds().size.height - y
        };
        let local_pt = NSPoint::new(x, local_y);
        ns_view.convertPoint_toView(local_pt, None)
    }

    fn release_pasteboard(pb: &NSPasteboard) {
        let _: () = unsafe { msg_send![pb, releaseGlobally] };
    }

    fn make_file_url_pasteboard(url_str: &NSString) -> Result<Retained<NSPasteboard>, String> {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let declared = NSArray::from_retained_slice(&[Retained::from(file_url_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        if !pb.setString_forType(url_str, file_url_type) {
            return Err("failed to write file URL onto pasteboard".into());
        }
        Ok(pb)
    }

    fn cleanup_materialized_path_from_pty_chunk(chunk: &str, filename: &str) {
        for token in chunk.split_whitespace() {
            let unquoted = token.trim_matches(|c| c == '\'' || c == '"');
            if unquoted.ends_with(filename) {
                let p = Path::new(unquoted);
                let _ = std::fs::remove_file(p);
                if let Some(parent) = p.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }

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
        fixture.sessions.truncate(1);
        if let Some(first) = fixture.sessions.first_mut() {
            first.folder_id = None;
            first.is_active = true;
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
            let outcome: Result<(), String> = async {
                let (ns_view, active_session_id, bridge) = window_handle
                    .update(cx, |shell, window, _cx| {
                        if !shell.sim_attach_terminal_drop_observer(window) {
                            return Err("sim_attach_terminal_drop_observer returned false".into());
                        }
                        let ids = shell.sim_session_ids();
                        let active_id = *ids
                            .first()
                            .ok_or_else(|| "expected at least one simulated session".to_owned())?;
                        window.refresh();
                        let ns_view = extract_ns_view_ptr(window)
                            .map_err(|err| format!("extract_ns_view_ptr failed: {err}"))?;
                        Ok::<_, String>((ns_view, active_id, shell.sim_terminal_drop_bridge()))
                    })
                    .map_err(|err| format!("initial window update failed: {err}"))??;

                // Initial frame draw populates TerminalDropBridge bounds & acceptance flags.
                capture_ns_view_png(ns_view)
                    .map_err(|err| format!("initial frame draw failed: {err}"))?;

                // Regression (#754): center_bounds must cover the enclosing center-terminal-panel
                // including the 40px center-session-sub-bar (starts ~y=73 in a 1200x800 window),
                // not only the inner TerminalPane canvas below the sub-bar (~y=113).
                let (initial_center_bounds, _) = bridge.drop_bounds();
                let sub_bar_pt = (600.0_f32, 90.0_f32);
                if initial_center_bounds.y > 85.0
                    || bridge.hit_test_target(sub_bar_pt.0, sub_bar_pt.1)
                        != Some(TerminalDropTarget::CenterTerminal)
                {
                    return Err(format!(
                        "Regression #754: expected center_bounds ({initial_center_bounds:?}) to cover the 40px sub-bar at {sub_bar_pt:?}, got {:?}",
                        bridge.hit_test_target(sub_bar_pt.0, sub_bar_pt.1)
                    ));
                }

                let center_gpui_pt = (600.0_f64, 400.0_f64);
                if bridge.hit_test_target(center_gpui_pt.0 as f32, center_gpui_pt.1 as f32)
                    != Some(TerminalDropTarget::CenterTerminal)
                {
                    return Err(format!(
                        "expected CenterTerminal hit at {center_gpui_pt:?}, got {:?} (can_accept={})",
                        bridge.hit_test_target(center_gpui_pt.0 as f32, center_gpui_pt.1 as f32),
                        bridge.can_accept_terminal_drop()
                    ));
                }

                let view_obj: *const AnyObject = ns_view.cast();
                let pt_center = gpui_top_left_to_window_point(ns_view, center_gpui_pt.0, center_gpui_pt.1);

                let send_entered = |info: &MockDraggingInfo| -> NSDragOperation {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    unsafe { msg_send![view_obj, draggingEntered: info_ptr] }
                };
                let send_updated = |info: &MockDraggingInfo| -> NSDragOperation {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    unsafe { msg_send![view_obj, draggingUpdated: info_ptr] }
                };
                let send_prepare = |info: &MockDraggingInfo| -> Bool {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    unsafe { msg_send![view_obj, prepareForDragOperation: info_ptr] }
                };
                let send_perform = |info: &MockDraggingInfo| -> Bool {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    unsafe { msg_send![view_obj, performDragOperation: info_ptr] }
                };
                let send_conclude = |info: &MockDraggingInfo| {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    let _: () = unsafe { msg_send![view_obj, concludeDragOperation: info_ptr] };
                };
                let send_ended = |info: &MockDraggingInfo| {
                    let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
                    let _: () = unsafe { msg_send![view_obj, draggingEnded: info_ptr] };
                };

                let drain_and_read_pty = |cx: &mut gpui::AsyncApp| -> Result<(Option<TerminalDropTarget>, String), String> {
                    window_handle
                        .update(cx, |shell, _window, cx| {
                            shell.sim_drain_native_file_drops(cx);
                            let hover = shell.sim_native_drag_hover_target();
                            let bytes = shell.sim_written_input(active_session_id);
                            let text = String::from_utf8_lossy(&bytes).into_owned();
                            (hover, text)
                        })
                        .map_err(|err| format!("drain_and_read_pty failed: {err}"))
                };

                // Create real local fixture files for fileReferenceURL and mixed drops.
                let pid = std::process::id();
                let fixture_ref_file =
                    std::env::temp_dir().join(format!("owo-gpui-dnd-ref-{pid}.txt"));
                let fixture_mix_file =
                    std::env::temp_dir().join(format!("owo-gpui-dnd-mix-{pid}.txt"));
                std::fs::write(&fixture_ref_file, b"file-reference-url-fixture")
                    .map_err(|e| format!("write ref fixture failed: {e}"))?;
                std::fs::write(&fixture_mix_file, b"mixed-drop-fixture")
                    .map_err(|e| format!("write mix fixture failed: {e}"))?;
                let fixture_ref_canon = std::fs::canonicalize(&fixture_ref_file)
                    .unwrap_or_else(|_| fixture_ref_file.clone());
                let fixture_mix_canon = std::fs::canonicalize(&fixture_mix_file)
                    .unwrap_or_else(|_| fixture_mix_file.clone());

                // -----------------------------------------------------------------------
                // Scenario 1: fileReferenceURL (file:///.file/id=...) -> PTY input
                // -----------------------------------------------------------------------
                {
                    let path_ns = NSString::from_str(&fixture_ref_canon.to_string_lossy());
                    let file_url = NSURL::fileURLWithPath(&path_ns);
                    let ref_url = file_url
                        .fileReferenceURL()
                        .ok_or("NSURL::fileReferenceURL() returned None for existing file")?;
                    let ref_url_str = ref_url
                        .absoluteString()
                        .ok_or("fileReferenceURL must have absoluteString")?;
                    if !ref_url_str.to_string().starts_with("file:///.file/id=") {
                        return Err(format!(
                            "expected fileReferenceURL starting with file:///.file/id=, got {}",
                            ref_url_str
                        ));
                    }

                    let pb = make_file_url_pasteboard(&ref_url_str)?;
                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy {
                        return Err("Scenario 1: draggingEntered must return Copy".into());
                    }
                    if send_updated(&info) != NSDragOperation::Copy {
                        return Err("Scenario 1: draggingUpdated must return Copy".into());
                    }
                    if !send_prepare(&info).as_bool() {
                        return Err("Scenario 1: prepareForDragOperation must return true".into());
                    }
                    if !send_perform(&info).as_bool() {
                        return Err("Scenario 1: performDragOperation must return true".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);

                    let (hover, pty_text) = drain_and_read_pty(cx)?;
                    if hover.is_some() {
                        return Err(format!("Scenario 1: hover should be cleared after drop, got {hover:?}"));
                    }
                    let expected_str = fixture_ref_canon.to_string_lossy();
                    if !pty_text.contains(expected_str.as_ref()) {
                        return Err(format!(
                            "Scenario 1: expected canonical path `{expected_str}` in PTY input, got `{pty_text}`"
                        ));
                    }
                }

                // -----------------------------------------------------------------------
                // Scenario 2: draggingEnded: clears hover highlight without perform
                // -----------------------------------------------------------------------
                {
                    let path_ns = NSString::from_str(&fixture_ref_canon.to_string_lossy());
                    let url_str = NSURL::fileURLWithPath(&path_ns)
                        .absoluteString()
                        .ok_or("file URL must have absoluteString")?;
                    let pb = make_file_url_pasteboard(&url_str)?;
                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));

                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                    {
                        return Err("Scenario 2: hover entry/update failed".into());
                    }
                    let (hover_during, _) = drain_and_read_pty(cx)?;
                    if hover_during != Some(TerminalDropTarget::CenterTerminal) {
                        return Err(format!(
                            "Scenario 2: expected CenterTerminal hover before draggingEnded, got {hover_during:?}"
                        ));
                    }

                    send_ended(&info);
                    release_pasteboard(&pb);

                    let (hover_after, _) = drain_and_read_pty(cx)?;
                    if hover_after.is_some() {
                        return Err(format!(
                            "Scenario 2: draggingEnded: failed to clear hover, got {hover_after:?}"
                        ));
                    }
                }

                // -----------------------------------------------------------------------
                // Scenario 3a: Live NSFilePromiseProvider -> NSFilePromiseReceiver handshake
                // -----------------------------------------------------------------------
                {
                    let file_name_requested = Arc::new(AtomicBool::new(false));
                    let delegate = TestPromiseDelegate::new(
                        &format!("provider-handshake-{pid}.txt"),
                        b"provider-handshake",
                        Arc::clone(&file_name_requested),
                    );
                    let file_type = NSString::from_str("public.plain-text");
                    let provider = NSFilePromiseProvider::initWithFileType_delegate(
                        NSFilePromiseProvider::alloc(),
                        &file_type,
                        ProtocolObject::from_ref(&*delegate),
                    );
                    let pb = NSPasteboard::pasteboardWithUniqueName();
                    let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
                        vec![ProtocolObject::from_retained(provider)];
                    let arr = NSArray::from_retained_slice(&writers);
                    if !pb.writeObjects(&arr) {
                        return Err("Scenario 3a: pb.writeObjects(NSFilePromiseProvider) failed".into());
                    }

                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 3a: NSFilePromiseProvider drag selectors failed".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    if !file_name_requested.load(Ordering::SeqCst) {
                        return Err("Scenario 3a: NSFilePromiseReceiver did not invoke NSFilePromiseProviderDelegate::fileNameForType:".into());
                    }
                    let loc_key = NSString::from_str("com.apple.pastelocation");
                    let paste_loc = pb.stringForType(&loc_key).map(|s| s.to_string());
                    if paste_loc.as_deref().is_none_or(|s| !s.starts_with("file://")) {
                        return Err(format!("Scenario 3a: expected com.apple.pastelocation file:// URL, got {paste_loc:?}"));
                    }
                    // Cancel the headless CoreDrag-less provider receiver so its watchdog doesn't linger,
                    // and remove the empty per-drop dir.
                    sim_notify_pending_file_promises_dragging_ended();
                    if let Some(loc_str) = paste_loc
                        && let Some(dir_url) = NSURL::URLWithString(&NSString::from_str(&loc_str))
                        && let Some(dir_path) = dir_url.path()
                    {
                        let _ = std::fs::remove_dir_all(dir_path.to_string());
                    }
                    release_pasteboard(&pb);
                    drop(delegate);
                    let _ = drain_and_read_pty(cx)?;
                }

                // -----------------------------------------------------------------------
                // Scenario 3b: Live NSFilePromiseReceiver async materialization -> PTY
                // -----------------------------------------------------------------------
                {
                    let (_, pty_before) = drain_and_read_pty(cx)?;
                    let promise_name = format!("promised-note-{pid}.txt");
                    let promise_payload = b"promised-payload-617";
                    let data_provider = TestPromiseDataProvider::new(&promise_name, promise_payload);
                    let promise_item = make_promised_pasteboard_item(&data_provider)?;

                    let pb = NSPasteboard::pasteboardWithUniqueName();
                    let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
                        vec![ProtocolObject::from_retained(promise_item)];
                    let arr = NSArray::from_retained_slice(&writers);
                    if !pb.writeObjects(&arr) {
                        return Err("Scenario 3b: pb.writeObjects(promised item) failed".into());
                    }

                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 3b: NSFilePromiseReceiver drag selectors failed".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    sim_notify_pending_file_promises_dragging_ended();

                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut pty_delta = String::new();
                    while Instant::now() < deadline {
                        let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
                        NSRunLoop::mainRunLoop().runUntilDate(&until);
                        cx.background_executor().timer(Duration::from_millis(10)).await;
                        let (_, pty_now) = drain_and_read_pty(cx)?;
                        if pty_now.len() > pty_before.len() {
                            pty_delta = pty_now[pty_before.len()..].to_owned();
                            if pty_delta.contains(&promise_name) {
                                break;
                            }
                        }
                    }
                    release_pasteboard(&pb);
                    drop(data_provider);

                    if !pty_delta.contains(&promise_name) {
                        return Err(format!(
                            "Scenario 3b: timed out waiting for `{promise_name}` in PTY input; delta=`{pty_delta}`"
                        ));
                    }
                    let materialized_path = pty_delta
                        .split_whitespace()
                        .map(|t| t.trim_matches(|c| c == '\'' || c == '"'))
                        .find(|t| t.ends_with(&promise_name))
                        .map(PathBuf::from)
                        .ok_or_else(|| format!("Scenario 3b: could not parse materialized path from `{pty_delta}`"))?;
                    let written = std::fs::read(&materialized_path)
                        .map_err(|e| format!("Scenario 3b: failed reading materialized promise file `{}`: {e}", materialized_path.display()))?;
                    if written != promise_payload {
                        return Err(format!(
                            "Scenario 3b: materialized promise payload mismatch: expected {:?}, got {:?}",
                            promise_payload, written
                        ));
                    }
                    cleanup_materialized_path_from_pty_chunk(&pty_delta, &promise_name);
                }

                // -----------------------------------------------------------------------
                // Scenario 4: Mixed local file-URL + NSFilePromiseReceiver drop -> PTY
                // -----------------------------------------------------------------------
                {
                    let (_, pty_before) = drain_and_read_pty(cx)?;
                    let mixed_promise_name = format!("mixed-promise-{pid}.txt");
                    let mixed_payload = b"mixed-promise-body-617";
                    let data_provider = TestPromiseDataProvider::new(&mixed_promise_name, mixed_payload);
                    let promise_item = make_promised_pasteboard_item(&data_provider)?;

                    let mix_item = NSPasteboardItem::new();
                    let mix_path_ns = NSString::from_str(&fixture_mix_canon.to_string_lossy());
                    let mix_url_str = NSURL::fileURLWithPath(&mix_path_ns)
                        .absoluteString()
                        .ok_or("Scenario 4: file URL must have absoluteString")?;
                    let file_url_type = unsafe { NSPasteboardTypeFileURL };
                    if !mix_item.setString_forType(&mix_url_str, file_url_type) {
                        return Err("Scenario 4: failed setting file URL on NSPasteboardItem".into());
                    }

                    let pb = NSPasteboard::pasteboardWithUniqueName();
                    let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = vec![
                        ProtocolObject::from_retained(mix_item),
                        ProtocolObject::from_retained(promise_item),
                    ];
                    let arr = NSArray::from_retained_slice(&writers);
                    if !pb.writeObjects(&arr) {
                        return Err("Scenario 4: pb.writeObjects(mixed) failed".into());
                    }

                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 4: mixed drop drag selectors failed".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    sim_notify_pending_file_promises_dragging_ended();

                    let expected_local = fixture_mix_canon.to_string_lossy().into_owned();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut pty_delta = String::new();
                    while Instant::now() < deadline {
                        let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
                        NSRunLoop::mainRunLoop().runUntilDate(&until);
                        cx.background_executor().timer(Duration::from_millis(10)).await;
                        let (_, pty_now) = drain_and_read_pty(cx)?;
                        if pty_now.len() > pty_before.len() {
                            pty_delta = pty_now[pty_before.len()..].to_owned();
                            if pty_delta.contains(&expected_local)
                                && pty_delta.contains(&mixed_promise_name)
                            {
                                break;
                            }
                        }
                    }
                    release_pasteboard(&pb);
                    drop(data_provider);

                    if !pty_delta.contains(&expected_local)
                        || !pty_delta.contains(&mixed_promise_name)
                    {
                        return Err(format!(
                            "Scenario 4: expected both `{expected_local}` and `{mixed_promise_name}` in PTY delta, got `{pty_delta}`"
                        ));
                    }
                    cleanup_materialized_path_from_pty_chunk(&pty_delta, &mixed_promise_name);
                }

                // -----------------------------------------------------------------------
                // Scenario 5: Real mounted wry WKWebView coexistence
                // -----------------------------------------------------------------------
                {
                    let path_ns = NSString::from_str(&fixture_ref_canon.to_string_lossy());
                    let file_url_str = NSURL::fileURLWithPath(&path_ns)
                        .absoluteString()
                        .ok_or("Scenario 5: file URL must have absoluteString")?;

                    // 5a: Right-drawer WKWebView open -> Center Terminal drops still succeed.
                    let right_drawer_webview = window_handle
                        .update(cx, |_shell, window, _cx| {
                            WebViewBuilder::new()
                                .with_bounds(Rect {
                                    position: LogicalPosition::new(920.0_f64, 40.0_f64).into(),
                                    size: LogicalSize::new(260.0_f64, 720.0_f64).into(),
                                })
                                .with_html("<!doctype html><html><body>Right Drawer WebView</body></html>")
                                .build_as_child(window)
                                .map_err(|e| format!("Scenario 5a: mount right-drawer WKWebView failed: {e}"))
                        })
                        .map_err(|e| format!("Scenario 5a update failed: {e}"))??;

                    let (_, pty_before_5a) = drain_and_read_pty(cx)?;
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 5a: Center Terminal drop failed while right-drawer WKWebView was open".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);

                    let (_, pty_after_5a) = drain_and_read_pty(cx)?;
                    if pty_after_5a.len() <= pty_before_5a.len() {
                        return Err("Scenario 5a: expected PTY input delivery while right-drawer WKWebView is open".into());
                    }

                    // 5b: Center WebView active -> Center Terminal drops MUST be blocked.
                    let center_webview = window_handle
                        .update(cx, |shell, window, cx| {
                            shell
                                .sim_open_ui_surface(OwOUiSurface::Mux, cx)
                                .map_err(|e| format!("Scenario 5b: sim_open_ui_surface failed: {e}"))?;
                            let wv = WebViewBuilder::new()
                                .with_bounds(Rect {
                                    position: LogicalPosition::new(240.0_f64, 40.0_f64).into(),
                                    size: LogicalSize::new(660.0_f64, 720.0_f64).into(),
                                })
                                .with_html("<!doctype html><html><body>Center WebView</body></html>")
                                .build_as_child(window)
                                .map_err(|e| format!("Scenario 5b: mount center WKWebView failed: {e}"))?;
                            window.refresh();
                            Ok::<_, String>(wv)
                        })
                        .map_err(|e| format!("Scenario 5b update failed: {e}"))??;

                    capture_ns_view_png(ns_view)
                        .map_err(|err| format!("Scenario 5b frame draw failed: {err}"))?;

                    let (_, pty_before_5b) = drain_and_read_pty(cx)?;
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::None
                        || send_updated(&info) != NSDragOperation::None
                        || send_prepare(&info).as_bool()
                        || send_perform(&info).as_bool()
                    {
                        return Err("Scenario 5b: Center Terminal drop MUST be blocked when Center WebView is active".into());
                    }
                    send_ended(&info);
                    release_pasteboard(&pb);

                    let (_, pty_after_5b) = drain_and_read_pty(cx)?;
                    if pty_after_5b.len() != pty_before_5b.len() {
                        return Err("Scenario 5b: unexpected PTY input written while Center WebView was active".into());
                    }

                    // 5c: Center WebView hidden & closed -> Center Terminal drops work again.
                    center_webview
                        .set_visible(false)
                        .map_err(|e| format!("Scenario 5c: center_webview.set_visible(false) failed: {e}"))?;
                    window_handle
                        .update(cx, |shell, window, cx| {
                            shell.sim_close_center_view(cx);
                            shell
                                .sim_focus_session(active_session_id, cx)
                                .map_err(|e| format!("Scenario 5c: sim_focus_session failed: {e}"))?;
                            window.refresh();
                            Ok::<_, String>(())
                        })
                        .map_err(|e| format!("Scenario 5c update failed: {e}"))??;

                    capture_ns_view_png(ns_view)
                        .map_err(|err| format!("Scenario 5c frame draw failed: {err}"))?;

                    let (_, pty_before_5c) = drain_and_read_pty(cx)?;
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 5c: Center Terminal drop failed after Center WebView was hidden".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);

                    let (_, pty_after_5c) = drain_and_read_pty(cx)?;
                    if pty_after_5c.len() <= pty_before_5c.len() {
                        return Err("Scenario 5c: expected PTY input delivery after Center WebView was hidden".into());
                    }

                    drop(center_webview);
                    drop(right_drawer_webview);
                }

                // -----------------------------------------------------------------------
                // Scenario 6: Helper Terminal drop + horizontal window resize (`#701`)
                // Proves `AnyView::cached` `right_drawer_view` & `terminal_view` re-prepaint
                // fresh window-local drop bounds on window resize so HelperTerminal moves to
                // the new Right Column and no longer overlaps CenterTerminal at the old X.
                // -----------------------------------------------------------------------
                {
                    let helper_session_id = window_handle
                        .update(cx, |shell, window, cx| {
                            let id = shell
                                .sim_open_and_focus_helper(window, cx)
                                .ok_or_else(|| "Scenario 6: sim_open_and_focus_helper returned None".to_owned())?;
                            window.refresh();
                            Ok::<_, String>(id)
                        })
                        .map_err(|e| format!("Scenario 6 open helper failed: {e}"))??;

                    capture_ns_view_png(ns_view)
                        .map_err(|err| format!("Scenario 6 initial helper frame draw failed: {err}"))?;

                    let drain_session_pty =
                        |session_id: owo_mux_core::SessionId,
                         cx: &mut gpui::AsyncApp|
                         -> Result<String, String> {
                            window_handle
                                .update(cx, |shell, _window, cx| {
                                    shell.sim_drain_native_file_drops(cx);
                                    let bytes = shell.sim_written_input(session_id);
                                    String::from_utf8_lossy(&bytes).into_owned()
                                })
                                .map_err(|err| format!("drain_session_pty failed: {err}"))
                        };

                    let path_ns = NSString::from_str(&fixture_ref_canon.to_string_lossy());
                    let file_url_str = NSURL::fileURLWithPath(&path_ns)
                        .absoluteString()
                        .ok_or("Scenario 6: file URL must have absoluteString")?;

                    // 6a: Pre-resize (1200x800): x=1020, y=400 is inside Right Column HelperTerminal.
                    let old_helper_gpui = (1020.0_f64, 400.0_f64);
                    if bridge.hit_test_target(old_helper_gpui.0 as f32, old_helper_gpui.1 as f32)
                        != Some(TerminalDropTarget::HelperTerminal)
                    {
                        return Err(format!(
                            "Scenario 6a: expected HelperTerminal at {old_helper_gpui:?} before resize, got {:?}",
                            bridge.hit_test_target(old_helper_gpui.0 as f32, old_helper_gpui.1 as f32)
                        ));
                    }
                    let helper_before_6a = drain_session_pty(helper_session_id, cx)?;
                    let pt_old_helper =
                        gpui_top_left_to_window_point(ns_view, old_helper_gpui.0, old_helper_gpui.1);
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_old_helper, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 6a: HelperTerminal drop failed before resize".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);
                    let helper_after_6a = drain_session_pty(helper_session_id, cx)?;
                    if helper_after_6a.len() <= helper_before_6a.len() {
                        return Err("Scenario 6a: expected PTY delivery into HelperTerminal before resize".into());
                    }

                    // 6b: Resize window horizontally from 1200x800 -> 1000x800 via NSWindow::setContentSize.
                    // Right drawer width stays fixed; its origin.x shifts left by 200px.
                    let bounds_before = bridge.drop_bounds();
                    {
                        let ns_view_ref = unsafe { &*(ns_view.cast::<NSView>()) };
                        if let Some(ns_win) = ns_view_ref.window() {
                            ns_win.setContentSize(objc2_foundation::NSSize::new(1000.0, 800.0));
                        }
                    }
                    for _ in 0..5 {
                        let until = NSDate::dateWithTimeIntervalSinceNow(0.01);
                        NSRunLoop::currentRunLoop().runUntilDate(&until);
                    }
                    let vp_after_resize = window_handle
                        .update(cx, |_shell, window, _cx| {
                            window.refresh();
                            window.viewport_size()
                        })
                        .map_err(|e| format!("Scenario 6b viewport read failed: {e}"))?;
                    capture_ns_view_png(ns_view)
                        .map_err(|err| format!("Scenario 6b post-resize frame draw failed: {err}"))?;
                    let bounds_after = bridge.drop_bounds();

                    // After shrinking from 1200x800 -> 1000x800, HelperTerminal moves from x≈896..1190
                    // to x≈696..990, so (800, 400) is now HelperTerminal (was CenterTerminal) and
                    // (1020, 400) is now outside the window (None).
                    let new_helper_gpui = (800.0_f64, 400.0_f64);
                    if bridge.hit_test_target(new_helper_gpui.0 as f32, new_helper_gpui.1 as f32)
                        != Some(TerminalDropTarget::HelperTerminal)
                    {
                        return Err(format!(
                            "Scenario 6b: expected HelperTerminal at {new_helper_gpui:?} after resize to 1000x800, got {:?} (vp={vp_after_resize:?}, before={bounds_before:?}, after={bounds_after:?})",
                            bridge.hit_test_target(new_helper_gpui.0 as f32, new_helper_gpui.1 as f32)
                        ));
                    }
                    if bridge.hit_test_target(old_helper_gpui.0 as f32, old_helper_gpui.1 as f32).is_some()
                    {
                        return Err(format!(
                            "Scenario 6b: old helper coord {old_helper_gpui:?} must be None after shrinking to 1000x800, got {:?}",
                            bridge.hit_test_target(old_helper_gpui.0 as f32, old_helper_gpui.1 as f32)
                        ));
                    }

                    // Drop onto new HelperTerminal position -> Helper PTY.
                    let helper_before_6b = drain_session_pty(helper_session_id, cx)?;
                    let pt_new_helper =
                        gpui_top_left_to_window_point(ns_view, new_helper_gpui.0, new_helper_gpui.1);
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_new_helper, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 6b: HelperTerminal drop failed after resize".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);
                    let helper_after_6b = drain_session_pty(helper_session_id, cx)?;
                    if helper_after_6b.len() <= helper_before_6b.len() {
                        return Err("Scenario 6b: expected PTY delivery into HelperTerminal after resize".into());
                    }

                    // Drop onto CenterTerminal inside the resized 1000x800 window -> Center PTY.
                    let center_resized_gpui = (450.0_f64, 400.0_f64);
                    let center_before_6b = drain_session_pty(active_session_id, cx)?;
                    let pt_now_center =
                        gpui_top_left_to_window_point(ns_view, center_resized_gpui.0, center_resized_gpui.1);
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_now_center, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 6b: CenterTerminal drop after resize failed".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);
                    let center_after_6b = drain_session_pty(active_session_id, cx)?;
                    if center_after_6b.len() <= center_before_6b.len() {
                        return Err("Scenario 6b: expected PTY delivery into CenterTerminal after resize".into());
                    }

                    // Verify chrome-entry -> chrome-update (op=0) -> CenterTerminal (op=1) -> HelperTerminal (op=1)
                    // transition sequence matching real macOS screenshot thumbnail drags (`#701`).
                    {
                        let pb = make_file_url_pasteboard(&file_url_str)?;
                        let pt_chrome = gpui_top_left_to_window_point(ns_view, 995.0, 795.0);
                        let info_chrome = MockDraggingInfo::new(pt_chrome, NSDragOperation::Copy, Retained::clone(&pb));
                        if send_entered(&info_chrome) != NSDragOperation::Copy {
                            return Err("Scenario 6b: chrome entry must return Copy so AppKit continues draggingUpdated".into());
                        }
                        if send_updated(&info_chrome) != NSDragOperation::None {
                            return Err("Scenario 6b: chrome update outside terminal/helper must return None".into());
                        }
                        let info_center = MockDraggingInfo::new(pt_now_center, NSDragOperation::Copy, Retained::clone(&pb));
                        if send_updated(&info_center) != NSDragOperation::Copy {
                            return Err("Scenario 6b: draggingUpdated into CenterTerminal must return Copy".into());
                        }
                        let info_helper = MockDraggingInfo::new(pt_new_helper, NSDragOperation::Copy, Retained::clone(&pb));
                        if send_updated(&info_helper) != NSDragOperation::Copy {
                            return Err("Scenario 6b: draggingUpdated into HelperTerminal must return Copy".into());
                        }
                        send_ended(&info_helper);
                        release_pasteboard(&pb);
                    }

                    // 6c: Coupled Browser Driver mode (Tickets tab selected + Center WebView active):
                    // HelperTerminal MUST accept drops into the active coupled driver PTY while CenterTerminal is blocked.
                    let coupled_driver_id = window_handle
                        .update(cx, |shell, window, cx| {
                            shell.sim_select_tickets_drawer(cx);
                            shell
                                .sim_open_ui_surface(OwOUiSurface::Mux, cx)
                                .map_err(|e| format!("Scenario 6c: sim_open_ui_surface failed: {e}"))?;
                            // Regression (#754): switching center stage to a WebView must sync
                            // TerminalDropBridge acceptance immediately BEFORE any frame render.
                            if bridge
                                .hit_test_target(
                                    center_resized_gpui.0 as f32,
                                    center_resized_gpui.1 as f32,
                                )
                                .is_some()
                            {
                                return Err(
                                    "Regression #754: CenterTerminal must be blocked immediately after sim_open_ui_surface before frame render".into(),
                                );
                            }
                            window.refresh();
                            shell
                                .sim_helper_session_id()
                                .ok_or_else(|| "Scenario 6c: expected active coupled driver session id".to_owned())
                        })
                        .map_err(|e| format!("Scenario 6c update failed: {e}"))??;
                    capture_ns_view_png(ns_view)
                        .map_err(|err| format!("Scenario 6c frame draw failed: {err}"))?;

                    if bridge.hit_test_target(new_helper_gpui.0 as f32, new_helper_gpui.1 as f32)
                        != Some(TerminalDropTarget::HelperTerminal)
                    {
                        return Err(format!(
                            "Scenario 6c: expected Coupled Browser Driver HelperTerminal hit at {new_helper_gpui:?}, got {:?}",
                            bridge.hit_test_target(new_helper_gpui.0 as f32, new_helper_gpui.1 as f32)
                        ));
                    }
                    if bridge.hit_test_target(center_resized_gpui.0 as f32, center_resized_gpui.1 as f32).is_some() {
                        return Err("Scenario 6c: CenterTerminal MUST be blocked while Center WebView is active".into());
                    }
                    let helper_before_6c = drain_session_pty(coupled_driver_id, cx)?;
                    let pb = make_file_url_pasteboard(&file_url_str)?;
                    let info = MockDraggingInfo::new(pt_new_helper, NSDragOperation::Copy, Retained::clone(&pb));
                    if send_entered(&info) != NSDragOperation::Copy
                        || send_updated(&info) != NSDragOperation::Copy
                        || !send_prepare(&info).as_bool()
                        || !send_perform(&info).as_bool()
                    {
                        return Err("Scenario 6c: Coupled Browser Driver HelperTerminal drop failed".into());
                    }
                    send_conclude(&info);
                    send_ended(&info);
                    release_pasteboard(&pb);
                    let helper_after_6c = drain_session_pty(coupled_driver_id, cx)?;
                    if helper_after_6c.len() <= helper_before_6c.len() {
                        return Err("Scenario 6c: expected PTY delivery into Coupled Browser Driver HelperTerminal".into());
                    }

                    // 6d: Regression (#754): switching back from Center WebView to Terminal
                    // must re-enable CenterTerminal acceptance immediately BEFORE any frame render.
                    window_handle
                        .update(cx, |shell, _window, cx| {
                            shell.sim_close_center_view(cx);
                            if bridge.hit_test_target(
                                center_resized_gpui.0 as f32,
                                center_resized_gpui.1 as f32,
                            ) != Some(TerminalDropTarget::CenterTerminal)
                            {
                                return Err(format!(
                                    "Regression #754: CenterTerminal must re-enable immediately after sim_close_center_view before frame render, got {:?}",
                                    bridge.hit_test_target(
                                        center_resized_gpui.0 as f32,
                                        center_resized_gpui.1 as f32,
                                    )
                                ));
                            }
                            Ok::<_, String>(())
                        })
                        .map_err(|e| format!("Scenario 6d update failed: {e}"))??;
                }

                let _ = std::fs::remove_file(&fixture_ref_file);
                let _ = std::fs::remove_file(&fixture_mix_file);
                Ok(())
            }
            .await;

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            match outcome {
                Ok(()) => {
                    println!(
                        "macos_dnd_gpui_headless: PASS (GPUIWindow, fileReferenceURL, draggingEnded, NSFilePromiseProvider/Receiver, mixed drop, wry WKWebView coexistence)"
                    );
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
