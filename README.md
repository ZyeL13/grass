# Grass v0.1.3 — Hello World

> **Memory safe. Developer sane. Touch grass.**

Grass is a new programming language: Rust-level safety with Go-level
simplicity, Python-inspired syntax. Its identity is the **Interactive
Compiler** — *"a language that asks before it assumes."*

Repo: https://github.com/ZyeL13/grass — clone it, `cd grass`, and
`./scripts/build-termux.sh` (phone) or `./scripts/test.sh` (tests).

**v0 is not that language yet.** v0 is the smallest possible proof that
the pipeline works end to end: one program, `Hello, Grass`, written in
`.grass`, compiled to a native executable, run on the machine. No
interactive dialog, no policy file, no ownership inference, no package
manager, no LSP. Those come after Hello World actually runs — that is
the whole point of v0.

```grass
fn main() {
    print("Hello, Grass")
}
```

The v0 grammar is exactly this shape — one function, `main`, with
one or more `print` statements, each printing any string literal
(`print("Hi")`, several prints, and a trailing `;` all compile).
Anything else is a clean diagnostic, not a crash. An earlier version
of these docs said "only this exact program compiles"; that was
wrong, the parser was right (audit F4), and the docs are fixed here.

## Architecture

```
Programmer
    |
    |  hello.grass (Python-inspired syntax)
    v
GO  ·  grass CLI            cmd/grass/        (Go 1.27)
    |  run / build / check / version
    |  finds grassc, renders diagnostics, runs the binary
    |  invokes grassc as a subprocess:
    |    grassc compile <file> -o <out> --diagnostics-json
    v
RUST · grassc               compiler/         (Rust 1.100.1)
    |  lexer -> parser -> AST -> typecheck stub -> Grass IR
    |  Cranelift codegen -> object file -> link with `cc`
    v
Native executable (puts "Hello, Grass")
```

Two rules hold the design together:

1. **Go is the shell, Rust is the brain.** The CLI never parses Grass
   code. All language intelligence lives in `grassc`.
2. **No service, no daemon.** Go calls `grassc` as a plain subprocess
   once per compile. There is no HTTP, no gRPC, no background process
   to keep alive — that matters on a phone.

## Backend: Cranelift (MVP), LLVM later

The v0 backend is **Cranelift**: pure Rust, no system library to
install, supports AArch64 and x86_64, compiles fast, and produces a
~15–25 MB compiler binary. Its code is ~1.5–2x slower than LLVM `-O2`,
but it compiles 5–10x faster — the right trade for a first version on
a phone.

**LLVM is a later opt-in backend** (`--backend=llvm`, not yet built),
not a v0 dependency. v0 must not require LLVM, inkwell, or any system
library beyond a C compiler used as the linker.

## Termux is a first-class target

Grass must be buildable, usable, and debuggable from a mobile
terminal. Target: **Android AArch64 via Termux, no root, no Docker**.
Android uses **Bionic libc, not glibc**, so binaries are built for
`aarch64-linux-android` and linked with the Termux C compiler
(`cc` = clang). Nothing in this repo hardcodes `/usr/bin` paths or
assumes glibc.

See [TERMUX.md](TERMUX.md) for the exact phone steps.

## Build & run

### On Linux x86_64 (this VM)

