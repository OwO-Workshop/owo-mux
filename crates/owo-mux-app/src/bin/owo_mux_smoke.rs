//! Headless macOS Metal GUI screenshot and pixel-invariant verification runner (`owo-mux-smoke`).
//!
//! Compiled strictly under `required-features = ["sim-harness"]` (`PROG-045`) so visual test
//! harness code never enters the shipped `owo-mux` desktop binary.

use std::process::ExitCode;

use owo_mux_app::smoke_checks::{
    ShotDeltaKind, SmokeCliAction, SmokeCliConfig, parse_smoke_cli_args, smoke_cli_usage_text,
};

/// Standard POSIX CLI usage exit code returned on invalid flags or arguments (`PROG-051`).
const EXIT_CODE_USAGE: u8 = 2;

/// Deterministic command-palette query matching live seeded terminal output in `SimFixture::showcase()`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const COMMAND_PALETTE_LIVE_QUERY: &str = "verification";
/// Deterministic sample artifact title hovered in `12-artifact-hover-preview.png` (`SimFixture::showcase()`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ARTIFACT_HOVER_PREVIEW_TITLE: &str = "Architecture Overview";
/// Maximum milliseconds to wait for the offscreen `1440×900` `WKWebView` snapshot to finish during smoke capture (`PROG-051`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ARTIFACT_PREVIEW_WAIT_TIMEOUT_MS: u64 = 8_000;
/// Polling step in milliseconds while awaiting the offscreen `WKWebView` snapshot completion in `owo-mux-smoke` (`PROG-051`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ARTIFACT_PREVIEW_POLL_STEP_MS: u64 = 25;

/// Ordered identifier for every screenshot captured in one `owo-mux-smoke` verification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmokeShotId {
    DefaultExpanded,
    CondensedSidebar,
    RightDrawerSliver,
    ArtifactsTab,
    TicketsKanban,
    TicketDetail,
    SystemMonitor,
    CommandPalette,
    SessionTracker,
    BuddyPicker,
    AmbientPopover,
    ArtifactHoverPreview,
}

/// Static metadata defining one screenshot in the deterministic smoke verification sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SmokeShotSpec {
    /// State transition identifier applied to `CockpitShell`.
    id: SmokeShotId,
    /// Stable shot name recorded in `manifest.json`.
    name: &'static str,
    /// Output PNG filename written under `--out-dir`.
    file: &'static str,
    /// `None` for the baseline shot (`01`), or the delta invariant class checked against baseline.
    delta_kind: Option<ShotDeltaKind>,
}

