#!/bin/sh
# Run the whole Grass test suite: Rust tests (grassc) + Go tests (CLI).
#
# Usage:
#   ./scripts/test.sh            # from the repo root
#
# Prerequisites: `cargo` and `go` on PATH. The release `grassc` is
# built here, before the Go tests: several of them exercise the real
# compiler and used to skip silently when it was missing, so a bare
# run reported "All tests passed" without executing them (audit M1,
# rounds 3-4). Skips are loud now: any SKIP fails this script.
# `go test -count=1` defeats the test cache for the same reason.
# Keep cargo jobs low on a phone: CARGO_BUILD_JOBS=2.
set -eu
cd "$(dirname "$0")/.."

echo "== Rust tests (grassc) =="
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --manifest-path compiler/Cargo.toml

echo "== Building release grassc (the Go tests exercise it) =="
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --manifest-path compiler/Cargo.toml

echo "== Go tests (grass CLI) =="
# Point the Go tests at the grassc just built, wherever cargo put
# it (CARGO_TARGET_DIR redirect used to make them skip silently).
# A relative CARGO_TARGET_DIR is absolutised (SA7-7); a user-set
# GRASS_GRASSC is respected, not silently overwritten.
if [ -z "${GRASS_GRASSC:-}" ]; then
    target_dir="${CARGO_TARGET_DIR:-$PWD/compiler/target}"
    case "$target_dir" in
        /*) ;;
        *) target_dir="$PWD/$target_dir" ;;
    esac
    GRASS_GRASSC="$target_dir/release/grassc"
    export GRASS_GRASSC
fi
set +e
go_out="$(cd cmd/grass && go vet ./... && go test -count=1 -v ./...)"
go_code=$?
set -e
echo "$go_out"
if [ "$go_code" -ne 0 ]; then
    echo "FAIL: Go tests failed (exit $go_code); output above" >&2
    exit "$go_code"
fi
if echo "$go_out" | grep -q -- "--- SKIP"; then
    echo "FAIL: Go tests skipped (see above); not all tests ran" >&2
    exit 1
fi

echo "== All tests passed =="
