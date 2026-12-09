#!/usr/bin/env bash
# build-termux.sh — build Grass v0 on Termux (Android, AArch64) and install it.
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
#      in Termux) and runs the Hello World.
#
# Prerequisites (already done on zyel's phone, 9 Dec 2026):
#   pkg install golang rust
#   (go1.27.4, rustc/cargo 1.100.1; clang 21.1.8 comes with the rust package)
#
# If this script fails, paste the FULL output back (plus the output of
# `go version; rustc --version`) — do not paste only the last line.
set -euo pipefail

cd "$(dirname "$0")/.."

# The phone's cargo/rustc are installed by `pkg install rust`; they are
# already on PATH in Termux. Nothing to add here on purpose: if they are
# missing, the error below says so plainly.
export CARGO_BUILD_JOBS=2
export CARGO_NET_OFFLINE=false

echo "== 1. Building grassc (Rust compiler, release) =="
cargo build --release --manifest-path compiler/Cargo.toml

echo "== 2. Building grass (Go CLI) =="
(cd cmd/grass && go build -o grass .)

echo "== 3. Installing to \$PREFIX/bin =="
BIN_DIR="${PREFIX:-$HOME/.local}/bin"
mkdir -p "$BIN_DIR"
cp compiler/target/release/grassc "$BIN_DIR/grassc"
cp cmd/grass/grass "$BIN_DIR/grass"
echo "Installed: $BIN_DIR/grassc"
echo "Installed: $BIN_DIR/grass"

echo "== 4. Hello World =="
"$BIN_DIR/grass" run examples/hello.grass
echo "== Done: Grass v0 works on this phone =="
