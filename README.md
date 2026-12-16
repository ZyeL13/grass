# Grass v1.0.6 — Memory safe. Developer sane. Touch grass.

> **Memory safe. Developer sane. Touch grass.**

Grass is a new programming language: Rust-level safety with Go-level
simplicity, Python-inspired syntax. Its identity is the **Interactive
Compiler** — *"a language that asks before it assumes."*

Repo: https://github.com/ZyeL13/grass — clone it, `cd grass`, and
`./scripts/build-termux.sh` (phone) or `./scripts/test.sh` (tests).

**v0.6 is the first version that frees memory.** v0.3 proved the
language can compose (functions), v0.4 gave it a type system
(`compiler/src/types.rs`, immutable-by-default variables), v0.5 put
arrays on the heap. v0.6 adds **ownership** (`compiler/src/borrow.rs`):
every array has exactly one owner, the compiler inserts the `free`
calls, and using an array after giving it away is a compile error —
Rust-style safety, inferred, with no annotations and no garbage
collector. **v0.7 is the first version that asks.** Where ownership
is genuinely ambiguous — an `if` value owned on one branch and
borrowed on the other — Grass presents the trade-off instead of
assuming: `--interactive` asks once and records the answer in
`grass.policy` next to the source, `--strict` refuses without a
policy, and the default auto mode picks the safe answer and states
its cost. Every strategy on offer is memory-safe; they differ only
in cost. Human confirmation never replaces the safety proof.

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

Variables are immutable by default (v0.4). `let x = ...` declares a
variable that cannot be assigned to afterwards; `let mut x = ...`
declares one that can. `x := ...` is the shorthand for `let mut`
(option A, decided 10 Dec 2026 — `:=` stays, as one of Grass's three
visual keepers). Assigning to an immutable variable is a compile
error, and it points at the exact assignment:

```grass
fn main() {
    let c = 42
    c = 43   // error: cannot assign to 'c': it is immutable
}
```

Arrays (v0.5) are homogeneous and heap-allocated. `len` is a builtin
keyword (it also measures strings). Indexing is bounds-checked: an
out-of-range index prints `grass: index 5 out of bounds (array length
3)` and exits with code 1 — it never reads arbitrary memory. An
immutable array's elements cannot change either; `:=` / `let mut`
arrays can be index-assigned.

Ownership (v0.6): every array has exactly one owner. `b := a`
*moves* the array — `a` is empty afterwards, and using it is a
compile error that names where the array went (`cannot use 'a': its
array was moved to 'b'`). Assigning `a` a new array revives it.
Looking at an array does not take it: `len(a)`, `a[0]`, `print(a)`,
and passing it to a function that only looks are *borrows*. Storing
a call result that may be the argument itself (`c := id(b)`) moves
it; an element (`row := m[0]`) is borrowed from its array, never
owned. Owned arrays are freed at the end of `main`, on reassignment,
each loop iteration for loop-declared arrays, and at statement end
for temporaries like `print([1, 2])`. Numbers, strings and booleans
still copy freely. Honest limits, stated not hidden (the full
list): elements of a dropped nested array are not freed yet (only
the outer block), and replacing an element leaks the old element;
a variable that owns on one branch and borrows on another is not
dropped; an `if` value mixing a moved variable with a borrowed
element is treated as borrowed, leaking the variable side;
recursive summaries assume the result may alias any parameter,
and may leak an untaken fresh argument. Boundary deep clones
(see limits below) are announced as `boundary-clone` decisions.
Each is a possible leak in rare cases, never a double-free or a
dangling pointer — and borrowed-element safety is load-bearing on
the nested-element leak, so nested freeing must re-audit every
borrowed-element case before it lands. See
`examples/ownership.grass`. (Audit round 4 found a use-after-free
in the first v0.6.0 version of this analysis; v0.6.1 fixes it —
BUILD-REPORT §17.)

```grass
fn sum_from(a, i) => if i >= len(a) { 0 } else { a[i] + sum_from(a, i + 1) }

fn main() {
    a := [5, 2, 8, 1]
    print(a)              // [5, 2, 8, 1]
    print(sum_from(a, 0)) // 16
    a[0] = 99
    print(a)              // [99, 2, 8, 1]
}
```

