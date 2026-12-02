//! Standalone Rust → WASM procedural visualizer for Code Buddy's top-middle ambient sliver.
//!
//! Renders all 4 slow, methodical presets (`0 = Aurora Drift`, `1 = Liquid Plasma`,
//! `2 = Breathing Moiré`, `3 = Lava Flow`) directly into exported WASM linear memory.
//!
//! Rebuild with:
//! ```sh
//! ./scripts/build-ambient-wasm.sh
//! ```

/// Maximum render width in pixels fitting inside 2 WASM linear memory pages.
const MAX_AMBIENT_WIDTH: usize = 256;
/// Maximum render height in pixels fitting inside 2 WASM linear memory pages.
const MAX_AMBIENT_HEIGHT: usize = 64;
/// Number of RGBA bytes per rendered pixel.
const BYTES_PER_PIXEL: usize = 4;
/// Total static RGBA frame buffer capacity in bytes (`256 * 64 * 4`).
const FRAME_BUFFER_BYTES: usize = MAX_AMBIENT_WIDTH * MAX_AMBIENT_HEIGHT * BYTES_PER_PIXEL;
/// Slow phase speed scaling milliseconds into radians (full primary wave cycle takes ~22 seconds).
const AMBIENT_PHASE_SPEED: f32 = 0.000_28;
/// Millisecond wrap period (1 hour) keeping single-precision phase precision steady.
const PHASE_WRAP_MS: u32 = 3_600_000;
/// Horizontal aspect multiplier mapping normalized `[0, 1]` coordinates into wide bar space.
const WIDE_BAR_ASPECT: f32 = 4.5;
/// Single-precision `pi` matching `code-buddy-core::ambient`.
const PI: f32 = core::f32::consts::PI;
/// Single-precision `2 * pi`.
const TAU: f32 = core::f32::consts::TAU;
/// Reciprocal `1 / (2 * pi)` used for branchless angle wrapping.
const INV_TAU: f32 = 1.0 / TAU;
/// Single-precision `pi / 2` for expressing cosine via `fast_sin`.
const HALF_PI: f32 = core::f32::consts::FRAC_PI_2;
/// Linear coefficient `4 / pi` of the parabolic sine approximation.
const SIN_B: f32 = 4.0 / PI;
/// Quadratic coefficient `-4 / pi^2` of the parabolic sine approximation.
const SIN_C: f32 = -4.0 / (PI * PI);
/// Refinement weight smoothing parabolic sine to `< 0.0012` max error.
const SIN_P: f32 = 0.225;
/// Maximum RGB channel scalar for float-to-byte quantization.
const MAX_CHANNEL_F32: f32 = 255.0;
/// Opaque alpha byte written to every rendered pixel.
const OPAQUE_ALPHA: u8 = 255;

/// Static RGBA linear-memory frame buffer read directly by `ambient.js` via `frame_buffer_ptr()`.
static mut FRAME_BUFFER: [u8; FRAME_BUFFER_BYTES] = [0; FRAME_BUFFER_BYTES];

/// Branchless parabolic sine approximation matching `code-buddy-core::ambient::fast_sin` bit-for-bit.
#[inline]
fn fast_sin(x: f32) -> f32 {
    let wrapped_turns = x * INV_TAU;
    let centered_turns = wrapped_turns - (wrapped_turns + 0.5).floor();
    let angle = centered_turns * TAU;
    let rough = SIN_B * angle + SIN_C * angle * angle.abs();
    SIN_P * (rough * rough.abs() - rough) + rough
}

/// Cosine built on `fast_sin` so WASM and native shaders share identical phase rounding.
#[inline]
fn fast_cos(x: f32) -> f32 {
    fast_sin(x + HALF_PI)
}

/// Clamps a normalized color channel into `[0.0, 1.0]` and quantizes it to `0..=255`.
#[inline]
fn channel_to_u8(value: f32) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    (clamped * MAX_CHANNEL_F32) as u8
}

