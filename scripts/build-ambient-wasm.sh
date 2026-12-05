#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ASSET_DIR="${REPO_ROOT}/crates/owo-mux-app/assets/ambient-wasm"
SOURCE_RS="${ASSET_DIR}/lib.rs"
OUTPUT_WASM="${ASSET_DIR}/module.wasm"

if ! rustup target list --installed | grep -x "wasm32-unknown-unknown" >/dev/null; then
    echo "error: rustup target wasm32-unknown-unknown is not installed." >&2
    echo "Install it with: rustup target add wasm32-unknown-unknown" >&2
    exit 1
fi

rustc \
    --edition 2024 \
    --target wasm32-unknown-unknown \
    --crate-type cdylib \
    -C opt-level=z \
    -C lto=yes \
    -C panic=abort \
    -C strip=symbols \
    "${SOURCE_RS}" \
    -o "${OUTPUT_WASM}"

echo "Built ${OUTPUT_WASM} ($(wc -c < "${OUTPUT_WASM}") bytes)"
