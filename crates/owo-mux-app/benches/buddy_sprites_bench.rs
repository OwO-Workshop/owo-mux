//! Microbenchmark for Buddy sprite atlas warming, custom 128x128 RGBA sprite builds,
//! and `BuddyStateController::frame_signature` across 10 sessions with and without custom sprites.

mod common;

use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use common::{MIN_SAMPLES, MS_PER_SEC, NS_PER_US, US_PER_SEC, WARMUP_ITERS, percentile_f64};
use owo_mux_app::buddy_sprites::BuddySpriteAtlas;
use owo_mux_app::standard_pack::render_standard_buddy_bgra;
use owo_mux_core::{
    BuddyPose, BuddySpecies, BuddyStateController, CockpitController, CustomSpriteGrid, Host,
    HostId, STANDARD_BUDDY_FRAME_COUNT, SessionStatus, StandardBuddy,
};

/// Custom sprite edge length exercised for worst-case 128x128 RGBA uploads.
const CUSTOM_SPRITE_DIM: u32 = 128;
/// Bytes per RGBA pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Deterministic seed byte used for standalone 128x128 custom sprite synthesis.
const CUSTOM_SPRITE_SEED: u8 = 42;
/// Fully opaque alpha channel value for synthetic custom sprite pixels.
const OPAQUE_ALPHA: u8 = 255;
/// Number of sessions configured in `CockpitController` for `frame_signature` benchmarks.
const SIGNATURE_SESSION_COUNT: usize = 10;
/// Number of repeated full-atlas warm iterations after embedded PNG sheet decoding.
const ATLAS_WARM_ITERS: usize = MIN_SAMPLES;
/// Number of repeated 128x128 custom sprite build iterations.
const CUSTOM_SPRITE_ITERS: usize = MIN_SAMPLES;
/// Number of `frame_signature` iterations without custom sprites.
const SIGNATURE_ITERS_PLAIN: usize = 10_000;
/// Number of `frame_signature` iterations with 10 x 128x128 custom sprites attached.
const SIGNATURE_ITERS_CUSTOM: usize = 2_000;
/// Simulated animation frame step in milliseconds between consecutive `frame_signature` calls.
const SIGNATURE_STEP_MS: u64 = 125;
/// Microseconds per millisecond for per-frame atlas warm reporting.
const US_PER_MS: f64 = 1_000.0;
/// Median percentile rank reported for timing samples.
const P50: usize = 50;
/// 95th percentile rank reported for timing samples.
const P95: usize = 95;

/// Generates a deterministic `width x height` RGBA8 pixel buffer seeded by `seed`.
fn make_custom_rgba(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let pixel_count = (width as usize) * (height as usize);
    let mut rgba = Vec::with_capacity(pixel_count * RGBA_BYTES_PER_PIXEL);
    for idx in 0..pixel_count {
        let r = seed.wrapping_add((idx & 0xFF) as u8);
        let g = seed.wrapping_mul(3).wrapping_add(((idx >> 4) & 0xFF) as u8);
        let b = seed.wrapping_mul(7).wrapping_add(((idx >> 8) & 0xFF) as u8);
        rgba.extend_from_slice(&[r, g, b, OPAQUE_ALPHA]);
    }
    rgba
}

