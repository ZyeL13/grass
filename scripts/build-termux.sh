#!/usr/bin/env bash
# build-termux.sh — build Grass on Termux (Android, AArch64) and install it.
#
# Run from the repo root, on the phone, in Termux:
#   cd grass && ./scripts/build-termux.sh
#
# What it does, in order:
#   1. Builds the Rust compiler (grassc) in release mode, with only
#      2 parallel cargo jobs. WHY 2, not 8: Android kills background
#      processes that use too much CPU/RAM ("phantom process killer"),
#      and cargo spawns one rustc per crate in parallel. 2 jobs is the
#      safe trade-off on a phone with ~4 GB free RAM.
#   2. Builds the Go CLI (grass).
#   3. Copies both binaries to $PREFIX/bin (so `grass` works anywhere
#      in Termux), verifies the installed versions match, and runs
#      the Hello World smoke test.
#
# Every PASS below is a real check that just succeeded. On failure
# the script names the failed stage, shows the underlying error,
# and exits non-zero — it never prints ALL CHECKS PASSED.
#
# Prerequisites (already done on zyel's phone, 9 Dec 2026):
#   pkg install golang rust
#   (go1.27.4, rustc/cargo 1.100.1; clang 21.1.8 comes with the rust package)
#
# If this script fails, paste the FULL output back (plus the output of
# `go version; rustc --version`) — do not paste only the last line.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1

# The phone's cargo/rustc are installed by `pkg install rust`; they are
# already on PATH in Termux. Nothing to add here on purpose: if they are
# missing, the error below says so plainly.
export CARGO_BUILD_JOBS=2
export CARGO_NET_OFFLINE=false

BIN_DIR="${PREFIX:-$HOME/.local}/bin"

# Grass terminal identity (v3.1.0), shared with the Go CLI
# (cmd/grass/theme.go): wordmark, rule, palette (grass green
# #8FCB91, sage #B6D9A5, muted #819887, soft red #E08A8A;
# deep forest #111B16 is the brand background, never forced).
# Color only on a tty; NO_COLOR (any value) and TERM=dumb
# disable it, and cargo is told the same so its output does
# not color against the user's setting. Piped output is
# plain text with identical meaning; stage names and the
# RESULT lines keep their exact wording.
grass_color=0
if [ -t 1 ] && [ -z "${NO_COLOR+x}" ] && [ "${TERM:-}" != "dumb" ]; then
    grass_color=1
fi
if [ "$grass_color" = 0 ]; then
    export CARGO_TERM_COLOR=never
fi
C_GREEN="143;203;145"; C_SAGE="182;217;165"
C_MUTED="129;152;135"; C_RED="224;138;138"
# paint <rgb> <text> — decoration only, never information.
paint() {
    if [ "$grass_color" = 1 ]; then
        printf '\033[38;2;%sm%s\033[0m' "$1" "$2"
    else
        printf '%s' "$2"
    fi
}
wordmark() {
    if [ "$grass_color" = 1 ]; then
        printf '\033[1;38;2;%sm%s\033[0m' "$C_GREEN" "$1"
    else
        printf '%s' "$1"
    fi
}

printf '%s\n' "$(wordmark "grass.")"
echo "Native toolchain"
printf '%s\n' "$(paint "$C_MUTED" "------------------------------------")"
echo "Growing something reliable."
echo

# status <label> <PASS|FAIL> — one aligned check line.
status() {
    if [ "$2" = "PASS" ]; then
        printf '       %-30s %s\n' "$1" "$(paint "$C_GREEN" "$2")"
    else
        printf '       %-30s %s\n' "$1" "$(paint "$C_RED" "$2")"
    fi
}

# fail <stage> <label> <message> — report and exit non-zero.
fail() {
    status "$2" "FAIL"
    echo
    printf '%s\n' "$(paint "$C_MUTED" "------------------------------------")"
    printf '%s\n' "$(paint "$C_RED" "RESULT: FAILED at $1")"
    echo "$3"
    exit 1
}

printf '%s\n' "$(paint "$C_SAGE" "[01/04] COMPILE")"
if cargo build --release --manifest-path compiler/Cargo.toml; then
    status "grassc (Rust / Release) ........" "PASS"
else
    fail "COMPILE" "grassc (Rust / Release) ........" \
        "Rust release build failed; see the cargo error above."
fi
echo

printf '%s\n' "$(paint "$C_SAGE" "[02/04] BUILD")"
if (cd cmd/grass && go build -o grass .); then
    status "grass (Go CLI) ................." "PASS"
else
    fail "BUILD" "grass (Go CLI) ................." \
        "Go CLI build failed; see the go error above."
fi
echo

printf '%s\n' "$(paint "$C_SAGE" "[03/04] INSTALL")"
mkdir -p "$BIN_DIR" || fail "INSTALL" "Termux binaries ................" \
    "Could not create $BIN_DIR."
