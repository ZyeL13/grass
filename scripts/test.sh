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
# - Test threads default to 4 (GRASS_TEST_THREADS) and the
#   harness runs --jobs 4 (v2.4.1, phone-measured 2026-12-21:
#   Rust 135.9s->111.5s, harness 139.0s->103.3s on Termux;
#   every test compiles + links through cc, so 8 would thrash
#   memory/swap for little gain).
# - Quiet stages print a heartbeat every 30s
#   (GRASS_TEST_HEARTBEAT) and are killed after a stage timeout
#   (GRASS_TEST_STAGE_TIMEOUT, default 1200s) with the partial
#   output dumped: a hang is visible and bounded, never silent
#   forever.
# - A lock directory refuses a second concurrent test.sh with a
#   clear message (GRASS_TEST_NO_LOCK=1 bypasses; remove
#   .grass-test.lock.d by hand after a kill -9).
#
# Interrupt handling (v2.1.6, audit v2.1.5 residual): Ctrl-C /
# SIGTERM kills the running stage's process group, waits for it
# to die, only then removes the lock, and exits 130/143. Before
# this the trap was cleanup-only: the script kept running, the
# lock vanished immediately, and the setsid stage orphaned —
# recreating the double-run thrash on exactly the path a user
# takes when a run looks hung. Verbose stages are bounded by
# the same timeout/interrupt machinery; invalid GRASS_TEST_*
# values fail loudly instead of silently defaulting; ignored
# Rust tests fail the gate like Go skips do. A second
# Ctrl-C/SIGTERM during the kill grace forces SIGKILL
# immediately instead of stranding the lock or orphaning the
# stage (audit221).
#
# Env bounds (audit221): GRASS_TEST_STAGE_TIMEOUT and
# GRASS_TEST_HEARTBEAT are 1..86400 (24h), GRASS_TEST_THREADS
# is 1..64, canonical decimal only (no leading zeros: "00"
# used to pass validation, divide by zero mid-stage, drop the
# lock and orphan the stage; huge values overflowed shell
# arithmetic). Rejected with exit 2 before any stage runs or
# the lock is taken. The Rust stage always captures output
# (heartbeat still prints; verbose prints the full capture at
# stage end instead of streaming live) so the ignored-test
# and SKIP gates apply identically in quiet and verbose.
# cargo test runs with --show-output: a passing test's SKIP
# line (libtest prints it at line start under a
# "---- <test> stdout ----" header) reaches the capture and
# fails the gate visibly instead of hiding behind "N passed"
# (A1: a platform skip must never read as a green gate).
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

# Grass terminal identity (v3.1.0), shared with the Go CLI
# (cmd/grass/theme.go) and build-termux.sh: [0x/04] stage
# headers in sage, palette grass green #8FCB91 / sage
# #B6D9A5 / muted #819887 / soft red #E08A8A. Color only on
# a tty; NO_COLOR (any value) and TERM=dumb disable it, and
# cargo is told the same. Quiet output gains no lines: the
# headers restyle in place, counts / OUT-OF-CLAIM / SKIP
# gate / harness summary are byte-identical plain text.
grass_color=0
if [ -t 1 ] && [ -z "${NO_COLOR+x}" ] && [ "${TERM:-}" != "dumb" ]; then
    grass_color=1
fi
if [ "$grass_color" = 0 ]; then
    CARGO_TERM_COLOR=never; export CARGO_TERM_COLOR
fi
C_GREEN="143;203;145"; C_SAGE="182;217;165"
# paint <rgb> <text> — decoration only, never information.
paint() {
    if [ "$grass_color" = 1 ]; then
        printf '\033[38;2;%sm%s\033[0m' "$1" "$2"
    else
        printf '%s' "$2"
    fi
}

verbose="${GRASS_TEST_VERBOSE:-}"
for arg in "$@"; do
    case "$arg" in
        --verbose|-v) verbose=1 ;;
        *) echo "FAIL: unknown argument '$arg' (usage: test.sh [--verbose])" >&2; exit 2 ;;
    esac
done

# Invalid tuning values fail loudly (v2.1.6): silently
# defaulting a typo'd timeout/thread count hides exactly the
# misconfiguration the user was trying to change.
# positive_int <name> <value> <max>: canonical decimal in
# 1..<max> only. "0*" rejects zero and every leading-zero
# form ("00", "08" — the latter is also an octal trap in
# $((...))). The digit-length check runs before any numeric
# comparison so a huge value is rejected by length, never by
# overflowing shell arithmetic or test(1) (audit221). This
# runs before the lock is taken and before any stage starts.
positive_int() {
    case "$2" in
        ''|*[!0-9]*|0*)
            echo "FAIL: $1='$2' is not an integer in 1..$3 (no leading zeros)" >&2
            exit 2
            ;;
    esac
    if [ "${#2}" -gt "${#3}" ] || [ "$2" -gt "$3" ]; then
        echo "FAIL: $1='$2' is not an integer in 1..$3 (no leading zeros)" >&2
        exit 2
    fi
}
stage_timeout="${GRASS_TEST_STAGE_TIMEOUT:-1200}"
heartbeat="${GRASS_TEST_HEARTBEAT:-30}"
test_threads="${GRASS_TEST_THREADS:-4}"
positive_int GRASS_TEST_STAGE_TIMEOUT "$stage_timeout" 86400
positive_int GRASS_TEST_HEARTBEAT "$heartbeat" 86400
positive_int GRASS_TEST_THREADS "$test_threads" 64

