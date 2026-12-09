#!/bin/sh
# Run the whole Grass test suite: Rust tests (grassc) + Go tests (CLI).
#
# Usage:
#   ./scripts/test.sh            # from the repo root
#
# Prerequisites: `cargo` and `go` on PATH, and a release `grassc`
# built first (`cargo build --release` in compiler/) — the Go tests
# that exercise the real compiler skip if they cannot find it.
# Keep cargo jobs low on a phone: CARGO_BUILD_JOBS=2.
set -eu
cd "$(dirname "$0")/.."

echo "== Rust tests (grassc) =="
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --manifest-path compiler/Cargo.toml

echo "== Go tests (grass CLI) =="
(cd cmd/grass && go vet ./... && go test ./...)

echo "== All tests passed =="