/// Warms all 16 `StandardBuddy::ALL` x 4 `BuddyPose::ALL` on a fresh `BuddySpriteAtlas`.
fn warm_full_atlas() -> Result<(f64, usize), Box<dyn Error>> {
    let mut atlas = BuddySpriteAtlas::new();
    let mut total_frames = 0usize;
    let start = Instant::now();
    for species in BuddySpecies::ALL {
        for pose in BuddyPose::ALL {
            if let Some(frames) = atlas.take_pose_frames_to_warm(species, pose)? {
                total_frames += frames.len();
                black_box(frames);
            }
        }
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * MS_PER_SEC;
    black_box(atlas);
    Ok((elapsed_ms, total_frames))
}

/// Slices and R↔B swizzles all 16 `StandardBuddy::ALL` x 4 `BuddyPose::ALL` x 8 frames from `owo-buddies-sheet.png`.
fn bench_owo_standard_pack() -> Result<(f64, usize), Box<dyn Error>> {
    let mut total_frames = 0usize;
    let start = Instant::now();
    for buddy in StandardBuddy::ALL {
        for pose in BuddyPose::ALL {
            for frame_index in 0..STANDARD_BUDDY_FRAME_COUNT {
                let bgra = render_standard_buddy_bgra(buddy, pose, frame_index)?;
                black_box(bgra);
                total_frames += 1;
            }
        }
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * MS_PER_SEC;
    Ok((elapsed_ms, total_frames))
}

/// Builds a 10-session `CockpitController` spanning local (`local`) and remote (`devbox`) hosts.
fn build_ten_session_controller() -> Result<CockpitController, Box<dyn Error>> {
    let local_id = HostId::new("local");
    let remote_id = HostId::new("devbox");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "Local"));
    controller.register_host(Host::remote_ssh(remote_id.clone(), "Dev Box", "devbox"))?;

    let statuses = [
        SessionStatus::Running,
        SessionStatus::NeedsAttention,
        SessionStatus::Running,
        SessionStatus::Stopped,
        SessionStatus::Error,
    ];

    for idx in 0..SIGNATURE_SESSION_COUNT {
        let host_id = if idx.is_multiple_of(2) {
            &local_id
        } else {
            &remote_id
        };
        let title = format!("Agent Session {}", idx + 1);
        let cwd = Some(format!("/workspace/project-{idx}"));
        let session_id = controller.create_session(host_id, title, cwd)?;
        let status = statuses[idx % statuses.len()];
        controller.set_session_status(session_id, status)?;
    }

    Ok(controller)
}