/// Returns the byte offset of the RGBA frame buffer in exported WASM linear memory.
#[unsafe(no_mangle)]
pub extern "C" fn frame_buffer_ptr() -> *const u8 {
    core::ptr::addr_of!(FRAME_BUFFER) as *const u8
}

/// Renders one `width x height` RGBA frame for `preset` (`0..=3`) at `phase_ms` into `FRAME_BUFFER`.
///
/// Returns the byte count written (`width * height * 4`), or `0` when dimensions are out of range.
#[unsafe(no_mangle)]
pub extern "C" fn render_frame(preset: i32, width: i32, height: i32, phase_ms: i32) -> i32 {
    if width <= 0
        || height <= 0
        || width > MAX_AMBIENT_WIDTH as i32
        || height > MAX_AMBIENT_HEIGHT as i32
    {
        return 0;
    }

    let w = width as usize;
    let h = height as usize;
    let t = ((phase_ms as u32) % PHASE_WRAP_MS) as f32 * AMBIENT_PHASE_SPEED;

    let breath = 1.0 + 0.22 * fast_sin(t * 0.55);
    let cx1 = 1.45 + 0.55 * fast_sin(t * 0.31);
    let cy1 = 0.50 + 0.18 * fast_cos(t * 0.27);
    let cx2 = 3.05 + 0.55 * fast_cos(t * 0.29);
    let cy2 = 0.50 + 0.18 * fast_sin(t * 0.23);

    let b0x = 0.90 + 0.75 * fast_sin(t * 0.37);
    let b0y = 0.50 + 0.26 * fast_cos(t * 0.43);
    let b1x = 1.90 + 0.85 * fast_cos(t * 0.31 + 1.1);
    let b1y = 0.50 + 0.28 * fast_sin(t * 0.39 + 0.5);
    let b2x = 2.90 + 0.80 * fast_sin(t * 0.29 + 2.4);
    let b2y = 0.50 + 0.25 * fast_cos(t * 0.35 + 1.8);
    let b3x = 3.70 + 0.65 * fast_cos(t * 0.41 + 3.8);
    let b3y = 0.50 + 0.24 * fast_sin(t * 0.33 + 2.9);

    let mut offset = 0usize;
    let mut y = 0usize;
    while y < h {
        let v = (y as f32 + 0.5) / (h as f32);
        let mut x = 0usize;
        while x < w {
            let u = (x as f32 + 0.5) / (w as f32);
            let ax = u * WIDE_BAR_ASPECT;
            let (r, g, b) = match preset {
                1 => {
                    let p1 = fast_sin(ax * 1.15 + t * 0.65);
                    let p2 = fast_sin(v * 3.2 - t * 0.52 + 0.7 * fast_sin(ax * 0.60 + t * 0.30));
                    let p3 = fast_sin(ax * 0.80 + v * 1.80 + t * 0.42);
                    let dx = ax - 2.25;
                    let dy = v * 2.20 - 1.10;
                    let p4 = fast_sin((dx * dx + dy * dy).sqrt() * 2.40 - t * 0.60);
                    let angle = ((p1 + p2 + p3 + p4) * 0.25) * PI;
                    (
                        0.26 + 0.26 * fast_sin(angle + 0.40),
                        0.28 + 0.26 * fast_sin(angle + 2.35),
                        0.42 + 0.30 * fast_sin(angle + 4.10),
                    )
                }
                2 => {
                    let dx1 = ax - cx1;
                    let dy1 = (v - cy1) * 1.6;
                    let d1 = (dx1 * dx1 + dy1 * dy1).sqrt();
                    let dx2 = ax - cx2;
                    let dy2 = (v - cy2) * 1.6;
                    let d2 = (dx2 * dx2 + dy2 * dy2).sqrt();
                    let r1 = fast_sin(d1 * 11.0 * breath - t * 0.85);
                    let r2 = fast_sin(d2 * 11.0 * breath + t * 0.75);
                    let lat = fast_sin((ax * 3.5 + v * 3.5) * breath + t * 0.40)
                        * fast_sin((ax * 3.5 - v * 3.5) * breath - t * 0.35);
                    let moire = 0.5 + 0.5 * (0.45 * r1 * r2 + 0.35 * ((r1 + r2) * 0.5) + 0.20 * lat);
                    let glow = moire * moire;
                    (
                        0.06 + 0.22 * moire + 0.24 * glow,
                        0.10 + 0.40 * moire + 0.28 * glow,
                        0.18 + 0.46 * moire + 0.26 * glow,
                    )
                }
                3 => {
                    let f0 = 0.13 / ((ax - b0x) * (ax - b0x) + (v - b0y) * (v - b0y) + 0.045);
                    let f1 = 0.15 / ((ax - b1x) * (ax - b1x) + (v - b1y) * (v - b1y) + 0.045);
                    let f2 = 0.14 / ((ax - b2x) * (ax - b2x) + (v - b2y) * (v - b2y) + 0.045);
                    let f3 = 0.12 / ((ax - b3x) * (ax - b3x) + (v - b3y) * (v - b3y) + 0.045);
                    let field = f0 + f1 + f2 + f3;
                    let heat = ((field - 0.55) * 0.58).clamp(0.0, 1.0);
                    let core = ((field - 1.55) * 0.75).clamp(0.0, 1.0);
                    (
                        0.08 + 0.68 * heat + 0.22 * core,
                        0.04 + 0.22 * heat * heat + 0.52 * core,
                        0.12 + 0.28 * heat * (1.0 - 0.65 * core) + 0.14 * core,
                    )
                }
                _ => {
                    let w1 = 0.50
                        + 0.24 * fast_sin(u * 4.8 + t * 0.70)
                        + 0.12 * fast_sin(u * 9.2 - t * 0.45);
                    let w2 = 0.52
                        + 0.22 * fast_sin(u * 3.6 - t * 0.55 + 1.9)
                        + 0.10 * fast_cos(u * 7.5 + t * 0.35);
                    let w3 = 0.48 + 0.20 * fast_cos(u * 5.4 + t * 0.40 + 3.7);
                    let d1 = v - w1;
                    let d2 = v - w2;
                    let d3 = v - w3;
                    let g1 = 1.0 / (1.0 + 28.0 * d1 * d1);
                    let g2 = 1.0 / (1.0 + 24.0 * d2 * d2);
                    let g3 = 1.0 / (1.0 + 32.0 * d3 * d3);
                    let shimmer = 0.5 + 0.5 * fast_sin(u * 3.0 + t * 0.30);
                    (
                        0.04 + 0.10 * g1 + 0.36 * g2 * shimmer + 0.42 * g3 * (1.0 - 0.4 * shimmer),
                        0.06 + 0.58 * g1 + 0.34 * g2 + 0.14 * g3,
                        0.11 + 0.42 * g1 + 0.56 * g2 + 0.48 * g3,
                    )
                }
            };

            // SAFETY: Single-threaded WASM execution; `offset + 3 < FRAME_BUFFER_BYTES` holds because
            // `w <= MAX_AMBIENT_WIDTH` and `h <= MAX_AMBIENT_HEIGHT`.
            unsafe {
                let dst = core::ptr::addr_of_mut!(FRAME_BUFFER) as *mut u8;
                *dst.add(offset) = channel_to_u8(r);
                *dst.add(offset + 1) = channel_to_u8(g);
                *dst.add(offset + 2) = channel_to_u8(b);
                *dst.add(offset + 3) = OPAQUE_ALPHA;
            }
            offset += BYTES_PER_PIXEL;
            x += 1;
        }
        y += 1;
    }

    offset as i32
}
