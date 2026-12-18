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
# Phone-hang fixes (v2.1.4, 2026-12-18: a Termux run sat 23+
# minutes at the Rust stage with no output and idle CPU in top;
# two test.sh runs were going at once):
# - Rust tests run in --release: build-termux.sh already built
#   the release dependencies, so this reuses that cache instead
#   of compiling a second (debug) copy of Cranelift, and the
#   suite itself runs ~2x faster. Trade-off: release tests lose
#   debug arithmetic-overflow panics (the F2 shape word is now
#   bounded 0..=3 by construction; `cargo test` debug still
#   runs with checks when wanted).
# - Test threads default to 2 (GRASS_TEST_THREADS): every test
#   compiles + links a program through cc; 8 threads on a phone
#   thrash memory/swap. Measured faster even on the VM.
# - Quiet stages print a heartbeat every 30s
#   (GRASS_TEST_HEARTBEAT) and are killed after a stage timeout
#   (GRASS_TEST_STAGE_TIMEOUT, default 1200s) with the partial
#   output dumped: a hang is visible and bounded, never silent
#   forever.
# - A lock directory refuses a second concurrent test.sh with a
#   clear message (GRASS_TEST_NO_LOCK=1 bypasses; remove
#   .grass-test.lock.d by hand after a kill -9).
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

# Refuse a second concurrent run: two suites at once on a phone
# halve each other's speed and double memory pressure, which is
# indistinguishable from a hang in quiet mode.
lock_dir=".grass-test.lock.d"
if [ -z "${GRASS_TEST_NO_LOCK:-}" ]; then
    if ! mkdir "$lock_dir" 2>/dev/null; then
        echo "FAIL: another test.sh appears to be running (lock $lock_dir, pid $(cat "$lock_dir/pid" 2>/dev/null || echo unknown))." >&2
        echo "Wait for it, or if it is stale (kill -9), remove it: rm -rf $lock_dir" >&2
        exit 1
    fi
    echo $$ > "$lock_dir/pid"
    trap 'rm -rf "$lock_dir"' EXIT INT TERM
fi

stage_timeout="${GRASS_TEST_STAGE_TIMEOUT:-1200}"
heartbeat="${GRASS_TEST_HEARTBEAT:-30}"
case "$heartbeat" in ''|*[!0-9]*|0) heartbeat=30 ;; esac
case "$stage_timeout" in ''|*[!0-9]*|0) stage_timeout=1200 ;; esac
tmp_out="$(mktemp "${TMPDIR:-/tmp}/grass-test-stage.XXXXXX")"
if [ -z "${GRASS_TEST_NO_LOCK:-}" ]; then
    trap 'rm -f "$tmp_out"; rm -rf "$lock_dir"' EXIT INT TERM
else
    trap 'rm -f "$tmp_out"' EXIT INT TERM
fi

# run_stage <name> <command...>: run a stage capturing output to
# $tmp_out, with heartbeat + timeout. Sets stage_code. The stage
# runs in its own session when setsid exists so a timeout kill
# reaches cargo's children (test binary, cc), not just cargo.
stage_code=0
run_stage() {
    stage_name="$1"; shift
    : > "$tmp_out"
    if command -v setsid >/dev/null 2>&1; then
        setsid "$@" > "$tmp_out" 2>&1 &
    else
        "$@" > "$tmp_out" 2>&1 &
    fi
    stage_pid=$!
    elapsed=0
    while kill -0 "$stage_pid" 2>/dev/null; do
        sleep 5
        elapsed=$((elapsed + 5))
        if [ "$elapsed" -ge "$stage_timeout" ]; then
            echo "FAIL: stage '$stage_name' timed out after ${stage_timeout}s; killing it. Partial output:" >&2
            kill -TERM -"$stage_pid" 2>/dev/null || kill -TERM "$stage_pid" 2>/dev/null || true
            sleep 2
            kill -KILL -"$stage_pid" 2>/dev/null || kill -KILL "$stage_pid" 2>/dev/null || true
            cat "$tmp_out"
            exit 124
        fi
        if [ $((elapsed % heartbeat)) -eq 0 ]; then
            echo "  ... $stage_name still running (${elapsed}s elapsed, timeout ${stage_timeout}s)"
        fi
    done
    set +e
    wait "$stage_pid"
    stage_code=$?
    set -e
}

echo "== Rust tests (grassc) =="
if [ -n "$verbose" ]; then
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --release --manifest-path compiler/Cargo.toml -- --test-threads="${GRASS_TEST_THREADS:-2}"
else
    run_stage "Rust tests" env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test --release --quiet --manifest-path compiler/Cargo.toml \
        -- --test-threads="${GRASS_TEST_THREADS:-2}"
    if [ "$stage_code" -ne 0 ]; then
        cat "$tmp_out"
        echo "FAIL: Rust tests failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
    # Success: warnings (if any) + the harness summary lines only.
    grep -E '^(warning|test result:)' "$tmp_out" || true
fi

echo "== Building release grassc (the Go tests exercise it) =="
if [ -n "$verbose" ]; then
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --manifest-path compiler/Cargo.toml
else
    run_stage "release build" env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo build --release --quiet --manifest-path compiler/Cargo.toml
    if [ "$stage_code" -ne 0 ]; then
        cat "$tmp_out"
        echo "FAIL: release build failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
    grep -E '^warning' "$tmp_out" || true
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
run_stage "Go tests" sh -c 'cd cmd/grass && go vet ./... && go test -count=1 -v ./...'
if [ "$stage_code" -ne 0 ]; then
    cat "$tmp_out"
    echo "FAIL: Go tests failed (exit $stage_code); output above" >&2
    exit "$stage_code"
fi
if grep -q -- "--- SKIP" "$tmp_out"; then
    cat "$tmp_out"
    echo "FAIL: Go tests skipped (see above); not all tests ran" >&2
    exit 1
fi
if [ -n "$verbose" ]; then
    cat "$tmp_out"
else
    go_passed="$(grep -c -- '--- PASS' "$tmp_out" || true)"
    echo "ok  grass  ($go_passed passed)"
fi

echo "== Proof harness (oracle + enumeration + corpus + leak) =="
# Acceptance gate: 529 programs checked against an
# independent oracle interpreter, exact stdout, leak shapes flat
# under a memory cap. No allow-leak entries: RC tagging is exact.
# A missing python3 fails loudly, like a skip (audit M1) — the
# harness is the ownership proof, not an optional extra.
if ! command -v python3 >/dev/null 2>&1; then
    echo "FAIL: python3 not found; the proof harness cannot run (Termux: pkg install python)" >&2
    exit 1
fi
if [ -n "$verbose" ]; then
    python3 harness/enumerate.py --grassc "$GRASS_GRASSC" --corpus --leak --jobs 2
else
    run_stage "proof harness" python3 harness/enumerate.py \
        --grassc "$GRASS_GRASSC" --corpus --leak --jobs 2
    cat "$tmp_out"
    if [ "$stage_code" -ne 0 ]; then
        echo "FAIL: proof harness failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
fi

echo "== All tests passed =="