# Locate the built grassc: plain release, CARGO_TARGET_DIR, or a
# --target triple layout (target/<triple>/release).
grassc_src=""
host_triple="$(rustc -vV 2>/dev/null | awk '/^host:/ { print $2 }')"
for cand in "${CARGO_TARGET_DIR:-compiler/target}/release/grassc" \
            "compiler/target/$host_triple/release/grassc"; do
    if [ -x "$cand" ]; then grassc_src="$cand"; break; fi
done
# No glob fallback: a stale or wrong-triple binary must never be
# picked silently (audit round 8).
[ -n "$grassc_src" ] || fail "INSTALL" "Termux binaries ................" \
    "Built grassc not found under compiler/target."
# Install via temp names + rename, with rollback: a partial
# install must never leave a mismatched pair behind.
cp "$grassc_src" "$BIN_DIR/.grassc.new" || \
    fail "INSTALL" "Termux binaries ................" \
    "Could not install grassc to $BIN_DIR/grassc."
cp cmd/grass/grass "$BIN_DIR/.grass.new" || \
    fail "INSTALL" "Termux binaries ................" \
    "Could not install grass to $BIN_DIR/grass."
had_grassc=0; had_grass=0
if [ -e "$BIN_DIR/grassc" ]; then
    had_grassc=1
    cp "$BIN_DIR/grassc" "$BIN_DIR/.grassc.bak" || \
        fail "INSTALL" "Termux binaries ................" \
        "Could not back up existing grassc."
fi
if [ -e "$BIN_DIR/grass" ]; then
    had_grass=1
    cp "$BIN_DIR/grass" "$BIN_DIR/.grass.bak" || \
        fail "INSTALL" "Termux binaries ................" \
        "Could not back up existing grass."
fi
if ! mv "$BIN_DIR/.grassc.new" "$BIN_DIR/grassc" || \
   ! mv "$BIN_DIR/.grass.new" "$BIN_DIR/grass"; then
    # Roll back exactly: restore what existed, remove what did
    # not, and never leave .new/.bak leftovers behind.
    if [ "$had_grassc" = 1 ]; then mv "$BIN_DIR/.grassc.bak" "$BIN_DIR/grassc"; else rm -f "$BIN_DIR/grassc"; fi
    if [ "$had_grass" = 1 ]; then mv "$BIN_DIR/.grass.bak" "$BIN_DIR/grass"; else rm -f "$BIN_DIR/grass"; fi
    rm -f "$BIN_DIR/.grassc.new" "$BIN_DIR/.grass.new" \
          "$BIN_DIR/.grassc.bak" "$BIN_DIR/.grass.bak"
    fail "INSTALL" "Termux binaries ................" \
        "Install failed; previous binaries restored."
fi
rm -f "$BIN_DIR/.grassc.bak" "$BIN_DIR/.grass.bak"
if [ -x "$BIN_DIR/grass" ] && [ -x "$BIN_DIR/grassc" ]; then
    status "Termux binaries ................" "PASS"
else
    fail "INSTALL" "Termux binaries ................" \
        "Installed binaries are not executable in $BIN_DIR."
fi
echo

printf '%s\n' "$(paint "$C_SAGE" "[04/04] VERIFY")"
version_out="$(env -u GRASS_GRASSC "$BIN_DIR/grass" version)" || \
    fail "VERIFY" "Version consistency ..........." \
    "'grass version' failed to run."
grass_version="$(printf '%s\n' "$version_out" | awk '$1 == "grass" { print $2 }')"
grassc_version="$(printf '%s\n' "$version_out" | awk '$1 == "grassc" { print $2 }')"
# Equality alone lets a stale pair pass: the detected version must
# also match the source tree being built.
source_version="$(awk -F'"' '/^version = / { print $2; exit }' compiler/Cargo.toml)"
if [ -n "$grass_version" ] && [ "$grass_version" = "$grassc_version" ] && \
   [ "$grass_version" = "$source_version" ]; then
    status "Version consistency ..........." "PASS"
else
    fail "VERIFY" "Version consistency ..........." \
        "Version mismatch: grass reports '${grass_version:-unknown}', grassc reports '${grassc_version:-unknown}', source is '${source_version:-unknown}'."
fi

smoke_out="$(env -u GRASS_GRASSC "$BIN_DIR/grass" run examples/hello.grass)" || \
    fail "VERIFY" "Hello World smoke test ........." \
    "Hello World smoke test failed; see the error above."
status "Hello World smoke test ........." "PASS"
echo
printf '%s\n' "$smoke_out"

arch="$(uname -m)"
case "$arch" in
    aarch64) arch_label="Termux ARM64" ;;
    *)       arch_label="Termux $arch" ;;
esac

echo
printf '%s\n' "$(paint "$C_MUTED" "------------------------------------")"
printf '%s\n' "$(paint "$C_GREEN" "RESULT: ALL CHECKS PASSED")"
echo
echo "Grass v$grass_version | $arch_label"
echo "Toolchain ready."
