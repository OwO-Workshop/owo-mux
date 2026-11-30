---
status: accepted
---

# GPUI panel host, libghostty-vt terminal engine, and docked wry WebView panels

Code Buddy is a native macOS Apple Silicon Rust desktop housing for modular panels (Sidebar, Terminal, Animal Buddies sliver, Tickets, and Artifact/Visualization WebViews). We use **GPUI** (`zed-industries/gpui`, pinned rev) as the Metal GPU panel host, **`libghostty-vt 1.0`** behind a `TerminalBackend` trait (with `alacritty_terminal` as a pure-Rust swap-in) for raw terminal emulation, native GPUI Metal pixel-art sprite sheets for the always-on **Animal Buddies** strip, and lazily-mounted **`wry` (`WKWebView`)** docked leaf panels to render both **Artifacts** (live URLs for Claude Code and local HTML files/folders for Gemini/Antigravity) and custom **Rust → WASM** visualization panels.

## Considered Options

- **Tauri v2 + `xterm.js` (WebGL):** Faster HTML/CSS iteration, but imposes ~150–450+ MB WebKit/WebGL memory overhead on every terminal, ~12–30 ms input latency, and Ink/streaming TUI scroll-yank issues.
- **Direct `libghostty` Metal surface embedding (`ghostty_surface_new`) + `objc2` AppKit:** Unversioned internal Zig API with heavy bespoke AppKit chrome maintenance.
- **All-WebView visualization (including Animal Buddies):** Keeps a WebKit content process resident permanently even when no artifact or WASM panel is open.

## Consequences

- `WKWebView` (`wry`) panels must live in non-overlapping docked leaf slots whose frame bounds sync with GPUI layout (no floating GPUI popovers over WebView bounds).
- Local HTML artifact folders need a lightweight loopback/custom-protocol handler so relative assets and Rust → WASM modules load cleanly inside `WKWebView`.
- Terminal emulation stays behind `TerminalBackend` so we can fall back to pure-Rust `alacritty_terminal` if `libghostty-vt` FFI ever creates friction.
