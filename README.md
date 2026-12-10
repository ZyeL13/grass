# Grass v0.3.0 — Functions

> **Memory safe. Developer sane. Touch grass.**

Grass is a new programming language: Rust-level safety with Go-level
simplicity, Python-inspired syntax. Its identity is the **Interactive
Compiler** — *"a language that asks before it assumes."*

Repo: https://github.com/ZyeL13/grass — clone it, `cd grass`, and
`./scripts/build-termux.sh` (phone) or `./scripts/test.sh` (tests).

**v0.3 is the first version that can be organised.** v0.2 proved the
language can compute (FizzBuzz). v0.3 adds functions — untyped, with
`=>` expression bodies — so a program can be split into named pieces:
`examples/fib.grass` computes Fibonacci recursively, and
`examples/functions.grass` shows everyday helpers. No interactive
dialog, no policy file, no ownership inference, no package manager,
no LSP. Those come later — v0.3 is about the language being able to
*compose*, not about it reasoning over memory yet.

```grass
fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }

fn main() {
    print(fib(10))   // 55
}
```

Functions have no type annotations: the compiler **infers** their
types. A parameter's type is pinned down by the body and by the call
sites — `x * x` forces `x` to be a number, `f(42)` forces `f`'s
parameter to be a number. A parameter nothing constrains stays
flexible: `fn id(x) => x` works with a number, a string, or
true/false, and each call's type comes from its own argument. What
the body pins down, every call must respect — `square("a")` is a
compile error, not a crash at runtime.

The v0.3 grammar is exactly this shape:

```text
program     := fn_def+
fn_def      := "fn" "main" "(" ")" "{" statement+ "}"
             | "fn" ident "(" [ident ("," ident)*] ")" "=>" expr
statement   := declaration | assignment | if_stmt | while_stmt | print_stmt
declaration := ident ":=" expr
assignment  := ident "=" expr
if_stmt     := "if" expr "{" statement* "}" ["else" ("if" ... | "{" statement* "}")]
while_stmt  := "while" expr "{" statement* "}"
print_stmt  := "print" "(" expr ")" [";"]
expr        := if_expr | comparison
if_expr     := "if" expr "{" expr "}" "else" ("if" ... | "{" expr "}")
comparison  := additive (("==" | "!=" | "<" | "<=" | ">" | ">=") additive)?
additive    := multiplicative (("+" | "-") multiplicative)*
multiplicative := unary (("*" | "/" | "%") unary)*
unary       := "-" unary | primary
primary     := number | string | "true" | "false" | ident | call | "(" expr ")"
call        := ident "(" [expr ("," expr)*] ")"
```

Values are 64-bit integers, strings, and booleans. Anything else is a
clean diagnostic, not a crash. Deliberate v0.3 limits (each with a
diagnostic, never a silent miscompile): no `&&`/`||`, no `break`,
no string comparison, no chained comparisons (`a < b < c`), no type
annotations, no block-bodied functions (only `main` has a block),
division or remainder by zero traps at runtime, and type errors point
at the line (column 1) because the AST carries lines, not columns.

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
    |  lexer -> parser -> AST -> typecheck -> Grass IR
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

## What is deliberately NOT in v0.3

- Interactive compiler dialog / project policy file
- Ownership inference, borrow checking, RC fallback
- Package manager, modules, imports
- LSP / formatter / `grass test`
- Type annotations, block-bodied functions, custom types, `&&`/`||`,
  `break`, string comparison, `main:` as an entry point
  (`fn main()` stays)
- LLVM backend, optimisations (`opt-level = none` on purpose)

Each of those is a later version. The v0.3 scope was chosen by zyel
on 10 Dec 2026: functions first, **untyped** — `fn name(params) =>
expr`, no annotations, types inferred. The wider "Grass Native
Expression v0" proposal (`=>` function bodies, `type` declarations,
`|>` pipelines, `?` error propagation, `match`) is a roadmap for
v0.3–v0.5, not one version — see `BUILD-REPORT.md` §12–§13.

## Troubleshooting

- **`could not find 'grassc'`** — build the compiler first
  (`cargo build --release` in `compiler/`) and put `grassc` next to
  the `grass` binary or on `PATH`. `GRASS_GRASSC=/path/to/grassc`
  overrides the search.
- **A diagnostic with file + line** — that is the compiler working as
  designed. Fix the line it points at; v0.3 only accepts the grammar
  above. Type errors point at the line with column 1 (the AST carries
  lines, not columns); the message always names the variable or
  operator involved.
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
├── examples/hello.grass  the v0 program
├── examples/fizzbuzz.grass  the v0.2 proof program
├── examples/calc.grass   arithmetic + if-as-a-value demo
├── examples/fib.grass    the v0.3 proof program (recursion + inference)
├── examples/functions.grass  everyday untyped functions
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
│       ├── ir.rs        AST -> typecheck -> Grass IR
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

83 automated tests (72 Rust + 11 Go), run by that script:

- **Rust** (`compiler/src/`): parser/lexer unit tests (including
  operator/keyword lexing, precedence, `else if` chains, if
  expressions, chained-comparison rejection, `=>` lexing, function
  definitions, forward references, recursion, duplicate functions
  and parameters), error paths (unterminated string, wrong function,
  empty `main`, missing file, code after `main`, `fn print()` /
  `fn 42()` naming the actual token, empty `main` pointing at the
  closing brace), argument parsing (`--version`/`--help` only as the
  sole first argument, never after `compile`), type errors
  (undeclared variable, redeclaration, assignment type mismatch,
  string arithmetic, non-boolean condition, mismatched `if`
  branches, string equality, wrong argument type, wrong argument
  count, calling an undefined function, calling `main`), and
  end-to-end compile tests — FizzBuzz output for 1..15 exactly,
  arithmetic + if-expression output, Fibonacci (recursion, `fib(10)
  = 55`), forward references and mutual recursion (`even`/`odd`),
  `id` used with a number, a string, and true/false in one program,
  a `while` condition that is itself an `if` value (re-evaluated
  every iteration), `-o hello.o` producing a runnable executable,
  and no intermediate object file left behind.
- **Go** (`cmd/grass/main_test.go`): `grass run` / `grass check`
  leave no temp dir behind on compile failure, on success, and when
  the built program exits non-zero (fake `grassc`); `grass build -o
  hello.o` works; a failed link never deletes a pre-existing `.o` file;
  the `grassc` lookup order (PATH beats a stale checkout, no
  debug fallback, `$GRASS_GRASSC` wins over all); and `grass version`
  rejecting extra arguments.

The suite exists because the v0.1 audit found real bugs (F1, F2, F3,
F5, I1) by reading code — each now has regression tests, so they cannot
come back silently. See `BUILD-REPORT.md` §8–§13 for the audit
follow-up and the v0.2/v0.3 build records.
