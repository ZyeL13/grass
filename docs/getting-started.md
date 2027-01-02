# Getting started

Grass must be buildable, usable, and debuggable from a mobile
terminal. The quick way in is npm: the `grass-lang` wrapper
downloads the prebuilt `grass` + `grassc` pair for your platform
from the GitHub release, verifies its SHA256, and caches it.
Building from source on Termux (the first-class target) or Linux
remains fully supported.

## With npx / npm

```bash
npx grass-lang version
npx grass-lang run hello.grass

# Or install the `grass` command globally:
npm install -g grass-lang
grass version
```

On first use the wrapper downloads
`grass-v<version>-<target>.zip` plus `SHA256SUMS` from the
matching GitHub release and refuses the archive unless its
SHA256, and both extracted binaries' SHA256, equal the
hashes pinned inside the npm package itself (the
same-origin `SHA256SUMS` is only a cross-check, and publish
is gated on a complete pin set). The verified pair is
cached under `~/.cache/grass-lang/<version>/<target>`
(`$XDG_CACHE_HOME` and `GRASS_NPM_CACHE_DIR` are honoured);
a cached pair runs only when both binaries still hash to
the pinned values, so a planted, swapped, symlinked, or
informed-plant cache entry (forged marker copying the
public pins) is reinstalled, never executed. Later runs
use the verified cache and do not download. Prebuilt targets are Linux x64, Linux arm64, and
Android arm64 (Termux, where Node comes from `pkg install nodejs`).

The wrapper does not remove the C compiler: Grass links each
program through the system `cc`, so compiling needs one present
(Termux: `pkg install clang`; HTTP programs also
`pkg install openssl ca-certificates`; Linux: `gcc` plus OpenSSL
development libraries for HTTP). On any other platform, build
from source below.

## On Termux (phone, from source)

Android uses Bionic libc, not glibc, so binaries are built for
`aarch64-linux-android` and linked with the Termux C compiler.
Nothing in the repo hardcodes `/usr/bin` paths or assumes glibc.
No root, no Docker.

```bash
pkg install golang rust clang python
pkg install openssl ca-certificates   # only for http_* programs
git clone https://github.com/ZyeL13/grass.git
cd grass && ./scripts/build-termux.sh
```

That script builds both binaries (`grass`, the Go CLI, and
`grassc`, the Rust compiler core), installs them to
`$PREFIX/bin`, and runs Hello World. Full steps, including
Android's phantom-process killer and `CARGO_BUILD_JOBS=2`, are in
[TERMUX.md](https://github.com/ZyeL13/grass/blob/main/TERMUX.md). Two habits from that page are worth
repeating here: stay in the Termux app while it builds (do not
switch apps or lock the phone), and build on Wi-Fi.

`rustup` does not work on Termux (`aarch64-linux-android` is not
a supported rustup host). Use `pkg install rust`, Termux's own
Bionic-linked build.

## On Linux (from source)

```bash
git clone https://github.com/ZyeL13/grass.git
cd grass

# Compiler. Keep jobs low on small machines.
CARGO_BUILD_JOBS=2 cargo build --release --manifest-path compiler/Cargo.toml

# CLI.
(cd cmd/grass && go build -o grass .)

# Put grassc where grass can find it (next to the binary):
cp compiler/target/release/grassc cmd/grass/grassc
```

`grass` finds `grassc` in this order: `$GRASS_GRASSC`, next to
the `grass` binary, on `PATH`, `../compiler/target/release/grassc`
(fresh checkout), then `./grassc`. If you see
`could not find 'grassc'`, build the compiler first and put it in
one of those places, or set `GRASS_GRASSC=/path/to/grassc`.

A C compiler must be present at compile time: Grass links
through the system `cc`, and programs that use JSON, HTTP, the
usable pack, clone, or float printing/`%` compile a small
embedded C runtime — only for programs that use them. HTTP
additionally links the system OpenSSL (`-lssl -lcrypto`). On
Linux that is `gcc`/`build-essential` plus OpenSSL development
libraries; on Termux, `pkg install clang` and
`pkg install openssl ca-certificates`.

## Hello, Grass

```bash
./cmd/grass/grass run examples/hello.grass
# Hello, Grass

# Or build a standalone executable:
./cmd/grass/grass build examples/hello.grass -o /tmp/hello-grass
/tmp/hello-grass
# Hello, Grass

# Or only check the file, leaving no binary behind:
./cmd/grass/grass check examples/hello.grass
# OK: examples/hello.grass compiles
```

`grass run <file>` compiles to a temp dir, runs the binary,
streams its output, and exits with its exit code. No binary is
left behind, and `run` renders nothing of its own — program
output is never decorated. `grass build` leaves a native
executable you can run, copy, or schedule like any other
program. `grass check` compiles and discards, which is the
fastest "is this safe to run?" verdict.

Write your own with any editor. On the phone, `nano test.grass`
is enough:

```grass
fn square(x) => x * x

fn main() {
    print(square(7))
}
```

```bash
grass run test.grass
# 49
```

## A first real script

The shape of a Grass automation program: read input, do the
work, treat failure as a value, decide explicitly when to stop.

```grass
fn main() {
    cfg := expect_ok(read_file("config.json"), "loading config")
    doc := json_parse(json_as_string(json_get(cfg, "content")))
    print(json_as_string(json_get(doc, "name")))
}
```

`read_file` returns `{"ok": true, "content": "..."}` or
`{"error": "..."}` — never an exit. `expect_ok` is the one
explicit stop: it passes the value through on success, and on an
error value flushes stdout, prints
`grass: loading config: <msg>` to stderr, and exits 1. The
[automation guide](automation-guide.md) builds this up to the
full monitor pattern (flags, config, HTTPS with an env key,
atomic state, summary, nonzero exit), and
`examples/monitor.grass` is that program, complete.

## Explore interactively

```bash
grass repl
```

```text
grass> fn square(x) => x * x
grass> x := 7
grass> square(x)
49
```

The REPL replays the session through the real compiler — there
is no hidden interpreter — so side effects in earlier statement
chunks repeat on later ones. That cost is stated in
[Tooling](tooling.md#repl); for side-effecting work, use
`grass run` on a file.

`grass watch <file>` compiles and runs, then reruns whenever the
entry file or its transitive imports change by content. Compile
errors are reported and watch keeps polling; fixing the file
reruns.

## Verify your build

```bash
./scripts/test.sh            # quiet: summaries + heartbeat; failures full
./scripts/test.sh --verbose  # full per-test output
```

431 automated tests (344 Rust + 87 Go) plus the 618-program
proof harness. The script builds the release `grassc` first so
no Go test silently skips, fails the gate on any SKIP line or
ignored test, heartbeats every 30s, bounds every stage, and
refuses a second concurrent run. A missing `python3` fails
loudly (Termux: `pkg install python`).

Every push to `main` runs the same suite on GitHub Actions, in a
clean environment that is neither the author's VM nor phone; a
separate security workflow runs CodeQL plus `cargo audit`. The
badges on the [README](https://github.com/ZyeL13/grass/blob/main/README.md) are the current verdict.

## Next

- [Language guide](language-guide.md) — values, functions,
  arrays, maps, sharing, floats, JSON, modules
- [Automation guide](automation-guide.md) — args, env, files,
  HTTPS, `exec`, error handling
- [Examples](examples.md) — every program in `examples/`, and
  how to run it
- [Honest limits](limits.md) — read this before depending on
  Grass for something that matters
