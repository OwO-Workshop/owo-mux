# OwO Buddy Character Kit (`IconPackId::OwOStandard`)

Original, clean-room, Apache-2.0 pixel companions for **OwO Mux**, sourced from [`OwO-Workshop/owo-spec`](https://github.com/OwO-Workshop/owo-spec) (`assets/owo-buddies/`).

## License & Provenance

- **License:** Apache-2.0 (same as `OwO-Workshop/owo-mux`)
- **Author:** `constdecimalserrno` / `OwO-Workshop`
- **Generator:** Deterministic clean-room Python generator (`generate_owo_buddies.py`), vendored verbatim from `OwO-Workshop/owo-spec/assets/owo-buddies/` with zero third-party or closed-source assets. To regenerate the PNGs/SVGs/JSON from canonical brand tokens (`tokens/tokens.json`), run `python3 assets/owo-buddies/generate_owo_buddies.py` inside an `OwO-Workshop/owo-spec` checkout and copy the outputs here.

## Grid Geometry & Animation Contract

- **Logical Grid:** `16x16` pixel critters upscaled `4x` nearest-neighbor to `64x64` Retina RGBA on a transparent background (zero chroma-key backdrop).
- **Master Atlas (`owo-buddies-sheet.png`):** `512x2048` (`8` columns x `32` rows = `8` characters x `4` poses x `8` frames @ `64x64`).
- **Character Strips (`strips/<slug>.png`):** `512x256` per character (`4` pose rows x `8` frames).
- **Markers (`markers.png`):** `192x32` strip (`6` cells @ `32x32`: `attention`, `alarm`, `snooze`, `thinking`, `ok`, `star`).
- **Vector Masters (`svg/<slug>.svg`):** `viewBox="0 0 16 16"`, `shape-rendering="crispEdges"`, strictly 2 colors.
- **Manifest (`owo-buddies.json`):** Machine-readable character, pose, cadence, and marker layout.

## Strict 2-Color Rule

Every character frame uses strictly 2 opaque colors:
1. One flat signature token color from `OwO-Workshop/owo-spec/tokens/tokens.json` (`#FF6A5C`, `#8DB4FF`, `#7C5CFF`, `#C8A86B`, `#56D364`, `#39C5CF`, `#E3B341`, `#949494`).
2. Pure White (`#FFFFFF`) for eyes, `w` mouth, and floating pose text (`!`, `?`, `z`).

In `Snoozing` (row 2), both colors are uniformly dimmed to ~62% luminance (still strictly 2 opaque colors). Zero outlines, zero gradients, zero semi-transparent pixels.

## Roster

| # | Slug | Label | Signature Color |
|---|---|---|---|
| 1 | `pincer` | Pincer | `#FF6A5C` (Alert Coral) |
| 2 | `owo_bot` | Owo | `#8DB4FF` (Starlight Blue) |
| 3 | `neko` | Neko | `#7C5CFF` (Idle Violet) |
| 4 | `clack` | Clack | `#C8A86B` (Satin Brass) |
| 5 | `pip` | Pip | `#56D364` (Status Green) |
| 6 | `hex` | Hex | `#39C5CF` (Telemetry Cyan) |
| 7 | `spark` | Spark | `#E3B341` (Working Amber) |
| 8 | `wisp` | Wisp | `#949494` (Keycap Gray) |
