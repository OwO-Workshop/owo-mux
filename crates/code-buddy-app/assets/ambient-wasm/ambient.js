/** Internal canvas width in pixels matching `code-buddy-core::AMBIENT_FRAME_WIDTH` (160 px). */
const FRAME_WIDTH = 160;
/** Internal canvas height in pixels matching `code-buddy-core::AMBIENT_FRAME_HEIGHT` (18 px). */
const FRAME_HEIGHT = 18;
/** Minimum milliseconds between rendered frames (~24 FPS calm cadence). */
const FRAME_INTERVAL_MS = 41;
/** Millisecond wrap period (1 hour) matching `code-buddy-core::ambient::PHASE_WRAP_MS`. */
const PHASE_WRAP_MS = 3_600_000;
/** Highest valid numeric preset identifier (`0..=3`). */
const MAX_PRESET_ID = 3;
/** Per-tick elapsed-time cap (250 ms) preventing visual jumps after window resume or tab sleep. */
const MAX_FRAME_DELTA_MS = 250;

const canvas = document.getElementById("ambient-stage");
const ctx = canvas.getContext("2d", { alpha: false });
const imageData = ctx.createImageData(FRAME_WIDTH, FRAME_HEIGHT);

const params = new URLSearchParams(window.location.search);
let activePreset = clampPreset(Number.parseInt(params.get("preset") ?? "0", 10));
let hostPaused = params.get("paused") === "1";

const pending = window.__codeBuddyAmbientPending;
if (pending && typeof pending === "object") {
  if (pending.preset !== undefined) {
    activePreset = clampPreset(Number(pending.preset));
  }
  if (pending.paused !== undefined) {
    hostPaused = Boolean(pending.paused);
  }
}

let wasmExports = null;
let cachedFrameView = null;
let cachedMemoryBuffer = null;
let cachedFramePtr = 0;
let cachedFrameLen = 0;
let rafId = null;
let lastFrameWallMs = 0;
let lastTickWallMs = 0;
let phaseMs = 0;

/** Normalizes an untrusted preset ID into `0..=MAX_PRESET_ID`, defaulting invalid values to `0`. */
function clampPreset(value) {
  if (!Number.isFinite(value) || value < 0 || value > MAX_PRESET_ID) {
    return 0;
  }
  return value | 0;
}

/** Returns `true` only when WASM is loaded, the host window is active, and the document is visible. */
function isRunning() {
  return wasmExports !== null && !hostPaused && !document.hidden;
}

/** Fetches and instantiates `./module.wasm` (streaming with `arrayBuffer` fallback); throws on non-OK HTTP. */
async function loadWasm() {
  const response = await fetch("./module.wasm");
  if (!response.ok) {
    throw new Error(`failed to fetch ambient module.wasm: HTTP ${response.status}`);
  }
  if (WebAssembly.instantiateStreaming) {
    try {
      const { instance } = await WebAssembly.instantiateStreaming(response);
      return instance.exports;
    } catch (_) {
      const fallback = await fetch("./module.wasm");
      if (!fallback.ok) {
        throw new Error(`failed to fetch ambient module.wasm fallback: HTTP ${fallback.status}`);
      }
      const bytes = await fallback.arrayBuffer();
      const { instance } = await WebAssembly.instantiate(bytes);
      return instance.exports;
    }
  }
  const bytes = await response.arrayBuffer();
  const { instance } = await WebAssembly.instantiate(bytes);
  return instance.exports;
}

/** Invokes `render_frame` for the current preset/phase and blits WASM linear memory onto `#ambient-stage`. */
function drawCurrentPhase() {
  if (!wasmExports) {
    return;
  }
  const byteCount = wasmExports.render_frame(
    activePreset,
    FRAME_WIDTH,
    FRAME_HEIGHT,
    phaseMs | 0,
  );
  if (byteCount <= 0) {
    return;
  }
  const ptr = wasmExports.frame_buffer_ptr();
  const buffer = wasmExports.memory.buffer;
  if (
    cachedFrameView === null ||
    cachedMemoryBuffer !== buffer ||
    cachedFramePtr !== ptr ||
    cachedFrameLen !== byteCount
  ) {
    cachedMemoryBuffer = buffer;
    cachedFramePtr = ptr;
    cachedFrameLen = byteCount;
    cachedFrameView = new Uint8ClampedArray(buffer, ptr, byteCount);
  }
  imageData.data.set(cachedFrameView);
  ctx.putImageData(imageData, 0, 0);
}

/** Advances wrapped animation phase at most `MAX_FRAME_DELTA_MS` per callback and draws at `FRAME_INTERVAL_MS`. */
function tick(nowMs) {
  rafId = null;
  if (!isRunning()) {
    lastTickWallMs = 0;
    return;
  }
  if (lastTickWallMs > 0) {
    const dt = Math.min(Math.max(nowMs - lastTickWallMs, 0), MAX_FRAME_DELTA_MS);
    phaseMs = (phaseMs + dt) % PHASE_WRAP_MS;
  }
  lastTickWallMs = nowMs;

  if (lastFrameWallMs === 0 || nowMs - lastFrameWallMs >= FRAME_INTERVAL_MS) {
    lastFrameWallMs = nowMs;
    drawCurrentPhase();
  }
  rafId = requestAnimationFrame(tick);
}

/** Starts or cancels the `requestAnimationFrame` loop to match `isRunning()`. */
function syncAnimationLoop() {
  if (isRunning()) {
    if (rafId === null) {
      lastTickWallMs = 0;
      lastFrameWallMs = 0;
      rafId = requestAnimationFrame(tick);
    }
  } else if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
    lastTickWallMs = 0;
  }
}

window.__codeBuddyAmbient = {
  setPreset(id) {
    activePreset = clampPreset(Number(id));
    drawCurrentPhase();
  },
  setPaused(paused) {
    hostPaused = Boolean(paused);
    syncAnimationLoop();
  },
};

document.addEventListener("visibilitychange", syncAnimationLoop);

/** Loads the ambient WASM module, draws the initial frame, and enters the animation loop if active. */
async function boot() {
  wasmExports = await loadWasm();
  drawCurrentPhase();
  syncAnimationLoop();
}

boot().catch((err) => {
  console.error("code-buddy ambient wasm boot failed:", err);
});
