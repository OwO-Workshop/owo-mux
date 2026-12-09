//! Live headless macOS AppKit drag-and-drop integration test (`#603`).
//!
//! Uses `harness = false` so `main()` executes on the AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` and an off-screen `NSWindow` + `NSView` +
//! `NSPasteboard` + mock `NSDraggingInfo`, exercising `TerminalDropObserver::attach_ns_view_ptr`,
//! Objective-C `NSWindow` swizzling (`draggingEntered:`, `draggingUpdated:`,
//! `performDragOperation:`), and `TerminalDropBridge::drain_events()`.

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
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSBackingStoreType, NSDragOperation, NSPasteboard, NSPasteboardTypeFileURL,
        NSPasteboardTypePNG, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSData, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL,
    };
    use owo_mux_app::macos_capture::set_headless_activation_policy;
    use owo_mux_app::macos_window::{
        StageLocalBounds, TerminalDropBridge, TerminalDropObserver, TerminalDropTarget,
    };
    use owo_mux_app::wakeup::wakeup_channel;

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

    set_headless_activation_policy()?;

    let mtm = MainThreadMarker::new()
        .ok_or("macos_dnd_headless must run on the AppKit main thread")?;

    // Construct a real titled NSWindow (1200x700 content rect) off-screen.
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
    let content_view = ns_window
        .contentView()
        .ok_or("NSWindow must have a contentView")?;
    let content_view_ptr: *mut c_void = Retained::as_ptr(&content_view).cast::<c_void>().cast_mut();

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

    let observer = TerminalDropObserver::attach_ns_view_ptr(content_view_ptr, Arc::clone(&bridge))
        .ok_or("TerminalDropObserver::attach_ns_view_ptr must succeed on main thread")?;

    // Create a real local file so filter_ready_file_url_paths sees an existing path.
    let fixture_file =
        std::env::temp_dir().join(format!("owo-dnd-live-fixture-{}.txt", std::process::id()));
    std::fs::write(&fixture_file, b"owo-dnd-live-test")?;
    let fixture_canonical =
        std::fs::canonicalize(&fixture_file).unwrap_or_else(|_| fixture_file.clone());

    let window_obj: *const AnyObject = Retained::as_ptr(&ns_window).cast();

    let send_entered = |info: &MockDraggingInfo| -> NSDragOperation {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        unsafe { msg_send![window_obj, draggingEntered: info_ptr] }
    };
    let send_updated = |info: &MockDraggingInfo| -> NSDragOperation {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        unsafe { msg_send![window_obj, draggingUpdated: info_ptr] }
    };
    let send_perform = |info: &MockDraggingInfo| -> Bool {
        let info_ptr: *const AnyObject = (info as *const MockDraggingInfo).cast();
        unsafe { msg_send![window_obj, performDragOperation: info_ptr] }
    };

    // Coordinate mapping for 1200x700 non-flipped contentView:
    //   window (50, 500)   -> GPUI top-left (50, 200)   [sidebar: out of bounds]
    //   window (400, 500)  -> GPUI top-left (400, 200)  [center terminal]
    //   window (1000, 500) -> GPUI top-left (1000, 200) [helper terminal]
    let pt_sidebar = NSPoint::new(50.0, 500.0);
    let pt_center = NSPoint::new(400.0, 500.0);
    let pt_helper = NSPoint::new(1000.0, 500.0);

    // 1. Local file:// URL drop onto Center Terminal.
    {
        let pb = NSPasteboard::pasteboardWithUniqueName();
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let declared = NSArray::from_retained_slice(&[Retained::from(file_url_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        let path_ns = NSString::from_str(&fixture_canonical.to_string_lossy());
        let file_url = NSURL::fileURLWithPath(&path_ns);
        let url_str = file_url
            .absoluteString()
            .ok_or("file URL must have absoluteString")?;
        assert!(pb.setString_forType(&url_str, file_url_type));

        let info = MockDraggingInfo::new(pt_sidebar, NSDragOperation::Copy, Retained::clone(&pb));

        // Window entry over sidebar returns Copy so AppKit keeps sending draggingUpdated:,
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

        // Performing drop delivers the file path to CenterTerminal.
        assert!(send_perform(&info).as_bool());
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

        // 4. Out-of-bounds rejection on performDragOperation:.
        info.set_location(pt_sidebar);
        assert_eq!(send_updated(&info), NSDragOperation::None);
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

    // 3. Raw PNG image bytes drop onto Center Terminal.
    {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&[255, 0, 128, 255])?;
        }

        let pb = NSPasteboard::pasteboardWithUniqueName();
        let png_type = unsafe { NSPasteboardTypePNG };
        let declared = NSArray::from_retained_slice(&[Retained::from(png_type)]);
        let _ = unsafe { pb.declareTypes_owner(&declared, None) };
        let ns_data = NSData::with_bytes(&png_bytes);
        assert!(pb.setData_forType(Some(&ns_data), png_type));

        let info = MockDraggingInfo::new(pt_center, NSDragOperation::Copy, Retained::clone(&pb));
        assert_eq!(send_entered(&info), NSDragOperation::Copy);
        assert_eq!(send_updated(&info), NSDragOperation::Copy);
        assert!(send_perform(&info).as_bool());

        let (hover, drops, errors) = bridge.drain_events();
        assert_eq!(hover, None);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].0, TerminalDropTarget::CenterTerminal);
        assert_eq!(drops[0].1.len(), 1);

        let materialized: &PathBuf = &drops[0].1[0];
        assert_eq!(
            materialized.extension().and_then(|s| s.to_str()),
            Some("png")
        );
        let written = std::fs::read(materialized)?;
        assert!(written.starts_with(b"\x89PNG\r\n\x1a\n"));
        let _ = std::fs::remove_file(materialized);

        let _: () = unsafe { msg_send![&*pb, releaseGlobally] };
    }

    drop(observer);
    ns_window.close();
    let _ = std::fs::remove_file(&fixture_file);
    println!("macos_dnd_headless: PASS (file-url, legacy-filenames, raw-png, out-of-bounds)");
    Ok(())
}
