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

python3 scripts/check-comments.py
python3 scripts/check-override-ratchet.py
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
