#!/usr/bin/env bash
# All the checks; run it on a Mac with Apple Silicon before every commit.
set -euo pipefail
cd "$(dirname "$0")/.."
step() { printf '\n== %s\n' "$*"; }
step "format"
cargo fmt --check
step "build and test, with the hypervisor"
cargo build --workspace --locked
cargo test --workspace --locked
step "all checks passed"
