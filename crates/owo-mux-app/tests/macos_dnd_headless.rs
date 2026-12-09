//! Live headless macOS AppKit drag-and-drop integration test (`#603`, `#615`).
//!
//! Uses `harness = false` so `main()` executes on the AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` and an off-screen `NSWindow` + custom
//! `TestHostView : NSView` (matching `GPUIView`) + `NSPasteboard` + mock `NSDraggingInfo`,
//! exercising zero-swizzle `GPUIView` ownership (`TerminalDropObserver::attach_ns_view_ptr`),
//! all 7 `NSDraggingDestination` selectors, and `TerminalDropBridge::drain_events()`.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("macos_dnd_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::Arc;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSBackingStoreType, NSDragOperation, NSPasteboard, NSPasteboardItem,
        NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardWriting, NSView, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSData, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL,
    };
    use owo_mux_app::macos_capture::set_headless_activation_policy;
    use owo_mux_app::macos_window::{
        StageLocalBounds, TerminalDropBridge, TerminalDropObserver, TerminalDropTarget,
    };
    use owo_mux_app::wakeup::wakeup_channel;

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        struct TestHostView;
    );

    impl TestHostView {
        fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(());
            unsafe { msg_send![super(this), initWithFrame: frame] }
        }
    }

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

        fn set_location(&self, location: NSPoint) {
            self.ivars().location.set(location);
        }
    }

    fn make_1x1_png(rgba: [u8; 4]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&rgba)?;
        }
        Ok(out)
    }

    set_headless_activation_policy()?;

    let mtm = MainThreadMarker::new()
        .ok_or("macos_dnd_headless must run on the AppKit main thread")?;

    // Construct a real titled NSWindow (1200x700 content rect) off-screen with a custom
    // TestHostView : NSView matching GPUIView, pre-registering NSWindow like GPUI does.
    let content_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 700.0));
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
    let ns_window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            content_rect,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let test_view = TestHostView::new(mtm, content_rect);
    ns_window.setContentView(Some(&test_view));
    let file_url_type = unsafe { NSPasteboardTypeFileURL };
    let initial_win_types = NSArray::from_retained_slice(&[Retained::from(file_url_type)]);
    ns_window.registerForDraggedTypes(&initial_win_types);
    assert!(
        test_view.registeredDraggedTypes().is_empty(),
        "precondition: TestHostView starts with no dragged types"
    );

    let test_view_ptr: *mut c_void = Retained::as_ptr(&test_view).cast::<c_void>().cast_mut();

    let (wakeup_signal, _wakeup_rx) = wakeup_channel();
    let bridge = Arc::new(TerminalDropBridge::new(wakeup_signal));
    bridge.set_terminal_bounds(StageLocalBounds {
        x: 200.0,
        y: 40.0,
        width: 700.0,
        height: 600.0,
    });
    bridge.set_helper_bounds(StageLocalBounds {
        x: 920.0,
        y: 40.0,
        width: 260.0,
        height: 600.0,
    });
    bridge.set_can_accept_terminal_drop(true);
    bridge.set_can_accept_helper_drop(true);

    let observer = TerminalDropObserver::attach_ns_view_ptr(test_view_ptr, Arc::clone(&bridge))
        .ok_or("TerminalDropObserver::attach_ns_view_ptr must succeed on main thread")?;

    // Zero-swizzle GPUIView ownership: TestHostView owns dragged types directly.
    assert!(
        !test_view.registeredDraggedTypes().is_empty(),
        "attach must registerForDraggedTypes on TestHostView"
    );

    // Create a real local file so filter_ready_file_url_paths sees an existing path.
    let fixture_file =
        std::env::temp_dir().join(format!("owo-dnd-live-fixture-{}.txt", std::process::id()));
    std::fs::write(&fixture_file, b"owo-dnd-live-test")?;
    let fixture_canonical =
        std::fs::canonicalize(&fixture_file).unwrap_or_else(|_| fixture_file.clone());

    let view_obj: *const AnyObject = Retained::as_ptr(&test_view).cast();

    let send_entered = |info: &MockDraggingInfo| -> NSDragOperation {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        unsafe { msg_send![view_obj, draggingEntered: info_ptr] }
    };
    let send_updated = |info: &MockDraggingInfo| -> NSDragOperation {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        unsafe { msg_send![view_obj, draggingUpdated: info_ptr] }
    };
    let send_exited = |info: &MockDraggingInfo| {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        let _: () = unsafe { msg_send![view_obj, draggingExited: info_ptr] };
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

    // Coordinate mapping for 1200x700 non-flipped TestHostView:
    //   window (50, 500)   -> GPUI top-left (50, 200)   [sidebar: out of bounds]
    //   window (400, 500)  -> GPUI top-left (400, 200)  [center terminal]
    //   window (1000, 500) -> GPUI top-left (1000, 200) [helper terminal]
    let pt_sidebar = NSPoint::new(50.0, 500.0);
    let pt_center = NSPoint::new(400.0, 500.0);
    let pt_helper = NSPoint::new(1000.0, 500.0);

    // 1. Local file:// URL drop onto Center Terminal (full 7-selector lifecycle).
    {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let declared = NSArray::from_retained_slice(&[Retained::from(file_url_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        let path_ns = NSString::from_str(&fixture_canonical.to_string_lossy());
        let file_url = NSURL::fileURLWithPath(&path_ns);
        let url_str = file_url
            .absoluteString()
            .ok_or("file URL must have absoluteString")?;
        assert!(pb.setString_forType(&url_str, file_url_type));

        let info = MockDraggingInfo::new(pt_sidebar, NSDragOperation::Copy, Retained::clone(&pb));

        // View entry over sidebar returns Copy so AppKit keeps sending draggingUpdated:,
        // while keeping hover highlight off.
        assert_eq!(send_entered(&info), NSDragOperation::Copy);
        assert_eq!(bridge.drain_events().0, None);

        // Moving over sidebar rejects drop.
        assert_eq!(send_updated(&info), NSDragOperation::None);
        assert_eq!(bridge.drain_events().0, None);

        // Moving into center terminal accepts and highlights CenterTerminal.
        info.set_location(pt_center);
        assert_eq!(send_updated(&info), NSDragOperation::Copy);
        assert_eq!(
            bridge.drain_events().0,
            Some(TerminalDropTarget::CenterTerminal)
        );

        // Exiting clears hover highlight; re-entering restores it.
        send_exited(&info);
        assert_eq!(bridge.drain_events().0, None);
        assert_eq!(send_entered(&info), NSDragOperation::Copy);
        assert_eq!(send_updated(&info), NSDragOperation::Copy);

        // Preparing and performing drop delivers the file path to CenterTerminal.
        assert!(send_prepare(&info).as_bool());
        assert!(send_perform(&info).as_bool());
        send_conclude(&info);
        send_ended(&info);
        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(
            drops,
            vec![(
                TerminalDropTarget::CenterTerminal,
                vec![fixture_canonical.clone()]
            )]
        );

        // Out-of-bounds rejection on prepareForDragOperation: and performDragOperation:.
        info.set_location(pt_sidebar);
        assert_eq!(send_updated(&info), NSDragOperation::None);
        assert!(!send_prepare(&info).as_bool());
        assert!(!send_perform(&info).as_bool());
        let (oob_hover, oob_drops, oob_errors) = bridge.drain_events();
        assert_eq!(oob_hover, None);
        assert!(oob_drops.is_empty());
        assert!(oob_errors.is_empty());

        let _: () = unsafe { msg_send![&*pb, releaseGlobally] };
    }

    // 2. Legacy NSFilenamesPboardType drop onto Helper Terminal.
    {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let legacy_type = NSString::from_str("NSFilenamesPboardType");
        let declared = NSArray::from_retained_slice(&[Retained::clone(&legacy_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        let filename_list = NSArray::from_retained_slice(&[NSString::from_str(
            &fixture_canonical.to_string_lossy(),
        )]);
        let plist_obj: &AnyObject = filename_list.as_ref();
        assert!(unsafe { pb.setPropertyList_forType(plist_obj, &legacy_type) });

        let info = MockDraggingInfo::new(pt_helper, NSDragOperation::Generic, Retained::clone(&pb));
        assert_eq!(send_entered(&info), NSDragOperation::Generic);
        assert_eq!(send_updated(&info), NSDragOperation::Generic);
        assert_eq!(
            bridge.drain_events().0,
            Some(TerminalDropTarget::HelperTerminal)
        );
        assert!(send_prepare(&info).as_bool());
        assert!(send_perform(&info).as_bool());

        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(
            drops,
            vec![(
                TerminalDropTarget::HelperTerminal,
                vec![fixture_canonical.clone()]
            )]
        );

        let _: () = unsafe { msg_send![&*pb, releaseGlobally] };
    }

    // 3. Multi-image raw PNG drop onto Center Terminal (2 NSPasteboardItems -> 2 materialized PNGs).
    {
        let png_a = make_1x1_png([255, 0, 128, 255])?;
        let png_b = make_1x1_png([0, 200, 255, 255])?;
        let png_type = unsafe { NSPasteboardTypePNG };

        let item_a = NSPasteboardItem::new();
        assert!(item_a.setData_forType(&NSData::with_bytes(&png_a), png_type));
        let item_b = NSPasteboardItem::new();
        assert!(item_b.setData_forType(&NSData::with_bytes(&png_b), png_type));

        let pb = NSPasteboard::pasteboardWithUniqueName();
        let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = vec![
            ProtocolObject::from_retained(item_a),
            ProtocolObject::from_retained(item_b),
        ];
        let items_array = NSArray::from_retained_slice(&writers);
        assert!(pb.writeObjects(&items_array));

        let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
        assert_eq!(send_entered(&info), NSDragOperation::Copy);
        assert_eq!(send_updated(&info), NSDragOperation::Copy);
        assert!(send_prepare(&info).as_bool());
        assert!(send_perform(&info).as_bool());

        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].0, TerminalDropTarget::CenterTerminal);
        assert_eq!(drops[0].1.len(), 2, "both raw images must be materialized");

        for materialized in &drops[0].1 {
            let materialized: &PathBuf = materialized;
            assert_eq!(
                materialized.extension().and_then(|s| s.to_str()),
                Some("png")
            );
            let written = std::fs::read(materialized)?;
            assert!(written.starts_with(b"\x89PNG\r\n\x1a\n"));
            let _ = std::fs::remove_file(materialized);
        }

        let _: () = unsafe { msg_send![&*pb, releaseGlobally] };
    }

    drop(observer);
    assert!(
        test_view.registeredDraggedTypes().is_empty(),
        "Drop must unregisterDraggedTypes on TestHostView"
    );
    ns_window.close();
    let _ = std::fs::remove_file(&fixture_file);
    println!(
        "macos_dnd_headless: PASS (zero-swizzle TestHostView, 7 selectors, file-url, legacy-filenames, multi-raw-png, out-of-bounds, drop-unregister)"
    );
    Ok(())
}
