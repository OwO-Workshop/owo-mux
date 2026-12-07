//! Real macOS main-thread headless Metal GPUI screenshot capture integration test.
//!
//! Uses `harness = false` so `main()` executes directly on the macOS AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` and hidden (`show: false, focus: false`) GPUI windows.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("macos_capture_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        println!("macos_capture_headless: skipped on GitHub Actions VM (no hardware Metal display compositor)");
        return;
    }

    use std::io::Cursor;

    use gpui::{
        Application, Bounds, Context, Render, Window, WindowBounds, WindowOptions, div, prelude::*,
        px, rgb, size,
    };
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };

    struct SolidColorView {
        color_rgb: u32,
    }

    impl Render for SolidColorView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(self.color_rgb))
        }
    }

    const EXPECTED_COLORS: [(u32, [u8; 3]); 4] = [
        (0xE12A4C, [0xE1, 0x2A, 0x4C]),
        (0x18A96E, [0x18, 0xA9, 0x6E]),
        (0x2B6EF2, [0x2B, 0x6E, 0xF2]),
        (0xF5B700, [0xF5, 0xB7, 0x00]),
    ];

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("FAIL: set_headless_activation_policy: {err}");
        std::process::exit(1);
    }

    Application::headless().run(|cx| {
        let bounds = Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: size(px(160.0), px(120.0)),
        };
        let window_handle = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                show: false,
                focus: false,
                ..Default::default()
            },
            |_window, cx| {
                cx.new(|_cx| SolidColorView {
                    color_rgb: EXPECTED_COLORS[0].0,
                })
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
                for (frame_idx, (hex_rgb, expected_rgb)) in EXPECTED_COLORS.iter().enumerate() {
                    let ns_view = window_handle
                        .update(cx, |view, window, cx| {
                            view.color_rgb = *hex_rgb;
                            cx.notify();
                            window.refresh();
                            extract_ns_view_ptr(window)
                        })
                        .map_err(|err| format!("frame {frame_idx}: window update failed: {err}"))?
                        .map_err(|err| {
                            format!("frame {frame_idx}: extract_ns_view_ptr failed: {err}")
                        })?;

                    let captured = capture_ns_view_png(ns_view).map_err(|err| {
                        format!("frame {frame_idx}: capture_ns_view_png failed: {err}")
                    })?;

                    if captured.width == 0 || captured.height == 0 {
                        return Err(format!(
                            "frame {frame_idx}: invalid dimensions {}x{}",
                            captured.width, captured.height
                        ));
                    }

                    let decoder = png::Decoder::new(Cursor::new(&captured.png_bytes));
                    let mut reader = decoder
                        .read_info()
                        .map_err(|err| format!("frame {frame_idx}: png read_info failed: {err}"))?;
                    let buf_size = reader.output_buffer_size().ok_or_else(|| {
                        format!("frame {frame_idx}: png output_buffer_size returned None")
                    })?;
                    let mut decoded = vec![0u8; buf_size];
                    let info = reader.next_frame(&mut decoded).map_err(|err| {
                        format!("frame {frame_idx}: png next_frame failed: {err}")
                    })?;

                    if info.width != captured.width || info.height != captured.height {
                        return Err(format!(
                            "frame {frame_idx}: decoded dimensions {}x{} != captured {}x{}",
                            info.width, info.height, captured.width, captured.height
                        ));
                    }
                    if info.color_type != png::ColorType::Rgba {
                        return Err(format!(
                            "frame {frame_idx}: expected RGBA color type, got {:?}",
                            info.color_type
                        ));
                    }

                    let center_x = (info.width / 2) as usize;
                    let center_y = (info.height / 2) as usize;
                    let pixel_offset = (center_y * info.width as usize + center_x) * 4;
                    let actual_rgba = &decoded[pixel_offset..pixel_offset + 4];
                    let actual_rgb = [actual_rgba[0], actual_rgba[1], actual_rgba[2]];
                    if actual_rgb != *expected_rgb || actual_rgba[3] != 0xFF {
                        return Err(format!(
                            "frame {frame_idx}: center pixel ({center_x},{center_y}) RGBA {actual_rgba:?} != expected [{}, {}, {}, 255]",
                            expected_rgb[0], expected_rgb[1], expected_rgb[2]
                        ));
                    }
                    println!(
                        "macos_capture_headless: frame {frame_idx} ok {}x{} png_bytes={} center_rgba={actual_rgba:?}",
                        info.width,
                        info.height,
                        captured.png_bytes.len()
                    );
                }
                Ok(())
            })();

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });

            match outcome {
                Ok(()) => {
                    println!(
                        "macos_capture_headless: PASS ({} consecutive frames verified, zero drawable starvation)",
                        EXPECTED_COLORS.len()
                    );
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("macos_capture_headless: FAIL: {err}");
                    std::process::exit(1);
                }
            }
        })
        .detach();
    });
}
