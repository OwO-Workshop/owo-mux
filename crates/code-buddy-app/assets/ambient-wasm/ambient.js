const FRAME_WIDTH = 160;
const FRAME_HEIGHT = 18;
const FRAME_INTERVAL_MS = 41;
const PHASE_WRAP_MS = 3_600_000;
const MAX_PRESET_ID = 3;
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

function clampPreset(value) {
  if (!Number.isFinite(value) || value < 0 || value > MAX_PRESET_ID) {
    return 0;
  }
  return value | 0;
}

function isRunning() {
  return wasmExports !== null && !hostPaused && !document.hidden;
}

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

async function boot() {
  wasmExports = await loadWasm();
  drawCurrentPhase();
  syncAnimationLoop();
}

boot().catch((err) => {
  console.error("code-buddy ambient wasm boot failed:", err);
});
