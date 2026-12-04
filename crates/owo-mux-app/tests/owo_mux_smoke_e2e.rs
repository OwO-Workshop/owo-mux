//! End-to-end subprocess integration tests for the `owo-mux-smoke` headless Metal runner.
//!
//! Spawns `owo-mux-smoke` as a child process so AppKit executes strictly on the child's main
//! thread while verifying CLI validation, PNG outputs, and `manifest.json` 100% pass reporting.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_app::settings_window::{SETTINGS_WINDOW_HEIGHT_PX, SETTINGS_WINDOW_WIDTH_PX};
use owo_mux_app::smoke_checks::decode_rgba_png;
use owo_mux_core::{CoreError, parse_json};

/// Process-wide sequence number keeping temp output directories unique across tests.
static NEXT_E2E_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// RAII temporary output directory removed unconditionally on drop (`RULE-044`).
struct TempSmokeOutDir {
    path: PathBuf,
}

impl TempSmokeOutDir {
    fn create() -> Result<Self, CoreError> {
        let seq = NEXT_E2E_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-smoke-e2e-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).map_err(|err| {
            CoreError::backend(
                "smoke_e2e",
                format!("failed to create temp dir {}: {err}", path.display()),
            )
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSmokeOutDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn smoke_binary_validates_cli_args_and_prints_help() -> Result<(), CoreError> {
    let bin = env!("CARGO_BIN_EXE_owo-mux-smoke");

    let help_output = Command::new(bin).arg("--help").output().map_err(|err| {
        CoreError::backend("smoke_e2e", format!("failed to run --help: {err}"))
    })?;
    assert!(
        help_output.status.success(),
        "--help should exit 0, got {:?}",
        help_output.status
    );
    let help_stdout = String::from_utf8_lossy(&help_output.stdout);
    assert!(help_stdout.contains("--out-dir"));

    let missing_flag_output = Command::new(bin).output().map_err(|err| {
        CoreError::backend("smoke_e2e", format!("failed to run without args: {err}"))
    })?;
    assert_eq!(missing_flag_output.status.code(), Some(2));
    let missing_stderr = String::from_utf8_lossy(&missing_flag_output.stderr);
    assert!(missing_stderr.contains("--out-dir"));

    let bad_width_output = Command::new(bin)
        .args(["--out-dir", "/workspace/unused", "--width", "12"])
        .output()
        .map_err(|err| {
            CoreError::backend("smoke_e2e", format!("failed to run with bad width: {err}"))
        })?;
    assert_eq!(bad_width_output.status.code(), Some(2));
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn smoke_binary_renders_all_fourteen_screenshots_and_passes_all_invariants() -> Result<(), CoreError>
{
    let bin = env!("CARGO_BIN_EXE_owo-mux-smoke");
    let out_dir = TempSmokeOutDir::create()?;

    let output = Command::new(bin)
        .arg("--out-dir")
        .arg(out_dir.path())
        .output()
        .map_err(|err| {
            CoreError::backend("smoke_e2e", format!("failed to spawn owo-mux-smoke: {err}"))
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "owo-mux-smoke failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );

    let manifest_path = out_dir.path().join("manifest.json");
    let manifest_text = fs::read_to_string(&manifest_path).map_err(|err| {
        CoreError::backend(
            "smoke_e2e",
            format!("failed to read {}: {err}", manifest_path.display()),
        )
    })?;
    let manifest = parse_json(&manifest_text).map_err(|err| {
        CoreError::backend("smoke_e2e", format!("manifest.json parse failed: {err}"))
    })?;

    assert_eq!(
        manifest.get("all_passed").and_then(|v| v.as_bool()),
        Some(true),
        "manifest reported failure: {manifest_text}"
    );
    assert_eq!(manifest.get("width").and_then(|v| v.as_u64()), Some(1440));
    assert_eq!(manifest.get("height").and_then(|v| v.as_u64()), Some(900));
    let backing_scale = manifest
        .get("backing_scale")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| CoreError::backend("smoke_e2e", "manifest missing backing_scale"))?;

    let shots = manifest
        .get("shots")
        .and_then(|v| v.as_array())
        .ok_or_else(|| CoreError::backend("smoke_e2e", "manifest missing shots array"))?;
    assert_eq!(shots.len(), 16, "expected 16 shots in manifest");

    let mut saw_terminal_styled = false;
    let mut saw_settings_terminal_tab = false;
    let mut saw_center_stage_owo_ui = false;
    for shot in shots {
        assert_eq!(
            shot.get("checks_passed").and_then(|v| v.as_bool()),
            Some(true),
            "shot check failed: {shot:?}"
        );
        let file = shot
            .get("file")
            .and_then(|v| v.as_str())
            .ok_or_else(|| CoreError::backend("smoke_e2e", "shot missing file field"))?;
        let png_path = out_dir.path().join(file);
        let bytes = fs::read(&png_path).map_err(|err| {
            CoreError::backend(
                "smoke_e2e",
                format!("failed to read captured PNG {}: {err}", png_path.display()),
            )
        })?;
        assert!(!bytes.is_empty(), "captured PNG {file} was empty");
        let decoded = decode_rgba_png(&bytes)?;
        let expected_w = shot
            .get("pixel_width")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let expected_h = shot
            .get("pixel_height")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        assert_eq!(Some(decoded.width), expected_w);
        assert_eq!(Some(decoded.height), expected_h);

        if file == "13-terminal-styled.png" {
            saw_terminal_styled = true;
        }
        if file == "14-settings-terminal-tab.png" {
            saw_settings_terminal_tab = true;
            assert_eq!(
                decoded.width,
                (SETTINGS_WINDOW_WIDTH_PX.round() as u32).saturating_mul(backing_scale)
            );
            assert_eq!(
                decoded.height,
                (SETTINGS_WINDOW_HEIGHT_PX.round() as u32).saturating_mul(backing_scale)
            );
        }
        if file == "16-center-stage-owo-ui.png" {
            saw_center_stage_owo_ui = true;
        }
    }
    assert!(saw_terminal_styled, "missing 13-terminal-styled.png");
    assert!(
        saw_settings_terminal_tab,
        "missing 14-settings-terminal-tab.png"
    );
    assert!(
        saw_center_stage_owo_ui,
        "missing 16-center-stage-owo-ui.png"
    );

    Ok(())
}