/// Benchmarks cold and repeated full-atlas warming, custom 128x128 builds, and `frame_signature`.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    println!("=== buddy_sprites_bench (warmup={WARMUP_ITERS}, samples>={MIN_SAMPLES}) ===");

    let pose_count = BuddySpecies::ALL.len() * BuddyPose::ALL.len();
    let (first_cold_ms, frame_count) = warm_full_atlas()?;
    let mut warm_samples_ms = Vec::with_capacity(ATLAS_WARM_ITERS);
    for _ in 0..ATLAS_WARM_ITERS {
        let (elapsed_ms, _) = warm_full_atlas()?;
        warm_samples_ms.push(elapsed_ms);
    }
    let warm_median_ms = percentile_f64(&warm_samples_ms, P50);
    println!(
        "{:<34} first_cold={:>7.2} ms  median_rebuild={:>7.2} ms  ({pose_count} poses, {frame_count} frames, {:.1} us/frame)",
        "atlas_warm_16x4_owo_standard",
        first_cold_ms,
        warm_median_ms,
        (warm_median_ms * US_PER_MS) / (frame_count.max(1) as f64),
    );
    common::record(
        "buddy_sprites_bench/atlas_warm_rebuild",
        "ms",
        &warm_samples_ms,
    )?;

    let mut standard_samples_ms = Vec::with_capacity(ATLAS_WARM_ITERS);
    let mut standard_frame_count = 0usize;
    for iter in 0..(WARMUP_ITERS + ATLAS_WARM_ITERS) {
        let (elapsed_ms, frames) = bench_owo_standard_pack()?;
        standard_frame_count = frames;
        if iter >= WARMUP_ITERS {
            standard_samples_ms.push(elapsed_ms);
        }
    }
    let standard_median_ms = percentile_f64(&standard_samples_ms, P50);
    println!(
        "{:<34} median_all={:>7.2} ms  ({standard_frame_count} frames, {:.1} us/frame)",
        "owo_standard_pack_16x4x8",
        standard_median_ms,
        (standard_median_ms * US_PER_MS) / (standard_frame_count.max(1) as f64),
    );
    common::record(
        "buddy_sprites_bench/owo_standard_pack",
        "ms",
        &standard_samples_ms,
    )?;

    let custom_rgba = make_custom_rgba(CUSTOM_SPRITE_DIM, CUSTOM_SPRITE_DIM, CUSTOM_SPRITE_SEED);
    let mut custom_grid_us = Vec::with_capacity(CUSTOM_SPRITE_ITERS);
    let mut custom_image_us = Vec::with_capacity(CUSTOM_SPRITE_ITERS);
    for iter in 0..(WARMUP_ITERS + CUSTOM_SPRITE_ITERS) {
        let rgba_clone = custom_rgba.clone();
        let grid_start = Instant::now();
        let grid = CustomSpriteGrid::new(CUSTOM_SPRITE_DIM, CUSTOM_SPRITE_DIM, rgba_clone)?;
        let grid_us = grid_start.elapsed().as_secs_f64() * US_PER_SEC;

        let mut atlas = BuddySpriteAtlas::new();
        let img_start = Instant::now();
        let image = atlas.custom_image(&grid)?;
        let image_us = img_start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(image);
        if iter >= WARMUP_ITERS {
            custom_grid_us.push(grid_us);
            custom_image_us.push(image_us);
        }
    }
    println!(
        "{:<34} grid_p50={:>7.1} us  image_p50={:>7.1} us  image_p95={:>7.1} us",
        "custom_128x128_sprite_build",
        percentile_f64(&custom_grid_us, P50),
        percentile_f64(&custom_image_us, P50),
        percentile_f64(&custom_image_us, P95),
    );
    common::record("buddy_sprites_bench/custom_128_grid", "us", &custom_grid_us)?;
    common::record(
        "buddy_sprites_bench/custom_128_image",
        "us",
        &custom_image_us,
    )?;

    let controller = build_ten_session_controller()?;
    let plain_buddies = BuddyStateController::new();
    let mut plain_samples_us = Vec::with_capacity(SIGNATURE_ITERS_PLAIN);
    let mut acc = 0u64;
    for iter in 0..(WARMUP_ITERS + SIGNATURE_ITERS_PLAIN) {
        // Clamp synthetic monotonic clock if iteration count ever approaches u64::MAX.
        let now_ms = (iter as u64).saturating_mul(SIGNATURE_STEP_MS);
        let start = Instant::now();
        let sig = plain_buddies.frame_signature(black_box(&controller), now_ms);
        let elapsed_us = start.elapsed().as_secs_f64() * US_PER_SEC;
        if iter >= WARMUP_ITERS {
            plain_samples_us.push(elapsed_us);
        }
        acc ^= sig;
    }
    black_box(acc);
    let plain_p50 = percentile_f64(&plain_samples_us, P50);
    println!(
        "{:<34} p50={:>7.2} us  p95={:>7.2} us  ({:.1} ns/session, iters={SIGNATURE_ITERS_PLAIN})",
        "frame_signature_10x_builtin",
        plain_p50,
        percentile_f64(&plain_samples_us, P95),
        (plain_p50 * NS_PER_US) / (SIGNATURE_SESSION_COUNT as f64),
    );
    common::record(
        "buddy_sprites_bench/frame_signature_builtin",
        "us",
        &plain_samples_us,
    )?;

    let mut custom_buddies = BuddyStateController::new();
    for (idx, session) in controller.sessions().iter().enumerate() {
        let seed = u8::try_from(idx).unwrap_or(0).wrapping_add(1);
        let rgba = make_custom_rgba(CUSTOM_SPRITE_DIM, CUSTOM_SPRITE_DIM, seed);
        custom_buddies.set_custom_sprite(session.id, CUSTOM_SPRITE_DIM, CUSTOM_SPRITE_DIM, rgba)?;
    }
    let mut custom_sig_samples_us = Vec::with_capacity(SIGNATURE_ITERS_CUSTOM);
    let mut custom_acc = 0u64;
    for iter in 0..(WARMUP_ITERS + SIGNATURE_ITERS_CUSTOM) {
        // Clamp synthetic monotonic clock if iteration count ever approaches u64::MAX.
        let now_ms = (iter as u64).saturating_mul(SIGNATURE_STEP_MS);
        let start = Instant::now();
        let sig = custom_buddies.frame_signature(black_box(&controller), now_ms);
        let elapsed_us = start.elapsed().as_secs_f64() * US_PER_SEC;
        if iter >= WARMUP_ITERS {
            custom_sig_samples_us.push(elapsed_us);
        }
        custom_acc ^= sig;
    }
    black_box(custom_acc);
    let custom_p50 = percentile_f64(&custom_sig_samples_us, P50);
    println!(
        "{:<34} p50={:>7.2} us  p95={:>7.2} us  ({:.1} ns/session, iters={SIGNATURE_ITERS_CUSTOM})",
        "frame_signature_10x_custom_128",
        custom_p50,
        percentile_f64(&custom_sig_samples_us, P95),
        (custom_p50 * NS_PER_US) / (SIGNATURE_SESSION_COUNT as f64),
    );
    common::record(
        "buddy_sprites_bench/frame_signature_custom_128",
        "us",
        &custom_sig_samples_us,
    )?;

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("buddy_sprites_bench failed: {err}");
            ExitCode::FAILURE
        }
    }
}
