//! Real macOS main-thread headless offscreen `1440×900` `WKWebView` snapshot integration test.
//!
//! Uses `harness = false` so `main()` executes directly on the macOS AppKit main thread with
//! `NSApplicationActivationPolicyProhibited` (zero popup window, zero Dock icon, zero TCC).

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("artifact_snapshot_headless: skipped on non-macOS target");
}

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::RefCell;
    use std::fs;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRunLoop};
    use owo_mux_app::artifact_server::ArtifactServer;
    use owo_mux_app::artifact_snapshot::{
        CapturedArtifactSnapshot, OffscreenArtifactSnapshotter, SNAPSHOT_TARGET_WIDTH_PX,
    };
    use owo_mux_app::macos_capture::set_headless_activation_policy;
    use owo_mux_core::{ArtifactResolver, CoreError};

    /// Hang guard for one capture; a healthy run finishes in about 1-2 s.
    const CAPTURE_TIMEOUT_MS: u64 = 60_000;
    /// The run-loop pump outlives the snapshotter's own timeout so its error surfaces first.
    const PUMP_TIMEOUT: Duration = Duration::from_millis(CAPTURE_TIMEOUT_MS + 10_000);

    /// Pumps the macOS main `NSRunLoop` until `slot` is populated or `timeout` elapses.
    fn pump_until_ready<T>(slot: &Rc<RefCell<Option<T>>>, timeout: Duration) -> Result<T, String> {
        let deadline = Instant::now() + timeout;
        let run_loop = NSRunLoop::mainRunLoop();
        loop {
            if let Some(value) = slot.borrow_mut().take() {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out after {} ms waiting for WKWebView snapshot callback",
                    timeout.as_millis()
                ));
            }
            let step_until = NSDate::dateWithTimeIntervalSinceNow(0.02);
            // SAFETY: Running the main `NSRunLoop` in `NSDefaultRunLoopMode` for 20 ms on the main thread.
            unsafe {
                let _: bool = objc2::msg_send![
                    &run_loop,
                    runMode: NSDefaultRunLoopMode,
                    beforeDate: &*step_until
                ];
            }
        }
    }

    fn run_test() -> Result<(), String> {
        set_headless_activation_policy()
            .map_err(|err| format!("set_headless_activation_policy failed: {err}"))?;

        let fixture_dir = std::env::temp_dir().join(format!(
            "owo-mux-artifact-snapshot-headless-{}",
            std::process::id()
        ));
        fs::create_dir_all(&fixture_dir)
            .map_err(|err| format!("create fixture dir failed: {err}"))?;

        let outcome = (|| -> Result<(), String> {
            let color_probe_html = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body { width: 1440px; height: 900px; overflow: hidden; }
  .top-band { width: 100%; height: 300px; background: #e12a4c; }
  .mid-grid {
    width: 100%; height: 300px; display: grid; grid-template-columns: repeat(4, 1fr);
    background: #10131a;
  }
  .card { border: 4px solid #18a96e; background: #18a96e; }
  .bottom-band { width: 100%; height: 300px; background: #2b6ef2; }
</style>
</head>
<body>
  <div class="top-band"></div>
  <div class="mid-grid">
    <div class="card"></div>
    <div class="card"></div>
    <div class="card"></div>
    <div class="card"></div>
  </div>
  <div class="bottom-band"></div>
</body>
</html>"#;

            let second_html = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  html, body { margin: 0; width: 1440px; height: 900px; background: #18a96e; }
</style>
</head>
<body></body>
</html>"#;

            let probe_path = fixture_dir.join("probe.html");
            let second_path = fixture_dir.join("second.html");
            fs::write(&probe_path, color_probe_html)
                .map_err(|err| format!("write probe.html failed: {err}"))?;
            fs::write(&second_path, second_html)
                .map_err(|err| format!("write second.html failed: {err}"))?;

            let server = ArtifactServer::start()
                .map_err(|err| format!("ArtifactServer::start failed: {err}"))?;
            let resolved_dir = ArtifactResolver::resolve_user_input(&probe_path.to_string_lossy())
                .map_err(|err| format!("resolve probe.html failed: {err}"))?;
            let probe_url = server
                .mount(resolved_dir)
                .map_err(|err| format!("mount probe.html failed: {err}"))?;

            // The app's 5 s timeout fails a cold WebKit start on a loaded machine; here it only guards a hang.
            let mut snapshotter = OffscreenArtifactSnapshotter::with_timeout_ms(CAPTURE_TIMEOUT_MS);
            if snapshotter
                .capture_url("javascript:alert(1)", |_| {})
                .is_ok()
            {
                return Err("expected javascript: URL to be blocked by policy".into());
            }

            let slot: Rc<RefCell<Option<Result<CapturedArtifactSnapshot, CoreError>>>> =
                Rc::new(RefCell::new(None));
            let slot_clone = Rc::clone(&slot);
            let started = Instant::now();
            snapshotter
                .capture_url(&probe_url, move |res| {
                    *slot_clone.borrow_mut() = Some(res);
                })
                .map_err(|err| format!("capture_url failed: {err}"))?;

            let captured = pump_until_ready(&slot, PUMP_TIMEOUT)?
                .map_err(|err| format!("probe capture returned error: {err}"))?;
            let elapsed_ms = started.elapsed().as_millis();

            let expected_min_width = SNAPSHOT_TARGET_WIDTH_PX as u32;
            if captured.width < expected_min_width || captured.height == 0 {
                return Err(format!(
                    "unexpected snapshot dimensions {}x{} (expected width >= {expected_min_width})",
                    captured.width, captured.height
                ));
            }
            let aspect = (captured.width as f64) / (captured.height as f64);
            if (aspect - 1.6).abs() > 0.02 {
                return Err(format!(
                    "snapshot aspect ratio {aspect:.4} drifted from 16:10 ({}x{})",
                    captured.width, captured.height
                ));
            }

            let bgra = captured
                .image
                .as_bytes(0)
                .ok_or_else(|| "RenderImage missing frame 0 bytes".to_string())?;
            let sample_rgb = |frac_x: f64, frac_y: f64| -> [u8; 3] {
                let x = ((captured.width as f64) * frac_x) as usize;
                let y = ((captured.height as f64) * frac_y) as usize;
                let idx = (y * (captured.width as usize) + x) * 4;
                // GPUI RenderImage stores BGRA8 ([B, G, R, A])!
                [bgra[idx + 2], bgra[idx + 1], bgra[idx]]
            };

            let top_rgb = sample_rgb(0.5, 0.16);
            let mid_rgb = sample_rgb(0.5, 0.50);
            let bottom_rgb = sample_rgb(0.5, 0.84);

            let within_tolerance = |actual: [u8; 3], expected: [u8; 3], tol: u8| -> bool {
                actual[0].abs_diff(expected[0]) <= tol
                    && actual[1].abs_diff(expected[1]) <= tol
                    && actual[2].abs_diff(expected[2]) <= tol
            };

            if !within_tolerance(top_rgb, [0xE1, 0x2A, 0x4C], 6) {
                return Err(format!(
                    "top band RGB {top_rgb:?} != expected crimson [225, 42, 76] (possible R/B swap or Y flip!)"
                ));
            }
            if !within_tolerance(mid_rgb, [0x18, 0xA9, 0x6E], 6) {
                return Err(format!(
                    "middle band RGB {mid_rgb:?} != expected emerald [24, 169, 110]"
                ));
            }
            if !within_tolerance(bottom_rgb, [0x2B, 0x6E, 0xF2], 6) {
                return Err(format!(
                    "bottom band RGB {bottom_rgb:?} != expected blue [43, 110, 242] (possible R/B swap or Y flip!)"
                ));
            }

            println!(
                "artifact_snapshot_headless: probe ok {}x{} in {elapsed_ms} ms (top={top_rgb:?} mid={mid_rgb:?} bottom={bottom_rgb:?})",
                captured.width, captured.height
            );

            // Verify generational superseding: start probe_url then immediately supersede with second.html.
            let resolved_second =
                ArtifactResolver::resolve_user_input(&second_path.to_string_lossy())
                    .map_err(|err| format!("resolve second.html failed: {err}"))?;
            let second_url = server
                .mount(resolved_second)
                .map_err(|err| format!("mount second.html failed: {err}"))?;

            let stale_called = Rc::new(RefCell::new(false));
            let stale_flag = Rc::clone(&stale_called);
            snapshotter
                .capture_url(&probe_url, move |_| {
                    *stale_flag.borrow_mut() = true;
                })
                .map_err(|err| format!("first superseded capture_url failed: {err}"))?;

            let second_slot: Rc<RefCell<Option<Result<CapturedArtifactSnapshot, CoreError>>>> =
                Rc::new(RefCell::new(None));
            let second_slot_clone = Rc::clone(&second_slot);
            snapshotter
                .capture_url(&second_url, move |res| {
                    *second_slot_clone.borrow_mut() = Some(res);
                })
                .map_err(|err| format!("second capture_url failed: {err}"))?;

            let second_captured = pump_until_ready(&second_slot, PUMP_TIMEOUT)?
                .map_err(|err| format!("second capture returned error: {err}"))?;
            if *stale_called.borrow() {
                return Err("superseded snapshot callback fired despite newer capture!".into());
            }
            let bgra2 = second_captured
                .image
                .as_bytes(0)
                .ok_or_else(|| "second RenderImage missing frame 0 bytes".to_string())?;
            let center_idx = ((second_captured.height as usize / 2)
                * (second_captured.width as usize)
                + (second_captured.width as usize / 2))
                * 4;
            let second_rgb = [
                bgra2[center_idx + 2],
                bgra2[center_idx + 1],
                bgra2[center_idx],
            ];
            if !within_tolerance(second_rgb, [0x18, 0xA9, 0x6E], 6) {
                return Err(format!(
                    "superseded winner RGB {second_rgb:?} != expected emerald [24, 169, 110]"
                ));
            }
            println!(
                "artifact_snapshot_headless: superseding ok {}x{} center_rgb={second_rgb:?}",
                second_captured.width, second_captured.height
            );
            Ok(())
        })();

        let _ = fs::remove_dir_all(&fixture_dir);
        outcome
    }

    match run_test() {
        Ok(()) => {
            println!("artifact_snapshot_headless: PASS");
            std::process::exit(0);
        }
        Err(err) => {
            eprintln!("artifact_snapshot_headless: FAIL: {err}");
            std::process::exit(1);
        }
    }
}
