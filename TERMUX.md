# Grass v0 on Termux — exact steps

Target phone (verified 9 Dec 2026): **itel S23, Android 12, aarch64**,
kernel 5.4.254, 7.6 GB RAM (4.2 GB available), 8 cores, 19 GB free
storage, `PREFIX=/data/data/com.termux/files/usr`.

## 1. Install the toolchain (already done, 9 Dec 2026)

```bash
pkg install golang rust
```

Verified after install on this phone:

```text
go version go1.27.4 android/arm64
rustc 1.100.1 (20ddd0171 2026-11-25) (built from a source tarball)
cargo 1.100.1 (3acc79c0c 2026-11-05) (built from a source tarball)
```

`aarch64-linux-android` is in `rustc --print target-list`. `clang`,
`lld` and `llvm` 21.1.8 were already installed (they come with the
`rust` package). Do **not** use `rustup` on Termux — it refuses to
install because `aarch64-linux-android` is not a supported rustup
host triple; `pkg install rust` is the working route.

## 2. Get the repo on the phone

Copy the `grass/` directory to the phone (any method: `git clone` if
it is in a repo, or copy the folder). Then:

```bash
cd grass
```

## 3. Build + install + run (one script)

```bash
./scripts/build-termux.sh
```

What it does:

1. `cargo build --release` for `grassc`, with `CARGO_BUILD_JOBS=2`.
   Two jobs, not eight, on purpose: Android kills processes that use
   too much CPU/RAM (phantom-process killer), and cargo spawns one
   `rustc` per crate in parallel.
2. `go build` for the `grass` CLI.
3. Copies both binaries to `$PREFIX/bin` (`grass` and `grassc`).
4. Runs `grass run examples/hello.grass`.

Expected output (the last lines):

```text
Hello, Grass
== Done: Grass v0 works on this phone ==
```

## 4. Use it

```bash
grass run examples/hello.grass
grass build examples/hello.grass -o hello
./hello
grass check examples/hello.grass
grass version
```

`grass new` does not exist yet in v0 — write the `.grass` file by
hand for now (see `examples/hello.grass`).

## 5. If it fails — what to paste back

Paste the **full** output of the script, not just the last line, plus:

```bash
go version; rustc --version; cargo --version; free -h; nproc
```

Common failures:

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| Build dies halfway, no error, back at the prompt | Android killed it (phantom-process killer) or Termux was suspended when you switched apps | Re-run, stay in Termux, do not lock the phone; `CARGO_BUILD_JOBS=2` is already set |
| `cargo: command not found` / `go: command not found` | Toolchain not installed in this Termux session | `pkg install golang rust`, then re-run |
| Linker error mentioning `cc` | No C compiler | `pkg install clang` (normally already present via the rust package) |
| `grass: could not find 'grassc'` | Binaries not installed side by side | Re-run the script; or `GRASS_GRASSC=$PREFIX/bin/grassc grass run ...` |

## What v0 does NOT need on the phone

No Docker, no root, no laptop, no LLVM install beyond what `pkg
install rust` already pulled in, no network at compile time (cargo
needs the network once, to download Cranelift; after that the build
is offline — `cargo build --offline` works once the crates are cached).