lock_dir=".grass-test.lock.d"
tmp_out=""
stage_pid=""
stage_name="startup"
lock_owned=""
cleanup() {
    [ -n "$tmp_out" ] && rm -f "$tmp_out"
    # Only ever remove a lock this run created.
    [ -n "$lock_owned" ] && rm -rf "$lock_dir"
    lock_owned=""
}
# Kill the running stage's whole process group (TERM, grace,
# KILL) and reap it. kill_stage [grace_seconds] (default 2;
# 0 = KILL immediately). The lock is only removed by cleanup
# after this returns, so a second test.sh can never start
# while the interrupted stage is still dying.
kill_stage() {
    [ -n "$stage_pid" ] || return 0
    grace="${1:-2}"
    if [ "$grace" -gt 0 ]; then
        kill -TERM -"$stage_pid" 2>/dev/null || kill -TERM "$stage_pid" 2>/dev/null || true
        waited=0
        while kill -0 "$stage_pid" 2>/dev/null && [ "$waited" -lt "$grace" ]; do
            sleep 1
            waited=$((waited + 1))
        done
    fi
    kill -KILL -"$stage_pid" 2>/dev/null || kill -KILL "$stage_pid" 2>/dev/null || true
    wait "$stage_pid" 2>/dev/null || true
    stage_pid=""
}
# Traps stay installed while interrupting (audit221): a second
# signal during the kill grace re-enters here and forces KILL
# + reap + cleanup + exit immediately, instead of the default
# disposition killing the script mid-grace with the lock
# stranded and the stage orphaned. The lock is still only
# removed after the stage is dead and reaped.
interrupting=""
on_signal() {
    if [ -n "$interrupting" ]; then
        echo "FAIL: second interrupt ($1); killing the stage now" >&2
        kill_stage 0
        cleanup
        exit "$2"
    fi
    interrupting=1
    echo "FAIL: interrupted ($1) during $stage_name; stopping the stage" >&2
    kill_stage
    cleanup
    exit "$2"
}
trap 'on_signal INT 130' INT
trap 'on_signal TERM 143' TERM
trap cleanup EXIT

# Refuse a second concurrent run: two suites at once on a phone
# halve each other's speed and double memory pressure, which is
# indistinguishable from a hang in quiet mode.
if [ -z "${GRASS_TEST_NO_LOCK:-}" ]; then
    if ! mkdir "$lock_dir" 2>/dev/null; then
        echo "FAIL: another test.sh appears to be running (lock $lock_dir, pid $(cat "$lock_dir/pid" 2>/dev/null || echo unknown))." >&2
        echo "Wait for it, or if it is stale (kill -9), remove it: rm -rf $lock_dir" >&2
        # Not our lock: cleanup only removes locks we created.
        exit 1
    fi
    lock_owned=1
    echo $$ > "$lock_dir/pid"
fi
tmp_out="$(mktemp "${TMPDIR:-/tmp}/grass-test-stage.XXXXXX")"

# run_stage <name> <quiet|verbose> <command...>: run a stage
# with heartbeat (quiet) + timeout + interrupt handling. Quiet
# captures output to $tmp_out; verbose streams it live. Both
# are bounded: a timeout kills the stage group, dumps partial
# output (quiet), and exits 124. Sets stage_code. The stage
# runs in its own session when setsid exists so kills reach
# cargo's children (test binary, cc), not just cargo. Without
# setsid only the stage leader is killed (grandchildren may
# orphan; setsid is present on Linux and Termux coreutils).
stage_code=0
run_stage() {
    stage_name="$1"; stage_mode="$2"; shift 2
    : > "$tmp_out"
    if [ "$stage_mode" = verbose ]; then
        if command -v setsid >/dev/null 2>&1; then
            setsid "$@" &
        else
            "$@" &
        fi
    else
        if command -v setsid >/dev/null 2>&1; then
            setsid "$@" > "$tmp_out" 2>&1 &
        else
            "$@" > "$tmp_out" 2>&1 &
        fi
    fi
    stage_pid=$!
    elapsed=0
    while kill -0 "$stage_pid" 2>/dev/null; do
        sleep 1
        elapsed=$((elapsed + 1))
        if [ "$elapsed" -ge "$stage_timeout" ]; then
            echo "FAIL: stage '$stage_name' timed out after ${stage_timeout}s; killing it. Partial output:" >&2
            kill_stage
            [ "$stage_mode" = quiet ] && cat "$tmp_out"
            exit 124
        fi
        if [ "$stage_mode" = quiet ] && [ $((elapsed % heartbeat)) -eq 0 ]; then
            echo "  ... $stage_name still running (${elapsed}s elapsed, timeout ${stage_timeout}s)"
        fi
    done
    set +e
    wait "$stage_pid"
    stage_code=$?
    set -e
    stage_pid=""
}

