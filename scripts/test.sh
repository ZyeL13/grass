#!/bin/sh
# Run the whole Grass test suite: Rust tests (grassc) + Go tests (CLI).
#
# Usage:
#   ./scripts/test.sh            # from the repo root; quiet by default
#   ./scripts/test.sh --verbose  # full per-test output
#   GRASS_TEST_VERBOSE=1 ./scripts/test.sh
#
# Quiet (default, v2.1.1): stage headers and final summaries with
# counts only; passing per-test lines are hidden. Failures are
# never hidden: a failing stage prints its full output (failing
# test names, panic/assert messages) and the script exits nonzero.
# Skips stay loud too (see below).
#
# Prerequisites: `cargo`, `go` and `python3` on PATH (python3 runs
# the proof harness; on Termux: pkg install python). The release `grassc` is
# built here, before the Go tests: several of them exercise the real
# compiler and used to skip silently when it was missing, so a bare
# run reported "All tests passed" without executing them (audit M1,
# rounds 3-4). Skips are loud now: any SKIP fails this script.
# `go test -count=1` defeats the test cache for the same reason.
# Keep cargo jobs low on a phone: CARGO_BUILD_JOBS=2.
set -eu
cd "$(dirname "$0")/.."

verbose="${GRASS_TEST_VERBOSE:-}"
for arg in "$@"; do
    case "$arg" in
        --verbose|-v) verbose=1 ;;
        *) echo "FAIL: unknown argument '$arg' (usage: test.sh [--verbose])" >&2; exit 2 ;;
    esac
done

echo "== Rust tests (grassc) =="
if [ -n "$verbose" ]; then
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --manifest-path compiler/Cargo.toml
else
    set +e
    rust_out="$(CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --quiet --manifest-path compiler/Cargo.toml 2>&1)"
    rust_code=$?
    set -e
    if [ "$rust_code" -ne 0 ]; then
        echo "$rust_out"
        echo "FAIL: Rust tests failed (exit $rust_code); output above" >&2
        exit "$rust_code"
    fi
    # Success: warnings (if any) + the harness summary lines only.
    echo "$rust_out" | grep -E '^(warning|test result:)' || true
fi

echo "== Building release grassc (the Go tests exercise it) =="
if [ -n "$verbose" ]; then
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --manifest-path compiler/Cargo.toml
else
    set +e
    build_out="$(CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --quiet --manifest-path compiler/Cargo.toml 2>&1)"
    build_code=$?
    set -e
    if [ "$build_code" -ne 0 ]; then
        echo "$build_out"
        echo "FAIL: release build failed (exit $build_code); output above" >&2
        exit "$build_code"
    fi
    echo "$build_out" | grep -E '^warning' || true
fi

echo "== Go tests (grass CLI) =="
# Point the Go tests at the grassc just built, wherever cargo put
# it (CARGO_TARGET_DIR redirect used to make them skip silently).
# A relative CARGO_TARGET_DIR is absolutised (SA7-7); a user-set
# GRASS_GRASSC is respected, not silently overwritten.
if [ -n "${GRASS_GRASSC:-}" ]; then
    # A user-set GRASS_GRASSC is respected, but a stale binary
    # must not silently stand in for the compiler just built:
    # its version must match the source tree (audit round 8).
    case "$GRASS_GRASSC" in
        /*) ;;
        *) GRASS_GRASSC="$PWD/$GRASS_GRASSC"; export GRASS_GRASSC ;;
    esac
    want_version="$(awk -F'"' '/^version = / { print $2; exit }' compiler/Cargo.toml)"
    got_version="$("$GRASS_GRASSC" --version 2>/dev/null | awk '{ print $2 }')"
    if [ "$got_version" != "$want_version" ]; then
        echo "FAIL: GRASS_GRASSC=$GRASS_GRASSC reports version '${got_version:-unknown}', source is $want_version; refusing to test against a stale grassc" >&2
        exit 1
    fi
fi
if [ -z "${GRASS_GRASSC:-}" ]; then
    target_dir="${CARGO_TARGET_DIR:-$PWD/compiler/target}"
    case "$target_dir" in
        /*) ;;
        *) target_dir="$PWD/$target_dir" ;;
    esac
    GRASS_GRASSC="$target_dir/release/grassc"
    export GRASS_GRASSC
fi
# -v is always captured so SKIP lines stay detectable; quiet mode
# only hides the passing lines from display, never from the check.
set +e
go_out="$(cd cmd/grass && go vet ./... && go test -count=1 -v ./... 2>&1)"
go_code=$?
set -e
if [ "$go_code" -ne 0 ]; then
    echo "$go_out"
    echo "FAIL: Go tests failed (exit $go_code); output above" >&2
    exit "$go_code"
fi
if echo "$go_out" | grep -q -- "--- SKIP"; then
    echo "$go_out"
    echo "FAIL: Go tests skipped (see above); not all tests ran" >&2
    exit 1
fi
if [ -n "$verbose" ]; then
    echo "$go_out"
else
    go_passed="$(echo "$go_out" | grep -c -- '--- PASS' || true)"
    echo "ok  grass  ($go_passed passed)"
fi

echo "== Proof harness (oracle + enumeration + corpus + leak) =="
# Acceptance gate: 500 programs checked against an
# independent oracle interpreter, exact stdout, leak shapes flat
# under a memory cap. No allow-leak entries: RC tagging is exact.
# A missing python3 fails loudly, like a skip (audit M1) — the
# harness is the ownership proof, not an optional extra.
if ! command -v python3 >/dev/null 2>&1; then
    echo "FAIL: python3 not found; the proof harness cannot run (Termux: pkg install python)" >&2
    exit 1
fi
python3 harness/enumerate.py --grassc "$GRASS_GRASSC" --corpus --leak --jobs 2

echo "== All tests passed =="
