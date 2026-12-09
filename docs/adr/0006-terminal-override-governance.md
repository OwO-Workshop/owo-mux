---
status: accepted
---

# Native-First Rule and terminal/UI override vetting gate

OwO Mux adopts a **Native-First Rule** across its terminal engine (`libghostty-vt`), GPU Panel host (GPUI), and macOS integration layer (AppKit / Metal): upstream behavior is the default, and local wrappers, shadow state, or Objective-C runtime swizzles are exceptions of last resort. Over time, bespoke AppKit/Metal hooks (`macos_capture.rs`, `macos_window.rs`), an `unsafe` block in `ghostty_backend.rs`, and a monolithic `cockpit_shell.rs` have accumulated maintenance cost and divergence from upstream. This ADR establishes a mandatory vetting gate for every future override and hard, non-increasing CI ratchet ceilings to prevent regressions while existing overrides are retired.

## Mandatory Override Vetting Checklist

Every Ticket and PR that touches Ghostty (`libghostty-vt` / `ghostty_backend.rs`), GPUI, or AppKit/Metal **must** answer these four questions in its plan or PR description before implementation or merge:

1. **Native capability:** Does upstream `libghostty-vt`, GPUI, or AppKit already do this natively?
2. **Upstream fix:** Can we configure, upgrade, or fix upstream instead of wrapping it locally?
3. **Shadow state / swizzling:** Does this add a second source of truth or an ObjC swizzle? *(Default decision: **reject**.)*
4. **Live proof:** What unmocked real-world test proves it works against the live hooked layer?

## Hard Ratchet Ceilings

`python3 scripts/check-override-ratchet.py` (backed by `scripts/override-ceiling.json`) enforces four non-increasing ceilings in CI. Whenever a change reduces a count, the ceiling must be ratcheted down in the same PR:

- **ObjC swizzles:** Non-increasing call ceiling (baseline: `4`, restricted to `macos_capture.rs` and `macos_window.rs`); target is removal as upstream GPUI/AppKit APIs replace runtime swizzling.
- **`ghostty_backend.rs` `unsafe` blocks:** Non-increasing ceiling (baseline: `1`; **target: `0`**).
- **`cockpit_shell.rs` LOC:** Non-increasing total and production line ceilings, ratcheting downward toward **`<3,000` root LOC** as responsibilities are extracted into focused modules.
- **Closed `NSWindow` / `NSView` / `CAMetalLayer` file allowlist:** Only explicitly allowlisted files (`macos_capture.rs`, `macos_window.rs`, `panels/center_webview.rs`, `panels/artifact_webview.rs`, `tests/macos_dnd_headless.rs`) may reference AppKit/Metal windowing hooks. Adding any new file to this allowlist requires an accepted ADR.

## Considered Options

- **Advisory review checklist without CI enforcement:** Low friction to adopt, but manual checklists erode quickly under parallel agent and human iteration and fail to stop gradual LOC and hook creep.
- **Immediate hard ban on all AppKit/Metal hooks and `unsafe`:** Clean in theory, but would break existing headless Metal screenshot capture, docked `WKWebView` frame synchronization, and current `libghostty-vt` FFI before native replacements land.

## Consequences

- Every Ticket and PR touching Ghostty, GPUI, or AppKit carries explicit answers to the four vetting questions, making override trade-offs visible at review time.
- CI fails closed on any ceiling or allowlist breach and emits ratchet-down hints when counts drop so technical debt only moves downward.
- New `NSWindow`, `NSView`, or `CAMetalLayer` integration files cannot land silently; they require an accepted ADR justifying why native GPUI or upstream fixes are insufficient.
- `cockpit_shell.rs` cannot grow while Wave-based decomposition brings the root file below `3,000` LOC.