v1.0.0 is the stability promise: the grammar above is frozen,
what exists is tested (201 automated tests), and known limits are
leaks, stated below — never hidden unsoundness. `examples/sieve.grass`
is a whole program in the language. 1.x candidates: RC fallback,
maps, package manager, LSP, LLVM backend, JSON/HTTP arc.

Diagnostics & formatter (v0.10): errors show the source line
with a caret under the column. `grass fmt file.grass` reindents by
brace depth (4 spaces), trims trailing space, collapses blank
lines; `grass fmt --check` verifies without writing. Line content
is otherwise untouched.

Block functions (v0.9): `fn name(params) { ... return expr }`
alongside one-line `=>` bodies. Every path must return (checked),
parameters are mutable, owned locals drop at the return after the
value is stored, and return provenance joins into the same summary
machinery as expression bodies. See `examples/blockfn.grass`.

Collections QoL (v0.8): `push(a, v)` returns a grown copy —
write `a = push(a, v)`; the original keeps its owner, so borrowers
stay valid. Exact-size allocation, no capacity header: building by
repeated push copies O(n^2) words, stated here rather than hidden.
`for x in a { ... }` walks an array (x is a borrowed element),
`break`/`continue` work in both loops, and `&&`/`||` short-circuit
(`x != 0 && 10 / x > 1` is safe). See `examples/collections.grass`.

The dialog (v0.7): `b := if c { x } else { m[0] }` is owned on one
branch and borrowed on the other. Three strategies, all safe:
**Flexible** (`clone`) copies the borrowed branch so `b` is fully
owned, at the cost of a copy; **Lightweight** (`leak`) treats `b`
as borrowed — no copy, but the owned branch may leak; **Fast**
(`reject`) refuses the program so you restructure. Auto mode picks
Lightweight and says so; `--interactive` asks and writes
`ambiguous-ownership = "..."` to `grass.policy`; `--strict` errors
until a policy exists. The compiler core (`grassc`) never prompts:
it reports decisions as JSON and the Go CLI renders the dialogue —
see `examples/dialog.grass`.

The v1.0 grammar is frozen as exactly this shape:

```text
program     := fn_def+
fn_def      := "fn" "main" "(" ")" "{" statement+ "}"
             | "fn" ident "(" [ident ("," ident)*] ")" ("=>" expr | "{" statement* "}")
statement   := declaration | assignment | index_assignment
             | if_stmt | while_stmt | for_stmt | "break" | "continue"
             | "return" expr
             | print_stmt
declaration := ident ":=" expr | "let" ["mut"] ident "=" expr
assignment  := ident "=" expr
index_assignment := ident "[" expr "]" "=" expr
if_stmt     := "if" expr "{" statement* "}" ["else" ("if" ... | "{" statement* "}")]
while_stmt  := "while" expr "{" statement* "}"
for_stmt    := "for" ident "in" expr "{" statement* "}"
print_stmt  := "print" "(" expr ")" [";"]
expr        := if_expr | or_expr
or_expr     := and_expr ("||" and_expr)*
and_expr    := comparison ("&&" comparison)*
if_expr     := "if" expr "{" expr "}" "else" ("if" ... | "{" expr "}")
comparison  := additive (("==" | "!=" | "<" | "<=" | ">" | ">=") additive)?
additive    := multiplicative (("+" | "-") multiplicative)*
multiplicative := unary (("*" | "/" | "%") unary)*
unary       := "-" unary | postfix
postfix     := primary ("[" expr "]")*
primary     := number | string | "true" | "false" | ident | call
             | array_literal | "len" "(" expr ")"
             | "push" "(" expr "," expr ")" | "(" expr ")"
array_literal := "[" [expr ("," expr)*] "]"
call        := ident "(" [expr ("," expr)*] ")"
```

