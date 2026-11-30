#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-check}"
case "$MODE" in
    fix)
        cargo fmt --all
        ;;
    check)
        cargo fmt --all -- --check
        ;;
    *)
        echo "usage: $0 [check|fix]" >&2
        exit 2
        ;;
esac

cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
