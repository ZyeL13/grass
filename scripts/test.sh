#!/bin/sh
# Run the whole Grass test suite: Rust tests (grassc) + Go tests (CLI).
#
# Usage:
#   ./scripts/test.sh            # from the repo root
#
# Prerequisites: `cargo` and `go` on PATH. The release `grassc` is
# built here, before the Go tests: five of them exercise the real
# compiler and used to skip silently when it was missing, so a bare
# run reported "All tests passed" having executed 120 of 125 tests
# (audit M1, rounds 3-4). `go test -count=1` defeats the test cache
# for the same reason. Keep cargo jobs low on a phone:
# CARGO_BUILD_JOBS=2.
set -eu
cd "$(dirname "$0")/.."

echo "== Rust tests (grassc) =="
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --manifest-path compiler/Cargo.toml

echo "== Building release grassc (the Go tests exercise it) =="
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --manifest-path compiler/Cargo.toml

echo "== Go tests (grass CLI) =="
(cd cmd/grass && go vet ./... && go test -count=1 ./...)

echo "== All tests passed =="
