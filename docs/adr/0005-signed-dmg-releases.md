---
status: accepted
---

# Signed and Apple-notarized `.dmg` releases on `macos-15` GitHub Actions with ad-hoc local fallback

OwO Mux ships tagged releases (`v*`) as Developer ID Application signed, Apple-notarized, and stapled Apple Silicon `.dmg` installers (`OwO-Mux-<version>-arm64.dmg` plus `SHA256SUMS.txt` and offline `.sigstore.json` bundles) built on GitHub Actions `macos-15` runners, while keeping an ad-hoc signed fallback in `scripts/package-dmg.sh` for fast local development builds.

This contrasts cleanly with `3-key-claude` ADR-0002 (`0002-ad-hoc-signed-dmg.md`), which ships an ad-hoc signed (not notarized) universal `.dmg` because `3kc` did not assume a paid Apple Developer account. Ad-hoc `.dmg` builds carry two recurring costs on macOS: Gatekeeper blocks first launch (forcing every user through System Settings → Privacy & Security → "Open Anyway"), and the ad-hoc CDHash changes on every build so macOS drops privacy/permission grants across updates. Because OwO Mux is a daily-driver desktop cockpit distributed via GitHub Releases, every `v*` tag runs `scripts/package-dmg.sh --require-signing` inside `.github/workflows/release-dmg.yml`, failing closed if any of the 6 signing/notarization secrets is missing.

Signing and notarization credentials live only in GitHub Actions repository secrets (`MACOS_SIGNING_CERT_P12_BASE64`, `MACOS_SIGNING_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY`, `APPLE_NOTARY_KEY_P8_BASE64`, `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`), populated once by the human via `./scripts/setup-signing-wizard.sh` so no agent or committed file ever sees secret material (RULE-036). During CI, the workflow decodes the `.p12` into an ephemeral per-run keychain (immediately deleting the `.p12` after import), writes the `.p8` key at mode `0600` inside `$RUNNER_TEMP`, runs `scripts/package-dmg.sh --require-signing`, and tears down the keychain and temp files in an `if: always()` cleanup step.

## Considered Options

- **Ad-hoc signed `.dmg` releases (the `3-key-claude` ADR-0002 model):** Zero Apple Developer Program dependency, but every download hits a Gatekeeper quarantine wall ("Open Anyway") and resets macOS privacy permissions on every update.
- **Building and notarizing releases manually on local developer machines:** Works locally, but ties releases to a single Host's Keychain state and skips reproducible clean-room CI tests before publishing.
- **Universal (`arm64` + `x86_64`) `.dmg`:** Adds a second Rust/GPUI cross-compile and doubles DMG size for Intel Macs we do not target; Apple Silicon (`-C target-cpu=apple-m1`, macOS 13+) keeps builds fast and portable across M1–M4.

## Consequences

- Every `v*` tag push produces a clean-room CI-verified, Developer-ID-signed, Apple-notarized, and stapled `OwO-Mux-<version>-arm64.dmg` + `SHA256SUMS.txt` + `.sigstore.json` bundles attached to the GitHub Release; Gatekeeper passes on first launch without "Open Anyway".
- Tagged releases fail closed before compilation if any of the 6 signing/notarization secrets is missing; manual `workflow_dispatch` supports `allow_adhoc: true` for unsigned CI smoke runs without publishing a GitHub Release.
- Local contributors and local/remote build workflows (`./scripts/ship.sh`, `./scripts/package-dmg.sh`) continue working with zero Apple credentials via ad-hoc signing.
- Maintainers run `./scripts/setup-signing-wizard.sh` once (and `./scripts/setup-signing-wizard.sh --check` anytime) to keep all 6 GitHub Actions secrets in sync without ever exposing keys to agents or `.env` files.
