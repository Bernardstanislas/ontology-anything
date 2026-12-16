#!/usr/bin/env bash
# Local pre-merge check matching the rustfmt and clippy gates in .github/workflows/ci.yml.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p ontology-anything --no-default-features --all-targets -- -D warnings