```bash
# Compiler (Rust). Keep jobs low: the VM has little RAM too.
CARGO_BUILD_JOBS=2 cargo build --release --manifest-path compiler/Cargo.toml

# CLI (Go). Go 1.27.4 lives in ~/workspace/.local/go on this VM.
export PATH="$HOME/workspace/.local/go/bin:$PATH"
(cd cmd/grass && go build -o grass .)

# Put grassc where grass can find it (next to the binary):
cp compiler/target/release/grassc cmd/grass/grassc

# Run it:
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

### On Termux (phone)

```bash
pkg install golang rust   # already done on zyel's phone, 9 Dec 2026
cd grass && ./scripts/build-termux.sh
```

That script builds both binaries, installs them to `$PREFIX/bin`,
and runs the Hello World. Full steps: [TERMUX.md](TERMUX.md).

## What the CLI does

| Command | What happens |
| --- | --- |
| `grass run <file>` | Compile to a temp dir, run the binary, stream its output, exit with its exit code. No binary left behind. |
| `grass build <file> [-o out]` | Compile to `out` (default: file name without `.grass`). Prints `Built <path>`. |
| `grass check <file>` | Compile to a temp dir and discard it. Prints `OK: <file> compiles` or diagnostics. |
| `grass version` | Versions of `grass` and of the `grassc` it found. |

`grassc` lookup order: `$GRASS_GRASSC` → next to the `grass` binary
→ on `PATH` → `../compiler/target/release/grassc` (fresh checkout) →
`./grassc`.

## What is deliberately NOT in v0

- Interactive compiler dialog / project policy file
- Ownership inference, borrow checking, RC fallback
- Package manager, modules, imports
- LSP / formatter / `grass test`
- Variables, functions other than `main`, control flow, arithmetic
- LLVM backend, optimisations (`opt-level = none` on purpose)

Each of those is a later version. If you are tempted to add one now,
re-read the sentence at the top: **one Hello World that actually runs
comes first.**

## Troubleshooting

- **`could not find 'grassc'`** — build the compiler first
  (`cargo build --release` in `compiler/`) and put `grassc` next to
  the `grass` binary or on `PATH`. `GRASS_GRASSC=/path/to/grassc`
  overrides the search.
- **A diagnostic with file + line** — that is the compiler working as
  designed. Fix the line it points at; v0 only accepts the grammar
  above (`fn main` + one or more `print("...")`).
- **Build killed halfway on Termux** — Android's phantom-process
  killer. Keep `CARGO_BUILD_JOBS=2`, stay in the Termux app while it
  builds (do not switch apps or lock the phone), and build on Wi-Fi.
- **Linker error (`cc` not found)** — install a C compiler:
  Termux `pkg install clang`; Linux `apt install gcc` / `build-essential`.
- **`rustup` on Termux** — does not work (`aarch64-linux-android` is
  not a supported rustup host). Use `pkg install rust`, which is
  Termux's own Bionic-linked build.

## Layout

```
grass/
├── README.md            this file
├── TERMUX.md            exact phone steps
├── BUILD-REPORT.md      what was actually verified, and how
├── examples/hello.grass  the one v0 program
├── cmd/grass/           Go CLI (module `grass`)
│   ├── go.mod
│   ├── main.go
│   └── main_test.go     CLI tests: temp-dir cleanup, `-o .o`, link failure
├── compiler/            Rust compiler core (crate `grassc`)
│   ├── Cargo.toml       (Cranelift 0.138, pinned by Cargo.lock)
│   ├── Cargo.lock
│   └── src/
│       ├── main.rs      CLI + orchestration (+ compile tests)
│       ├── lexer.rs     source text -> tokens (+ lexer tests)
│       ├── ast.rs       tokens -> AST (parser) (+ parser tests)
│       ├── ir.rs        AST -> Grass IR (+ typecheck stub)
│       ├── codegen.rs   Grass IR -> Cranelift -> object -> link
│       └── diag.rs      diagnostics (human + JSON)
└── scripts/
    ├── build-termux.sh  build + install + run on the phone
    └── test.sh          run the whole test suite (cargo test + go test)
```

## Tests

```bash
./scripts/test.sh
```

44 automated tests (33 Rust + 11 Go), run by that script:

- **Rust** (`compiler/src/`): parser/lexer unit tests, error paths
  (unterminated string, `print(42)`, wrong function, empty `main`,
  missing file, code after `main`, `fn print()` / `fn 42()` naming
  the actual token, empty `main` pointing at the closing brace),
  argument parsing (`--version`/`--help` only as the sole first
  argument, never after `compile`), and end-to-end compile tests —
  including `-o hello.o` producing a runnable executable and no
  intermediate object file left behind.
- **Go** (`cmd/grass/main_test.go`): `grass run` / `grass check`
  leave no temp dir behind on compile failure, on success, and when
  the built program exits non-zero (fake `grassc`); `grass build -o
  hello.o` works; a failed link never deletes a pre-existing `.o` file;
  the `grassc` lookup order (PATH beats a stale checkout, no
  debug fallback, `$GRASS_GRASSC` wins over all); and `grass version`
  rejecting extra arguments.

The suite exists because the v0.1 audit found real bugs (F1, F2, F3,
F5, I1) by reading code — each now has regression tests, so they cannot
come back silently. See `BUILD-REPORT.md` §8–§10 for the audit
follow-up.
