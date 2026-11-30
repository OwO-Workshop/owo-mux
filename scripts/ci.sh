#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-check}"
if [ "$MODE" = "fix" ]; then
    cargo fmt --all
else
    cargo fmt --all -- --check
fi

cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