Values are 64-bit integers, strings, booleans, and arrays of those
(nested arrays work; printing them does not — print the elements).
Anything else is a clean diagnostic, not a crash. Deliberate v1.0
limits (each with a diagnostic, never a silent miscompile): no
string or array comparison, no string indexing, no chained
comparisons (`a < b < c`), no type annotations, division or
remainder by zero traps at runtime, integer overflow wraps
silently, nested array elements are not freed yet (only the outer block;
borrowed-element safety depends on this), and a value whose
provenance is not proven owned-fresh on all paths — borrowed
from a fresh temporary, exactly aliasing a dropping local, a
borrowed element contained in a container/call/push/index-assign
result (`[a[0]]`, `wrap(a[0])`, `push(a, v)`), or a recursive
result that may be an element of a fresh argument — whose type is not
proven concrete leaks instead of dangling: declared as a
`declared-leak` decision and honoured (the container really
leaks, temporary frees are stripped, and local drops that
would free the leaked value are suppressed; audit
SEC7-4/SA8-2/SA9-3/SEC10-1). Where such a value's type is proven (by
the value, its elements, or the assignment target — never by an
unrelated call argument, audit SA10-1), the
compiler deep-copies it at the ownership boundary instead —
return, store, call argument, index-assign, push value, and
container element are all boundaries, with no shape
exceptions; when that copy changes observable aliasing
(writes through the copy do not alias the original) it is
announced as a `boundary-clone` decision, never silent
(audit SA8-4/SEC9-5, rounds 9-10; direct borrowing such as
`row := m[0]` still aliases truthfully, containment clones).
A recursive function whose result may
alias several parameters may leak an untaken fresh argument;
that limit is stated here rather than cloned around, because
cloning would break move semantics. Type and
ownership errors point at the exact line *and* column; the message
always names the variable or operator involved.

## Architecture