/// Canonical 12-shot visual coverage plan spanning layout modes, drawers, modals, popovers, and desktop Artifact hover preview.
const SMOKE_SHOT_PLAN: &[SmokeShotSpec] = &[
    SmokeShotSpec {
        id: SmokeShotId::DefaultExpanded,
        name: "01-default-expanded",
        file: "01-default-expanded.png",
        delta_kind: None,
    },
    SmokeShotSpec {
        id: SmokeShotId::CondensedSidebar,
        name: "02-condensed-sidebar",
        file: "02-condensed-sidebar.png",
        delta_kind: Some(ShotDeltaKind::CondensedSidebar),
    },
    SmokeShotSpec {
        id: SmokeShotId::RightDrawerSliver,
        name: "03-right-drawer-sliver",
        file: "03-right-drawer-sliver.png",
        delta_kind: Some(ShotDeltaKind::RightDrawerSliver),
    },
    SmokeShotSpec {
        id: SmokeShotId::ArtifactsTab,
        name: "04-artifacts-tab",
        file: "04-artifacts-tab.png",
        delta_kind: Some(ShotDeltaKind::ArtifactsTab),
    },
    SmokeShotSpec {
        id: SmokeShotId::TicketsKanban,
        name: "05-tickets-kanban",
        file: "05-tickets-kanban.png",
        delta_kind: Some(ShotDeltaKind::FullWindowModal),
    },
    SmokeShotSpec {
        id: SmokeShotId::TicketDetail,
        name: "06-ticket-detail",
        file: "06-ticket-detail.png",
        delta_kind: Some(ShotDeltaKind::FullWindowModal),
    },
    SmokeShotSpec {
        id: SmokeShotId::SystemMonitor,
        name: "07-system-monitor",
        file: "07-system-monitor.png",
        delta_kind: Some(ShotDeltaKind::FullWindowModal),
    },
    SmokeShotSpec {
        id: SmokeShotId::CommandPalette,
        name: "08-command-palette",
        file: "08-command-palette.png",
        delta_kind: Some(ShotDeltaKind::CommandPaletteModal),
    },
    SmokeShotSpec {
        id: SmokeShotId::SessionTracker,
        name: "09-session-tracker",
        file: "09-session-tracker.png",
        delta_kind: Some(ShotDeltaKind::FullWindowModal),
    },
    SmokeShotSpec {
        id: SmokeShotId::BuddyPicker,
        name: "10-buddy-picker",
        file: "10-buddy-picker.png",
        delta_kind: Some(ShotDeltaKind::BuddyPickerPopover),
    },
    SmokeShotSpec {
        id: SmokeShotId::AmbientPopover,
        name: "11-ambient-popover",
        file: "11-ambient-popover.png",
        delta_kind: Some(ShotDeltaKind::AmbientStylePopover),
    },
    SmokeShotSpec {
        id: SmokeShotId::ArtifactHoverPreview,
        name: "12-artifact-hover-preview",
        file: "12-artifact-hover-preview.png",
        delta_kind: Some(ShotDeltaKind::ArtifactHoverPreview),
    },
];

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    match parse_smoke_cli_args(raw_args) {
        Ok(SmokeCliAction::Help) => {
            println!("{}", smoke_cli_usage_text());
            ExitCode::SUCCESS
        }
        Ok(SmokeCliAction::Run(config)) => run_smoke_suite(config),
        Err(err) => {
            eprintln!("error: {err}\n\n{}", smoke_cli_usage_text());
            ExitCode::from(EXIT_CODE_USAGE)
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn run_smoke_suite(_config: SmokeCliConfig) -> ExitCode {
    eprintln!("error: owo-mux-smoke headless Metal capture is only supported on macOS");
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn run_smoke_suite(config: SmokeCliConfig) -> ExitCode {
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gpui::{
        Application, Bounds, Context, Entity, KeyBinding, Render, Window, WindowBounds,
        WindowOptions, div, point, prelude::*, px, size,
    };
    use owo_mux_app::macos_capture::{
        capture_ns_view_png, extract_ns_view_ptr, set_headless_activation_policy,
    };
    use owo_mux_app::smoke_checks::{
        DecodedRgbaImage, SmokeLayoutRegions, SmokeManifest, SmokeShotReport, decode_rgba_png,
        evaluate_baseline_shot_checks, evaluate_delta_shot_checks, infer_backing_scale,
        write_file_atomically,
    };
    use owo_mux_app::{
        CockpitShell, OpenSettings, QuitApp, ResetLayout, SimArtifactPreviewState, SimFixture,
        ToggleCommandPalette, ToggleSystemMonitor, ToggleTicketsKanban,
    };
    use owo_mux_core::{PanelSlot, RightDrawerTab, SidebarMode, UiNavigationTarget};

    /// Thin root view wrapping `Result<Entity<CockpitShell>, String>` so startup errors propagate cleanly without panicking (`RULE-025`).
    struct SmokeWindowRoot {
        shell: Result<Entity<CockpitShell>, String>,
    }

    impl Render for SmokeWindowRoot {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            match &self.shell {
                Ok(shell) => div().size_full().child(shell.clone()),
                Err(_) => div().size_full(),
            }
        }
    }

    /// Applies the deterministic `CockpitShell` state transition for `shot_id`.
    fn apply_shot_transition(
        shell: &mut CockpitShell,
        shot_id: SmokeShotId,
        cx: &mut gpui::Context<CockpitShell>,
    ) -> Result<(), String> {
        match shot_id {
            SmokeShotId::DefaultExpanded => Ok(()),
            SmokeShotId::CondensedSidebar => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::SidebarMode(SidebarMode::Condensed), cx)
                    .map_err(|err| format!("failed to switch to condensed sidebar: {err}"))?;
                Ok(())
            }
            SmokeShotId::RightDrawerSliver => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::SidebarMode(SidebarMode::Expanded), cx)
                    .map_err(|err| format!("failed to restore expanded sidebar: {err}"))?;
                shell
                    .sim_toggle_panel(PanelSlot::Tickets, cx)
                    .map_err(|err| format!("failed to collapse right drawer to sliver: {err}"))?;
                Ok(())
            }
            SmokeShotId::ArtifactsTab => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::RightTab(RightDrawerTab::Artifact), cx)
                    .map_err(|err| format!("failed to open artifacts tab: {err}"))?;
                Ok(())
            }
            SmokeShotId::TicketsKanban => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::RightTab(RightDrawerTab::Tickets), cx)
                    .map_err(|err| format!("failed to restore tickets tab: {err}"))?;
                shell
                    .sim_navigate_ui(UiNavigationTarget::Kanban { open: true }, cx)
                    .map_err(|err| format!("failed to open tickets kanban modal: {err}"))?;
                Ok(())
            }
            SmokeShotId::TicketDetail => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::Kanban { open: false }, cx)
                    .map_err(|err| format!("failed to close tickets kanban modal: {err}"))?;
                let first_ticket_id = shell
                    .sim_ticket_ids()
                    .into_iter()
                    .next()
                    .ok_or_else(|| "SimFixture::showcase() seeded zero tickets".to_string())?;
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::TicketDetail {
                            open: true,
                            ticket_id: Some(first_ticket_id),
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to open ticket detail modal: {err}"))?;
                Ok(())
            }
            SmokeShotId::SystemMonitor => {
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::TicketDetail {
                            open: false,
                            ticket_id: None,
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to close ticket detail modal: {err}"))?;
                shell
                    .sim_navigate_ui(UiNavigationTarget::SystemMonitor { open: true }, cx)
                    .map_err(|err| format!("failed to open system monitor modal: {err}"))?;
                Ok(())
            }
            SmokeShotId::CommandPalette => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::SystemMonitor { open: false }, cx)
                    .map_err(|err| format!("failed to close system monitor modal: {err}"))?;
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::CommandPalette {
                            open: true,
                            query: Some(COMMAND_PALETTE_LIVE_QUERY.into()),
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to open command palette modal: {err}"))?;
                Ok(())
            }
            SmokeShotId::SessionTracker => {
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::CommandPalette {
                            open: false,
                            query: None,
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to close command palette modal: {err}"))?;
                shell
                    .sim_navigate_ui(UiNavigationTarget::SessionTracker { open: true }, cx)
                    .map_err(|err| format!("failed to open session tracker modal: {err}"))?;
                Ok(())
            }
            SmokeShotId::BuddyPicker => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::SessionTracker { open: false }, cx)
                    .map_err(|err| format!("failed to close session tracker modal: {err}"))?;
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::IconPicker {
                            open: true,
                            session_id: None,
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to open buddy character picker: {err}"))?;
                Ok(())
            }
            SmokeShotId::AmbientPopover => {
                shell
                    .sim_navigate_ui(
                        UiNavigationTarget::IconPicker {
                            open: false,
                            session_id: None,
                        },
                        cx,
                    )
                    .map_err(|err| format!("failed to close buddy character picker: {err}"))?;
                shell
                    .sim_navigate_ui(UiNavigationTarget::AmbientPicker { open: true }, cx)
                    .map_err(|err| format!("failed to open ambient style popover: {err}"))?;
                Ok(())
            }
            SmokeShotId::ArtifactHoverPreview => {
                shell
                    .sim_navigate_ui(UiNavigationTarget::AmbientPicker { open: false }, cx)
                    .map_err(|err| format!("failed to close ambient style popover: {err}"))?;
                shell
                    .sim_navigate_ui(UiNavigationTarget::RightTab(RightDrawerTab::Artifact), cx)
                    .map_err(|err| format!("failed to open artifacts tab for preview: {err}"))?;
                shell
                    .sim_activate_artifact_preview(ARTIFACT_HOVER_PREVIEW_TITLE, cx)
                    .map_err(|err| format!("failed to activate artifact hover preview: {err}"))?;
                Ok(())
            }
        }
    }

    if let Err(err) = fs::create_dir_all(&config.out_dir) {
        eprintln!(
            "error: failed to create output directory {}: {err}",
            config.out_dir.display()
        );
        return ExitCode::FAILURE;
    }

    if let Err(err) = set_headless_activation_policy() {
        eprintln!("error: set_headless_activation_policy failed: {err}");
        return ExitCode::FAILURE;
    }

    let fixture = match SimFixture::showcase() {
        Ok(fixture) => fixture,
        Err(err) => {
            eprintln!("error: SimFixture::showcase() failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let temp_artifact_dir: Option<PathBuf> = fixture
        .artifact_files()
        .first()
        .and_then(|(_, path)| path.parent().map(std::path::Path::to_path_buf));
    let temp_artifact_dir_for_app = temp_artifact_dir.clone();

    let exit_code_slot = Rc::new(Cell::new(ExitCode::FAILURE));
    let exit_code_for_app = Rc::clone(&exit_code_slot);

    Application::headless().run(move |cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-k", ToggleCommandPalette, None),
            KeyBinding::new("cmd-m", ToggleTicketsKanban, None),
            KeyBinding::new("cmd-shift-k", ToggleTicketsKanban, None),
            KeyBinding::new("cmd-s", ToggleSystemMonitor, None),
            KeyBinding::new("cmd-shift-0", ResetLayout, None),
        ]);

        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(config.width as f32), px(config.height as f32)),
        };

        let window_result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                show: false,
                focus: false,
                ..Default::default()
            },
            |window, cx| {
                let shell = CockpitShell::new_simulated_entity(fixture.clone(), window, cx)
                    .map_err(|err| format!("CockpitShell::new_simulated_entity failed: {err}"));
                cx.new(|_| SmokeWindowRoot { shell })
            },
        );

        let window_handle = match window_result {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("error: open_window failed: {err}");
                cx.quit();
                return;
            }
        };

        let shell_entity = match window_handle.read_with(cx, |root, _| root.shell.clone()) {
            Ok(Ok(entity)) => entity,
            Ok(Err(err)) => {
                eprintln!("error: {err}");
                let _ = window_handle.update(cx, |_, window, _| window.remove_window());
                cx.quit();
                return;
            }
            Err(err) => {
                eprintln!("error: failed to read smoke root view: {err}");
                let _ = window_handle.update(cx, |_, window, _| window.remove_window());
                cx.quit();
                return;
            }
        };

        let out_dir = config.out_dir.clone();
        let logical_width = config.width;
        let logical_height = config.height;
        let exit_code_for_task = Rc::clone(&exit_code_for_app);
        let temp_artifact_dir_for_cleanup = temp_artifact_dir_for_app.clone();

        cx.spawn(async move |cx| {
            let suite_start = Instant::now();
            let outcome: Result<SmokeManifest, String> = async {
                // Prime initial GPUI layout & terminal cell-size measurement before capturing shot 01.
                shell_entity
                    .update(cx, |_shell, cx| {
                        cx.notify();
                    })
                    .map_err(|err| format!("warmup shell notify failed: {err}"))?;
                let warmup_ns_view = window_handle
                    .update(cx, |_, window, _| {
                        window.refresh();
                        extract_ns_view_ptr(window)
                    })
                    .map_err(|err| format!("warmup update failed: {err}"))?
                    .map_err(|err| format!("warmup extract_ns_view_ptr failed: {err}"))?;
                let _ = capture_ns_view_png(warmup_ns_view)
                    .map_err(|err| format!("warmup Metal frame capture failed: {err}"))?;

                let mut baseline_image: Option<DecodedRgbaImage> = None;
                let mut artifacts_tab_image: Option<DecodedRgbaImage> = None;
                let mut detected_scale: Option<u32> = None;
                let mut layout_regions: Option<SmokeLayoutRegions> = None;
                let mut reports: Vec<SmokeShotReport> = Vec::with_capacity(SMOKE_SHOT_PLAN.len());

                for spec in SMOKE_SHOT_PLAN {
                    let shot_start = Instant::now();
                    shell_entity
                        .update(cx, |shell, cx| apply_shot_transition(shell, spec.id, cx))
                        .map_err(|err| format!("{}: shell update failed: {err}", spec.name))??;

                    if spec.id == SmokeShotId::ArtifactHoverPreview {
                        let deadline =
                            Instant::now() + Duration::from_millis(ARTIFACT_PREVIEW_WAIT_TIMEOUT_MS);
                        loop {
                            let preview_state = shell_entity
                                .read_with(cx, |shell, _| shell.sim_artifact_preview_state())
                                .map_err(|err| {
                                    format!("{}: read preview state failed: {err}", spec.name)
                                })?;
                            match preview_state {
                                SimArtifactPreviewState::Ready => break,
                                SimArtifactPreviewState::Error(msg) => {
                                    return Err(format!(
                                        "{}: artifact hover preview failed: {msg}",
                                        spec.name
                                    ));
                                }
                                SimArtifactPreviewState::Idle => {
                                    return Err(format!(
                                        "{}: artifact hover preview unexpectedly returned to Idle",
                                        spec.name
                                    ));
                                }
                                SimArtifactPreviewState::Loading => {
                                    if Instant::now() >= deadline {
                                        return Err(format!(
                                            "{}: timed out after {ARTIFACT_PREVIEW_WAIT_TIMEOUT_MS} ms waiting for offscreen WKWebView snapshot",
                                            spec.name
                                        ));
                                    }
                                    cx.background_executor()
                                        .timer(Duration::from_millis(ARTIFACT_PREVIEW_POLL_STEP_MS))
                                        .await;
                                }
                            }
                        }
                    }

                    let ns_view = window_handle
                        .update(cx, |_, window, _| {
                            window.refresh();
                            extract_ns_view_ptr(window)
                        })
                        .map_err(|err| format!("{}: refresh update failed: {err}", spec.name))?
                        .map_err(|err| format!("{}: extract_ns_view_ptr failed: {err}", spec.name))?;

                    let captured = capture_ns_view_png(ns_view)
                        .map_err(|err| format!("{}: capture_ns_view_png failed: {err}", spec.name))?;
                    let decoded = decode_rgba_png(&captured.png_bytes)
                        .map_err(|err| format!("{}: decode_rgba_png failed: {err}", spec.name))?;

                    let out_path = out_dir.join(spec.file);
                    write_file_atomically(&out_path, &captured.png_bytes)
                        .map_err(|err| format!("{}: failed to write PNG: {err}", spec.name))?;

                    let checks = match spec.delta_kind {
                        None => {
                            let scale = infer_backing_scale(
                                logical_width,
                                logical_height,
                                decoded.width,
                                decoded.height,
                            )
                            .map_err(|err| format!("{}: {err}", spec.name))?;
                            let regions = SmokeLayoutRegions::compute(
                                logical_width,
                                logical_height,
                                scale,
                                decoded.width,
                                decoded.height,
                            )
                            .map_err(|err| format!("{}: {err}", spec.name))?;
                            let results = evaluate_baseline_shot_checks(
                                &decoded,
                                logical_width,
                                logical_height,
                                scale,
                                &regions,
                            )
                            .map_err(|err| format!("{}: {err}", spec.name))?;
                            detected_scale = Some(scale);
                            layout_regions = Some(regions);
                            baseline_image = Some(decoded);
                            results
                        }
                        Some(delta_kind) => {
                            let comparison_base = match delta_kind {
                                ShotDeltaKind::ArtifactHoverPreview => {
                                    artifacts_tab_image.as_ref().ok_or_else(|| {
                                        format!(
                                            "{}: 04-artifacts-tab image missing before hover preview diff",
                                            spec.name
                                        )
                                    })?
                                }
                                _ => baseline_image.as_ref().ok_or_else(|| {
                                    format!(
                                        "{}: baseline image missing before delta check",
                                        spec.name
                                    )
                                })?,
                            };
                            let scale = detected_scale.ok_or_else(|| {
                                format!("{}: backing_scale missing before delta check", spec.name)
                            })?;
                            let regions = layout_regions.as_ref().ok_or_else(|| {
                                format!("{}: layout_regions missing before delta check", spec.name)
                            })?;
                            let results = evaluate_delta_shot_checks(
                                comparison_base,
                                &decoded,
                                logical_width,
                                logical_height,
                                scale,
                                regions,
                                delta_kind,
                            )
                            .map_err(|err| format!("{}: {err}", spec.name))?;
                            if spec.id == SmokeShotId::ArtifactsTab {
                                artifacts_tab_image = Some(decoded);
                            }
                            results
                        }
                    };

                    let checks_passed = checks.iter().all(|check| check.passed);
                    let elapsed_ms = u64::try_from(shot_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    println!(
                        "owo-mux-smoke: [{}] {} ({}x{}, {} bytes, {} ms)",
                        if checks_passed { "PASS" } else { "FAIL" },
                        spec.file,
                        captured.width,
                        captured.height,
                        captured.png_bytes.len(),
                        elapsed_ms
                    );
                    for check in &checks {
                        if !check.passed {
                            eprintln!(
                                "  FAIL {}.{}: {}",
                                spec.name, check.name, check.detail
                            );
                        }
                    }

                    reports.push(SmokeShotReport {
                        name: spec.name.into(),
                        file: spec.file.into(),
                        png_bytes: captured.png_bytes.len(),
                        pixel_width: captured.width,
                        pixel_height: captured.height,
                        elapsed_ms,
                        checks_passed,
                        checks,
                    });
                }

                let total_elapsed_ms =
                    u64::try_from(suite_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                let all_passed = !reports.is_empty() && reports.iter().all(|r| r.checks_passed);
                let manifest = SmokeManifest {
                    width: logical_width,
                    height: logical_height,
                    backing_scale: detected_scale.unwrap_or(1),
                    total_elapsed_ms,
                    all_passed,
                    shots: reports,
                };
                let manifest_path = out_dir.join("manifest.json");
                write_file_atomically(&manifest_path, manifest.to_pretty_json_string().as_bytes())
                    .map_err(|err| format!("failed to write manifest.json: {err}"))?;
                Ok(manifest)
            }
            .await;

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            if let Some(temp_dir) = temp_artifact_dir_for_cleanup {
                let _ = fs::remove_dir_all(temp_dir);
            }

            match outcome {
                Ok(manifest) if manifest.all_passed => {
                    println!(
                        "owo-mux-smoke: PASS ({} shots, {}x{} @{}x, {} ms) -> {}",
                        manifest.shots.len(),
                        manifest.width,
                        manifest.height,
                        manifest.backing_scale,
                        manifest.total_elapsed_ms,
                        out_dir.join("manifest.json").display()
                    );
                    exit_code_for_task.set(ExitCode::SUCCESS);
                }
                Ok(manifest) => {
                    let failed_count = manifest.shots.iter().filter(|s| !s.checks_passed).count();
                    eprintln!(
                        "owo-mux-smoke: FAIL ({failed_count}/{} shots failed invariants; see {})",
                        manifest.shots.len(),
                        out_dir.join("manifest.json").display()
                    );
                    exit_code_for_task.set(ExitCode::FAILURE);
                }
                Err(err) => {
                    eprintln!("owo-mux-smoke: ERROR: {err}");
                    exit_code_for_task.set(ExitCode::FAILURE);
                }
            }

            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });

    if let Some(temp_dir) = temp_artifact_dir {
        let _ = fs::remove_dir_all(temp_dir);
    }

    exit_code_slot.get()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use owo_mux_app::smoke_checks::{ShotDeltaKind, SmokeCliAction, parse_smoke_cli_args};

    use super::{COMMAND_PALETTE_LIVE_QUERY, SMOKE_SHOT_PLAN, SmokeShotId};

    #[test]
    fn smoke_shot_plan_covers_all_twelve_unique_ui_states_in_order() {
        assert_eq!(SMOKE_SHOT_PLAN.len(), 12);
        assert_eq!(SMOKE_SHOT_PLAN[0].id, SmokeShotId::DefaultExpanded);
        assert_eq!(SMOKE_SHOT_PLAN[0].delta_kind, None);
        assert_eq!(SMOKE_SHOT_PLAN[0].file, "01-default-expanded.png");

        let mut names = HashSet::new();
        let mut files = HashSet::new();
        for (index, spec) in SMOKE_SHOT_PLAN.iter().enumerate() {
            assert!(
                names.insert(spec.name),
                "duplicate smoke shot name: {}",
                spec.name
            );
            assert!(
                files.insert(spec.file),
                "duplicate smoke shot file: {}",
                spec.file
            );
            let expected_prefix = format!("{:02}-", index + 1);
            assert!(
                spec.file.starts_with(&expected_prefix),
                "shot {} file {} must start with {expected_prefix}",
                spec.name,
                spec.file
            );
            assert!(
                spec.file.ends_with(".png"),
                "shot {} file {} must end with .png",
                spec.name,
                spec.file
            );
            if index > 0 {
                assert!(
                    spec.delta_kind.is_some(),
                    "non-baseline shot {} must verify a delta invariant",
                    spec.name
                );
            }
        }

        assert_eq!(
            SMOKE_SHOT_PLAN[1].delta_kind,
            Some(ShotDeltaKind::CondensedSidebar)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[2].delta_kind,
            Some(ShotDeltaKind::RightDrawerSliver)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[3].delta_kind,
            Some(ShotDeltaKind::ArtifactsTab)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[7].delta_kind,
            Some(ShotDeltaKind::CommandPaletteModal)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[9].delta_kind,
            Some(ShotDeltaKind::BuddyPickerPopover)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[10].delta_kind,
            Some(ShotDeltaKind::AmbientStylePopover)
        );
        assert_eq!(
            SMOKE_SHOT_PLAN[11].delta_kind,
            Some(ShotDeltaKind::ArtifactHoverPreview)
        );
        assert!(!COMMAND_PALETTE_LIVE_QUERY.trim().is_empty());
    }

    #[test]
    fn smoke_binary_cli_parser_accepts_expected_flag_combinations() -> Result<(), String> {
        let action = parse_smoke_cli_args([
            "owo-mux-smoke",
            "--out-dir",
            "/workspace/smoke-out",
            "--width",
            "1440",
            "--height",
            "900",
        ])?;
        assert!(matches!(action, SmokeCliAction::Run(_)));
        Ok(())
    }
}