printf '%s\n' "$(paint "$C_SAGE" "[01/04] Rust tests (grassc)")"
# Always captured, quiet and verbose alike (audit221), so the
# ignored/SKIP gates below cannot diverge by mode; verbose
# prints the full capture at stage end (heartbeat covers the
# wait), quiet prints summaries only. --show-output makes a
# passing test's stdout/stderr reach the capture, so a SKIP
# line is gate-visible instead of hidden behind "N passed".
if [ -n "$verbose" ]; then
    run_stage "Rust tests" quiet env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test --release --manifest-path compiler/Cargo.toml \
        -- --test-threads="$test_threads" --show-output
else
    run_stage "Rust tests" quiet env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test --release --quiet --manifest-path compiler/Cargo.toml \
        -- --test-threads="$test_threads" --show-output
fi
if [ "$stage_code" -ne 0 ]; then
    cat "$tmp_out"
    echo "FAIL: Rust tests failed (exit $stage_code); output above" >&2
    exit "$stage_code"
fi
# Ignored tests fail the gate, like Go skips (v2.1.6): a
# green run must mean every test actually ran.
if grep -Eq 'test result:.* [1-9][0-9]* ignored' "$tmp_out"; then
    cat "$tmp_out"
    echo "FAIL: Rust tests were ignored (see above); not all tests ran" >&2
    exit 1
fi
# A SKIP line from a passing Rust test fails the gate (A1),
# like Go's --- SKIP: libtest --show-output prints it at line
# start under "---- <test> stdout ----". Full output is shown
# so the line (and its reason) is visible in both modes.
if grep -Eq '^SKIP([[:space:]:]|$)' "$tmp_out"; then
    cat "$tmp_out"
    echo "FAIL: Rust tests skipped (SKIP line above); not all tests ran" >&2
    exit 1
fi
if [ -n "$verbose" ]; then
    cat "$tmp_out"
else
    # Success: warnings (if any) + the summary lines only.
    # OUT-OF-CLAIM / asserted-count lines from the fallback
    # test are summary too (audit v2.2.2): a per-size sub-skip
    # must be visible and countable in the quiet gate, not
    # only in verbose --show-output capture.
    grep -E '^(warning|test result:|OUT-OF-CLAIM|fallback clean-exit asserted)' "$tmp_out" || true
fi

printf '%s\n' "$(paint "$C_SAGE" "[02/04] Release grassc for Go tests")"
if [ -n "$verbose" ]; then
    run_stage "release build" verbose env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo build --release --manifest-path compiler/Cargo.toml
    if [ "$stage_code" -ne 0 ]; then
        echo "FAIL: release build failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
else
    run_stage "release build" quiet env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo build --release --quiet --manifest-path compiler/Cargo.toml
    if [ "$stage_code" -ne 0 ]; then
        cat "$tmp_out"
        echo "FAIL: release build failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
    grep -E '^warning' "$tmp_out" || true
fi

printf '%s\n' "$(paint "$C_SAGE" "[03/04] Go tests (grass CLI)")"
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
run_stage "Go tests" quiet sh -c 'cd cmd/grass && go vet ./... && go test -count=1 -v ./...'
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
    # OUT-OF-CLAIM lines from a passing Go test are summary
    # too (v3.27.2, same rule as the Rust stage): t.Logf
    # output is captured in the -v stream with a
    # file:line prefix, and a sub-case that could not be
    # asserted on this platform must be visible in the
    # quiet gate, not only in verbose mode.
    grep -E 'OUT-OF-CLAIM' "$tmp_out" \
        | sed 's/^ *[A-Za-z0-9_.-]*\.go:[0-9]*: //' || true
    go_passed="$(grep -c -- '--- PASS' "$tmp_out" || true)"
    echo "ok  grass  ($go_passed passed)"
fi

printf '%s\n' "$(paint "$C_SAGE" "[04/04] Proof harness (oracle, corpus, leak)")"
# Acceptance gate: 618 programs checked against an
# independent oracle interpreter, exact stdout, leak shapes flat
# under a memory cap. No allow-leak entries: RC tagging is exact.
# A missing python3 fails loudly, like a skip (audit M1) — the
# harness is the ownership proof, not an optional extra.
if ! command -v python3 >/dev/null 2>&1; then
    echo "FAIL: python3 not found; the proof harness cannot run (Termux: pkg install python)" >&2
    exit 1
fi
if [ -n "$verbose" ]; then
    run_stage "proof harness" verbose python3 harness/enumerate.py \
        --grassc "$GRASS_GRASSC" --corpus --leak --jobs 4
    if [ "$stage_code" -ne 0 ]; then
        echo "FAIL: proof harness failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
else
    run_stage "proof harness" quiet python3 harness/enumerate.py \
        --grassc "$GRASS_GRASSC" --corpus --leak --jobs 4
    cat "$tmp_out"
    if [ "$stage_code" -ne 0 ]; then
        echo "FAIL: proof harness failed (exit $stage_code); output above" >&2
        exit "$stage_code"
    fi
fi

printf '%s\n' "$(paint "$C_GREEN" "== All tests passed ==")"