```
Programmer
    |
    |  hello.grass (Python-inspired syntax)
    v
GO  ·  grass CLI            cmd/grass/        (Go 1.27)
    |  run / build / check / fmt / version
    |  finds grassc, renders diagnostics, runs the binary
    |  invokes grassc as a subprocess:
    |    grassc compile <file> -o <out> --diagnostics-json
    v
RUST · grassc               compiler/         (Rust 1.100.1)
    |  lexer -> parser -> AST -> types (HIR) -> borrow -> IR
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
| `grass fmt [--check] <file>` | Conservative formatter (reindent, trim, collapse blank lines); `--check` verifies without writing. |

`run` / `build` / `check` accept `--interactive` (ask about
ambiguous ownership, record the answer in `grass.policy`) and
`--strict` (refuse ambiguous ownership without a policy).

`grassc` lookup order: `$GRASS_GRASSC` → next to the `grass` binary
→ on `PATH` → `../compiler/target/release/grassc` (fresh checkout) →
`./grassc`.

## What is deliberately NOT in v1.0 (1.x candidates)

- RC fallback, user-facing `clone()`, freeing nested array elements
- More decision kinds (v0.7 asks about ambiguous ownership only)
- Package manager, modules, imports
- LSP / `grass test`
- Type annotations, custom types,
  string/array comparison, string indexing, maps,
  `main:` as an entry point (`fn main()` stays)
- LLVM backend, codegen optimisations (Cranelift `opt_level = none` on purpose; the compiler's own Cargo release profile is `opt-level = 2`)

Each of those is a later version. The v0.7 scope was chosen by zyel
on 13 Dec 2026: the interactive dialog + policy file, on top of the
v0.6 ownership foundation. The wider "Grass
Native Expression v0" proposal (`=>` function bodies, `type`
declarations, `|>` pipelines, `?` error propagation, `match`) is a
roadmap, not one version — see `ROADMAP.md` and `BUILD-REPORT.md`
§12–§17.

## Troubleshooting

- **`could not find 'grassc'`** — build the compiler first
  (`cargo build --release` in `compiler/`) and put `grassc` next to
  the `grass` binary or on `PATH`. `GRASS_GRASSC=/path/to/grassc`
  overrides the search.
- **A diagnostic with file + line + column** — that is the compiler
  working as designed. Fix the exact token it points at; Grass only
  accepts the grammar above. The message always names the variable or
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
├── examples/letmut.grass  the v0.4 proof program (let / let mut / :=)
├── examples/arrays.grass  the v0.5 proof program (arrays + bubble sort)
├── examples/ownership.grass  the v0.6 proof program (moves, borrows, drops)
├── examples/dialog.grass  the v0.7 proof program (asks before it assumes)
├── examples/collections.grass  the v0.8 proof program (push/for/logic)
├── examples/blockfn.grass  the v0.9 proof program (block functions)
├── examples/sieve.grass  the v1.0 proof program (sieve + stats)
├── ROADMAP.md           pipeline architecture + version plan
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
│       ├── types.rs     AST -> typecheck + HIR (inference, let/mut)
│       ├── borrow.rs    HIR -> ownership analysis (moves, drops)
│       ├── ir.rs        HIR -> Grass IR (slots + lowering)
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

201 automated tests (180 Rust + 21 Go), run by that script (which builds the release `grassc` first, so no Go test silently skips):

- **Rust** (`compiler/src/`): parser/lexer unit tests (including
  operator/keyword lexing, precedence, `else if` chains, if
  expressions, chained-comparison rejection, `=>` lexing, function
  definitions, forward references, recursion, duplicate functions
  and parameters, `let`/`mut` lexing and parsing, `:=` as the mutable
  shorthand, accurate declaration columns), error paths
  (unterminated string, wrong function, empty `main`, missing file,
  code after `main`, `fn print()` / `fn 42()` naming the actual token,
  empty `main` pointing at the closing brace), argument parsing
  (`--version`/`--help` only as the sole first argument, never after
  `compile`), type errors (undeclared variable, redeclaration,
  assignment type mismatch, string arithmetic, non-boolean condition,
  mismatched `if` branches, string equality, wrong argument type,
  wrong argument count, calling an undefined function, calling
  `main`, assigning to an immutable `let` variable, redeclaring an
  immutable variable), accurate error columns (`square("a")` points
  at the call, not at column 1), and end-to-end compile tests —
  FizzBuzz output for 1..15 exactly, arithmetic + if-expression
  output, Fibonacci (recursion, `fib(10) = 55`), forward references
  and mutual recursion (`even`/`odd`), `id` used with a number, a
  string, and true/false in one program, `let mut` and `:=` both
  assignable while `let` is not (`examples/letmut.grass` prints 2,
  20, 42), arrays end to end (literal, print, `len`, index,
  index-assign, bubble sort, nested arrays, empty array, `first` at
  two element types in one program), bounds errors as messages with
  exit code 1 (positive and negative index), array type errors
  (mixed elements, indexing a string or a number, `len` of a number,
  index-assigning an immutable array, array equality, printing a
  nested array), inference soundness (infinite type refused; a
  caller defined before its callee is still type-checked against
  what the callee demands), ownership (move and revive, use-after-move
  naming the new owner at the exact column, borrow vs move through
  `id`, borrowed elements surviving reassignment, `wrap` consuming
  its argument, loop declarations dropping the previous iteration,
  temporaries freed, recursive results aliasing their argument,
  maybe-moved in a branch, declared-in-branch used after, moving
  twice into one literal, index-assigning a moved array, numbers
  still copying), audit-round regressions written test-first
  (rounds 6-10: provenance/join/temp discipline, stored push over
  fresh bases, declared leaks honoured, silent-leak shapes under
  a memory cap, decision reporting, boundary risk markers
  propagated through containers/calls/push/index, contained
  borrowed elements, mention-only markers, borrowing-position
  temporaries), deterministic
  fuzzing (6,000 cases, compiler must never panic), property
  ownership sentinels (23 shapes), golden diagnostics, a `while`
  condition
  that is itself an
  `if` value
  (re-evaluated every iteration), `-o hello.o` producing a runnable
  executable, and no intermediate object file left behind.
- **Go** (`cmd/grass/main_test.go`): `grass run` / `grass check`
  leave no temp dir behind on compile failure, on success, and when
  the built program exits non-zero (fake `grassc`); `grass build -o
  hello.o` works; a failed link never deletes a pre-existing `.o` file;
  the `grassc` lookup order (PATH beats a stale checkout, no
  debug fallback, `$GRASS_GRASSC` wins over all); `grass version`
  rejecting extra arguments; the interactive dialog disclosing
  the clone fallback and reporting the downgrade on later runs;
  dangling `grass.policy` symlinks erroring; decision notes
  (declared-leak guidance, boundary-clone announcement) staying
  honest; interactive EOF not suppressing later decision notes
  and answered dialogs not duplicating them; and a directory
  `$GRASS_GRASSC` rejected clearly.

The suite exists because the v0.1 audit found real bugs (F1, F2, F3,
F5, I1) by reading code — each now has regression tests, so they cannot
come back silently. See `BUILD-REPORT.md` §8–§28 for the audit
follow-up and the v0.2–v1.0.6 build records, including the
round 4–10 ownership audits (each REJECT fixed test-first).
