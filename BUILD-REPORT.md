# Grass v0.1 — Build Report

Built 9 Dec 2026 in this VM (x86_64 Linux). **Termux (phone) run is NOT
claimed here** — only VM success plus the cross-checks in §4. The phone
run is zyel's next step (§5).

## 1. Environment (VM)

| Tool | Version | Where |
| --- | --- | --- |
| rustc / cargo | 1.100.1 (20ddd0171 / 3acc79c0c) | `~/.cargo/bin` |
| C compiler (`cc`) | gcc 13.3.0 (Ubuntu) | system |
| Go | **1.27.4 linux/amd64, installed for this build** | `~/workspace/.local/go` |
| clang / LLVM | not present on the VM (not needed — Cranelift backend) | — |

Go was downloaded from go.dev (`go1.27.4.linux-amd64.tar.gz`, 68 MB)
and its SHA-256 verified against the official checksum file before
extracting:

```text
7226736c2339719cda28fbf3a54d71aa63bcefe376e98cef00034268dab24840
```

Note: go.dev's "latest" at build time was already 1.27.5; 1.27.4 was
kept deliberately to match the phone's `go1.27.4 android/arm64`.

## 2. Exact commands run (VM)

```bash
# 1. Rust compiler
export PATH="$HOME/.cargo/bin:$PATH"
cd ~/workspace/grass/compiler
CARGO_BUILD_JOBS=2 cargo build --release

# 2. Go CLI
export PATH="$HOME/workspace/.local/go/bin:$PATH"
cd ~/workspace/grass/cmd/grass
go vet ./...
go build -o grass .

# 3. Put grassc where grass finds it (next to the binary)
cp ../compiler/target/release/grassc ./grassc
```

## 3. Test results (VM, all PASS)

| # | Check | Command | Result |
| --- | --- | --- | --- |
| 1 | `cargo build --release` | see §2 | **PASS** — `grassc 0.1.0`, 6.0 MB, zero warnings after cleanup |
| 2 | `go build` + `go vet` | see §2 | **PASS** — `grass 0.1.0`, 4.2 MB, `go vet` clean, `gofmt` clean |
| 3 | `grassc` direct | `grassc compile examples/hello.grass -o /tmp/hello-direct --diagnostics-json` | **PASS** — prints `{"diagnostics":[]}`, exit 0; binary prints `Hello, Grass`, exit 0 |
| 4 | `grass run` | `grass run examples/hello.grass` | **PASS** — prints exactly `Hello, Grass`, exit 0 |
| 5 | `grass build` | `grass build examples/hello.grass -o /tmp/hello-grass` then run it | **PASS** — `Built /tmp/hello-grass`; file is `ELF 64-bit LSB pie executable, x86-64`; prints `Hello, Grass`, exit 0 |
| 6 | `grass check` | `grass check examples/hello.grass` | **PASS** — `OK: examples/hello.grass compiles`, exit 0 |
| 7 | `grass version` | `grass version` | **PASS** — `grass 0.1.0` + `grassc 0.1.0` |
| 8 | `grass run` from another cwd | `cd /tmp && grass run ~/workspace/grass/examples/hello.grass` | **PASS** — `Hello, Grass`, exit 0 |
| 9 | `grass build` default `-o` | `grass build hello-default.grass` | **PASS** — `Built hello-default`, runs, prints `Hello, Grass` |
| 10 | Negative: unterminated string | `print("Hello, Grass)` | **PASS** — `/tmp/bad-quote.grass:2:11: error: unterminated string literal: missing closing quote (")`, exit 1, no panic |
| 11 | Negative: missing `}` | file ends after the print line | **PASS** — `...:2:25: error: expected '}' to close 'main' but found end of file`, exit 1 |
| 12 | Negative: `print(42)` | number instead of string | **PASS** — `...:2:11: error: print() in v0 takes exactly one string literal, e.g. print("Hello, Grass")`, exit 1 |
| 13 | Negative: `fn other()` | wrong function name | **PASS** — `...:1:4: error: v0 only supports 'fn main' (found 'fn other')`, exit 1 |
| 14 | Negative: code after `main` | extra `print` after closing brace | **PASS** — `...:4:1: error: unexpected 'print' after the end of 'main'`, exit 1 |
| 15 | Negative: missing file | `grass run /tmp/does-not-exist.grass` | **PASS** — `...: error: could not read file: No such file or directory (os error 2)`, exit 1 |
| 16 | Human (non-JSON) diagnostics | `grassc compile bad-quote.grass -o x.out` (no flag) | **PASS** — same message as one `file:line:col: error: ...` line on stderr, exit 1 |

All negative tests were also run through `grass run` (not just
`grassc` directly): the Go CLI renders the JSON diagnostics as
human-readable lines on stderr and exits 1 in every case.

## 4. Portability cross-checks (VM only — NOT a phone run)

| Check | Command | Result |
| --- | --- | --- |
| Rust → Android target | `rustup target add aarch64-linux-android` then `CARGO_BUILD_JOBS=2 cargo check --target aarch64-linux-android` | **PASS** — `Finished dev profile`, exit 0. `grassc` (and all Cranelift crates) compile for `aarch64-linux-android`. This is a *check*, not a linked binary: the VM has no Android linker, so a full `--target` *build* was not attempted here. |
| Go → Android/arm64 | `GOOS=android GOARCH=arm64 go build -o /tmp/grass-android-arm64 .` | **PASS** — exit 0. Output is `ELF 64-bit LSB pie executable, ARM aarch64, dynamically linked, interpreter /system/bin/linker64` (Android's linker — correct for Bionic). |

What these checks do **not** prove: that the binaries run on the
phone. That needs the Termux run in §5.

## 5. Exact Termux commands for zyel

On the phone, in Termux, from the repo directory:

```bash
cd grass
./scripts/build-termux.sh
```

Expected last lines:

```text
Hello, Grass
== Done: Grass v0 works on this phone ==
```

If it fails, paste the **full** output back plus:

```bash
go version; rustc --version; cargo --version; free -h; nproc
```

Prerequisites are already installed on the phone (verified 9 Dec
2026): `go1.27.4 android/arm64`, `rustc/cargo 1.100.1`,
`clang/lld/llvm 21.1.8`, `make 4.4.1`, `git 2.56.1`.

## 6. Dependency / API surprises

Cranelift **0.138.1** (latest stable on crates.io at build time;
0.139.0-rc.1 was skipped as a pre-release). All five crates are
pinned by `compiler/Cargo.lock` (15 packages at 0.138.1). The
Cranelift API in 0.138 differs from older blog posts / examples in
four places — the code was fixed to match the installed crates, and
these are recorded here so nobody "fixes" them back:

1. `cranelift_native::builder()` returns an **ISA builder**, not an
   ISA: `Result<isa::Builder, &'static str>`. The ISA comes from
   `isa_builder.finish(flags)`, and `finish` itself returns
   `Result<Arc<dyn TargetIsa>, CodegenError>` (it is fallible).
   `builder_with_options(bool)` takes a bool, not flags.
2. `FunctionBuilder::ins().global_value(...)` no longer exists; the
   data-address instruction is now `symbol_value(...)`.
3. `FunctionBuilder::finalize()` now takes one argument:
   `builder.finalize(module.target_config())`.
4. `ObjectProduct::emit()` returns `Vec<u8>` (not a boxed slice).

Two small fixes made during verification, both in the compiler:

- `print(42)` first produced a misleading lexer error ("unexpected
  character '4'" while the message claimed digits were understood).
  Numbers are now a real token kind, so the parser reports the honest
  error: `print() in v0 takes exactly one string literal`.
- The first build had 3 dead-code warnings for fields kept for later
  versions (`FnDef.line`, `Stmt::Print.line`, `IrFunction.name`).
  They are now `#[allow(dead_code)]` with a comment saying why the
  field exists. Final release build has **zero warnings**.

## 7. Known limitations (v0, by design)

- Only the program in `examples/hello.grass` compiles. Everything
  else is a clean diagnostic, not a crash — see tests 10–15.
- `opt-level = none` and `codegen-units = 1` in the release profile:
  fast, low-RAM builds; generated code is unoptimised (irrelevant for
  one `puts` call). CORRECTION (audit round 4, S4): the Cargo release
  profile has actually been `opt-level = 2` since v0.1.1; `opt_level
  = none` is the Cranelift setting for generated code. The README
  line was fixed in v0.6.1.
- `compiler/target/` is 417 MB on this VM and is gitignored; it is
  not part of the deliverable. The phone will build its own.
- No git repo was created (plain directory, as instructed). If zyel
  wants it in git, `git init` + the included `.gitignore` covers
  `target/`, built binaries and `*.o`; `Cargo.lock` is deliberately
  **not** ignored.

## 8. Audit follow-up — v0.1.1 (9 Dec 2026, evening)

Independent audit of the v0.1 zip (`grass-v0.1-audit-2026-12-09_0_hlsc.md`,
verdict INCOMPLETE — no CRITICAL/HIGH findings, but the core R1–R4
checks could not be reproduced in the audit environment because it had
no Go/Rust toolchain). This section answers it. The phone run that the
audit could not observe had already succeeded by then (18:51 WIB,
10m 41s first build; baseline re-run 18:58 WIB finished in 0.38s —
incremental builds are fast, as predicted).

### F4 decision — the superset is intended, the docs were wrong

F4: the parser accepts any string literal, several `print` statements
and a trailing `;`, while the docs said "only hello.grass compiles".
**Decision: keep the parser, fix the docs.** A compiler that only
accepts one fixed string is a party trick, not a compiler; the general
shape costs nothing and is what the codegen loop already implements.
The precise v0 grammar is now documented in README, `grass --help`,
`grassc --help` and `compiler/src/ast.rs`:

```text
program   := "fn" "main" "(" ")" "{" statement+ "}"
statement := "print" "(" string ")" [";"]
```

### F1 fixed — temp dir leaked on failure / non-zero-exit paths (LOW)

`cmd/grass/main.go`: `compileOrDie` called `os.Exit(1)`, which skips
deferred calls, so the `defer os.RemoveAll(dir)` in `cmdRun`/`cmdCheck`
never ran on compile failure or when the built program exited
non-zero. Fix: no `os.Exit` anywhere except `main()` — commands return
an exit code, `compile` returns a bool, and every `defer` runs before
the process exits. Regression tests: `TestRunCleansTempDirOnCompile-
Failure`, `TestCheckCleansTempDirOnCompileFailure`,
`TestRunCleansTempDirOnNonZeroProgramExit` (fake `grassc` that builds
a program exiting 3), `TestRunCleansTempDirOnSuccess`.

### F2 fixed — `grass build -o <name>.o` deleted the executable (LOW)

`compiler/src/main.rs`: the object path was `<stem>.o` derived from the
output, then unconditionally deleted after linking — so `-o hello.o`
deleted the program it had just built, and a failed link deleted a
pre-existing user `<stem>.o`. Fix: the object file is now a unique
hidden temp file in the output directory (`.<stem>.grassc-<pid>-<nanos>-<n>.o`,
`object_path_for()`), never equal to the output, plus a defensive
guard that refuses to proceed if the paths ever collided. Verified
end-to-end: `-o hello.o` builds a runnable executable, and with
`CC=false` a pre-existing sentinel `hello.o` survives a failed link.
Regression tests: `build_to_dot_o_output_produces_runnable_executable`,
`build_leaves_no_intermediate_object`,
`object_path_never_equals_output` (Rust) and `TestBuildToDotO`,
`TestBuildPreservesPreexistingObjectOnLinkFailure` (Go).

Note for the record: on this VM's gcc the old code failed even
earlier — `cc` refuses `input file 'hello.o' is the same as output
file` — so the old `-o hello.o` never produced a working binary here
at all. The new code does.

### Automated test suite (new in 0.1.1)

```bash
./scripts/test.sh   # cargo test + go vet + go test
```

29 tests, all passing in this VM on 9 Dec 2026 (verified after the
fixes above): **23 Rust** (7 parser, 6 lexer, 10 compile/end-to-end
in `compiler/src/main.rs`) + **6 Go** (`cmd/grass/main_test.go`).
`gofmt` clean, `go vet` clean, `cargo clippy --all-targets`: no
warnings. Versions are now 0.1.1 in `grass --version`, `grassc
--version` and `compiler/Cargo.toml`.

### Verification after the fixes (VM, 9 Dec 2026)

| Check | Result |
| --- | --- |
| `./scripts/test.sh` | **PASS** — 23 Rust + 6 Go, `go vet` clean |
| `grass run examples/hello.grass` | **PASS** — `Hello, Grass`, exit 0 |
| `grass build -o /tmp/hello-grass-011`, run it | **PASS** — `Hello, Grass` |
| `grass build -o hello.o`, run `hello.o` | **PASS** — `Built hello.o`, prints `Hello, Grass` |
| Multi-print `print("Hi")` + `print("Bye");` | **PASS** — prints both lines (F4) |
| `CC=false` build with sentinel `hello.o` | **PASS** — exit 1, sentinel intact, no litter |
| `grass check`, `grass version` | **PASS** — `grass 0.1.1` / `grassc 0.1.1` |

### Open items (NOT fixed in 0.1.1 — deferred, not forgotten)

- **F3** (LOW): `grassc` lookup order in code differs from README
  (code checks `../compiler/target/debug/grassc` before `PATH`, which
  the README does not document). Harmless — installed pair still
  wins — but docs and code should be reconciled in a later pass.
- **F5** (LOW): misleading diagnostic when the function name is a
  keyword or number (`fn print()` reports the following token, not
  the name token); empty-`main` error points at 1:1 instead of the
  closing brace.
- **I1** (INFO): `grass version` ignores extra args; `grassc
  --version`/`--help` short-circuit even after `compile`.
- **I3** (INFO, audit-environment only): the audit VM had no toolchain
  and none of `~/workspace/.local/go`, `~/.cargo/bin`,
  `~/workspace/grass` existed there — the audit ran in a fresh VM
  instance, not the builder's. Nothing to fix in the repo; the phone
  run (18:51 WIB) and this VM's re-verification above are the
  evidence for R1–R4.

### What the phone still needs

0.1.1 is a new zip — the phone still runs 0.1.0 until the new zip is
installed and `./scripts/build-termux.sh` is run again. That rebuild
should take seconds (incremental; the 0.38s baseline re-run proves
it), then `grass run examples/hello.grass` must print `Hello, Grass`
and `grass version` must show 0.1.1 for both binaries.

## 9. Audit follow-up, round 2 — v0.1.2 (9 Dec 2026, evening)

F3 and F5 from the same audit, fixed after v0.1.1.

### F3 fixed — `grassc` lookup order: code now matches the docs (LOW)

The README already documented the order — `$GRASS_GRASSC` → next to
the `grass` binary → `PATH` → `../compiler/target/release/grassc` →
`./grassc` — with the rationale that an installed pair must win over
a stale checkout. The code did the opposite: it checked the checkout
release (and an undocumented debug build) *before* `PATH`.
**Decision: the docs were right, the code was wrong.** `findGrassc`
now implements the documented order exactly, and the debug fallback
is removed rather than documented: a debug build is a dev artifact
that must never silently shadow an installed compiler, and anyone who
really wants one can point `$GRASS_GRASSC` at it.
Regression tests: `TestFindGrasscPathBeatsCheckout`,
`TestFindGrasscDebugFallbackRemoved`,
`TestFindGrasscReleaseFallbackStillWorks`,
`TestFindGrasscEnvWinsOverAll` (fake `grassc` scripts with version
markers, run against the real built CLI).

### F5 fixed — misleading diagnostic for a bad function name (LOW)

`fn print()` used to report `expected a function name after 'fn' but
found '('`, and `fn 42()` the same — the message was built from the
token *after* the name token, which had already been consumed. The
parser now describes the name token itself (`describe_token`): `fn
print()` reports `found 'print'`, `fn 42()` reports `found number
'42'`, both at the name's position (1:4). The INFO part is fixed too:
the empty-`main` error used to point at 1:1; it now points at the
closing brace (2:1 for a two-line empty `main`), because the parser
remembers where the body was closed.
Regression tests: `rejects_keyword_as_function_name`,
`rejects_number_as_function_name`,
`empty_main_points_at_closing_brace` (parser unit tests).

### Verification after the fixes (VM, 9 Dec 2026)

| Check | Result |
| --- | --- |
| `./scripts/test.sh` | **PASS** — 36 tests: 26 Rust + 10 Go, `go vet` clean |
| `cargo clippy --all-targets`, `gofmt` | **PASS** — no warnings |
| `grass version` with PATH grassc + checkout grassc present | **PASS** — PATH marker shown (PATH wins) |
| `grass version` with only a debug grassc present | **PASS** — `grassc: not found` |
| `grass version` with only a release checkout grassc | **PASS** — found, version shown |
| `grass run` on `fn print()` / `fn 42()` / empty `main` | **PASS** — messages name `'print'` / `number '42'`; empty `main` at 2:1 |
| `grass run examples/hello.grass` | **PASS** — `Hello, Grass` |
| Versions | `grass 0.1.2` / `grassc 0.1.2` |

One flaky-looking data point, recorded honestly: in one full `go
test` run, `TestFindGrasscDebugFallbackRemoved` took 19.27s while
every other test took under a second; re-running it alone took
0.77s. No code path in that test can take 19s (it runs one `grass
version` against a fake layout), so this was environment slowness
(VM CPU throttling), not a test bug — but it is worth watching if it
ever repeats.

### Open items (after round 2)

- **I1** (INFO): `grass version` ignores extra args; `grassc
  --version`/`--help` short-circuit even after `compile`. Only the
  audit's informational item remains; F1–F5 are all fixed.
- **Phone**: 0.1.2 is on GitHub (`main`); the phone still runs 0.1.1
  until `git pull` + `./scripts/build-termux.sh` there.

## 10. Audit follow-up, round 3 — v0.1.3 (9 Dec 2026, evening)

I1, the last audit item, fixed the same evening as F3/F5.

### I1 fixed — arguments that were silently ignored (INFO)

Two cases, one rule: a command-line tool must never silently
ignore input it was given.

- `grass version` ignored extra arguments and exited 0. Now
  `cmdVersion` takes the extra args and rejects them (`'version'
  takes no arguments`, exit 2). `run`/`build`/`check` already
  validated their arg counts, so version was the only command with
  this hole.
- `grassc --version`/`--help` short-circuited anywhere in the
  argument list, so `grassc compile --version <file> -o <out>`
  exited 0 having compiled nothing. The arg parsing was extracted
  into a pure `parse_args` function: `--help`/`--version` are only
  special in first position, and only when alone (`grassc --version
  compile` is now also an error); anywhere else they are unknown
  options, like any other stray flag. The rest of the parsing —
  `compile`, `-o`, `--diagnostics-json`, positional input — is
  unchanged, including the exact stderr text for pre-existing
  errors.

Regression tests: `TestVersionRejectsExtraArgs` (Go, real built CLI)
plus 7 Rust unit tests on `parse_args` (`version_alone_is_a_
version_action`, `version_with_other_args_is_an_error`,
`version_after_compile_is_an_unknown_option`,
`help_after_compile_is_an_unknown_option`,
`compile_args_still_parse`, `no_args_is_an_error`, and the help
counterparts).

### Verification after the fix (VM, 9 Dec 2026)

| Check | Result |
| --- | --- |
| `./scripts/test.sh` | **PASS** — 44 tests: 33 Rust + 11 Go, `go vet` clean |
| `cargo clippy --all-targets`, `gofmt` | **PASS** — no warnings |
| `grass version extra` | **PASS** — exit 2, `'version' takes no arguments` |
| `grassc compile --version hello.grass -o out` | **PASS** — exit 2, `unknown option '--version'`, no output file |
| `grassc --version`, `grassc --help` | **PASS** — version printed / usage printed, exit 0 |
| `grassc compile`, `grass run`, `grass check` on hello | **PASS** — `Hello, Grass`, `OK: hello.grass compiles` |
| Versions | `grass 0.1.3` / `grassc 0.1.3` |

### Open items (after round 3)

- **None from the audit.** F1, F2, F3, F5, and I1 are all fixed;
  I3 was environment-only and needed no code change. The audit is
  closed. The next work is language features, not audit fixes.
- **Phone**: 0.1.3 is on GitHub (`main`); the phone runs 0.1.2
  until `git pull` + `./scripts/build-termux.sh` there.

## 11. Round-2 audit — verdict REJECT, N1 fixed (9 Dec 2026, evening)

A second independent audit of v0.1.2 (target `cac545d`) returned
**REJECT** on one blocking finding; everything else verified well.

### N1 (CRITICAL) — the Go CLI was never in the repo

The audit cloned fresh and found no `cmd/` at all: 15 files,
`git log --all -- cmd/grass` empty, `./scripts/test.sh` failing at
`cd cmd/grass` (exit 2), and the documented Termux build path
broken. F2/F5/F4 verified FIXED by execution (26/26 Rust tests,
clippy clean, no `unsafe`); F1/F3 NOT VERIFIED (their code is the
missing Go file); I1 noted as still present — that part was stale,
since I1 was already fixed in 0.1.3 after the audited commit.

**Root cause (builder's bug, not the audit's):** `.gitignore`
contained a bare `grass` line, meant to ignore the built binary.
A bare gitignore pattern matches any file *or directory* of that
name at any depth — so it matched the `cmd/grass/` directory
itself and silently ignored `main.go`, `go.mod`, and
`main_test.go` through every commit and snapshot push
(v0.1.1–v0.1.3). `git ls-files` listed 15 files; nobody checked
that `cmd/` was among them.

**Why the phone kept working:** the phone's `~/grass` came from
the v0.1.1 zip, so its `cmd/grass/` was an untracked, ignored
copy that `git pull` never touched. The phone was effectively
running a stale v0.1.1 Go CLI while `grassc` updated normally —
which also means the earlier "phone runs 0.1.2 / 0.1.3" notes were
wrong for the `grass` side. Honest correction, recorded here.

**Fix (no source changes — the Go code is the already-verified
v0.1.3):** `.gitignore` now ignores only the two exact binary
paths (`cmd/grass/grass`, `cmd/grass/grassc`), with a comment
explaining why a bare pattern must never come back; `cmd/grass/`
committed (local `7d56cc0`, remote snapshot `58fb2d3`, exec-bit fix
`10dc917`).

### Verification after the fix (VM, 9 Dec 2026)

| Check | Result |
| --- | --- |
| Fresh `git clone` from GitHub, `./scripts/test.sh` | **PASS** — 44 tests: 33 Rust + 11 Go, `go vet` clean (run from `~/workspace/grass-fresh`, not `/tmp` — `/tmp` is a 512M tmpfs and the debug Cranelift build exhausts it; the audit hit the same wall) |
| Fresh clone, release build, `grass version` | **PASS** — `grass 0.1.3` / `grassc 0.1.3` |
| Fresh clone, `grass run` / `grass check` | **PASS** — `Hello, Grass`, `OK: examples/hello.grass compiles` |
| Phone-state simulation (v0.1.1 zip + `git init` + reset to `2bf5d93`, then `git pull`) | **PASS** — pull succeeds with no extra steps: the stale `cmd/grass/` was ignored, so git overwrites it with the tracked files; afterwards `main.go` says 0.1.3 and `git status` is clean. No `rm -rf` needed on the phone. |

### Open items (after round 2)

- **None from either audit.** Round 1: F1, F2, F3, F5, I1 fixed.
  Round 2: N1 fixed, N2 resolved by the same fix (the claims are
  now reproducible from the repo). Both audits are closed.
- **Phone**: confirmed 0.1.3 (both binaries) 9 Dec 21:10 WIB —
  `git pull 2bf5d93..02b3347`, rebuild (Rust no-op 0.75s, Go CLI
  rebuilt), `grass version` shows 0.1.3/0.1.3. The "runs 0.1.2"
  state above was superseded by that pull.

## 12. v0.2 — FizzBuzz: variables, arithmetic, if/while (10 Dec 2026)

### Scope decision (zyel, 10 Dec 2026, 10:53 WIB)

Zyel picked **scope B + `:=` + if-expression, `fn main()` stays**,
from three offered sizes (A minimal: variables + arithmetic; B
FizzBuzz: + if/else, comparison, `while`; C: + functions & return).
Before choosing, he pasted a wider design proposal, "Grass Native
Expression v0" (`type` declarations, `fn ... -> T` with `=>`
expression bodies, `main:` block entry point, `:=`, if-expressions,
collections + `|>` pipelines with lambdas, `?` error propagation,
`match` with `Ok`/`Err`), naming `:=`, `=>`, `|>` as the three
keepers. That proposal is **not** one version — it is a roadmap of
roughly four versions, and forcing it into v0.2 would repeat the
v0 trap (building several languages before FizzBuzz runs). Mapping
agreed in the discussion:

- **v0.2 (this section):** `:=` + if-expression on top of scope B.
- **v0.3 (candidate):** functions + `=>` (`=>` only has a home once
  functions exist).
- **v0.4 (candidate):** `type` + annotations (needs a real type
  checker; v0.2's is minimal).
- **v0.5 (candidate):** `|>` + collections/lambdas, then `?` +
  `match` (both need Result/sum types underneath).

Two design tensions from the proposal, decided for v0.2:

- **`main:` vs `fn main()`** — the proposal replaces the entry point
  with a bare `main:` block, which would break v0.1's `hello.grass`.
  v0.2 keeps `fn main()`; `main:` is deferred, and if adopted later
  it should be an alternative entry point, not a silent break.
- **Braces vs indentation** — v0.1 uses `{}`; the proposal uses `:`
  + indent (Python-style). Indentation-sensitivity is a lexer-level
  decision (INDENT/DEDENT tokens), not a style choice, so v0.2 keeps
  `{}` and defers the indent question.

### What was built

- **Lexer** (`lexer.rs`): keywords `if`/`else`/`while`/`true`/
  `false`; operators `:=` `=` `==` `!=` `<` `<=` `>` `>=` `+` `-` `*`
  `/` `%`. A lone `:` or `!` is an error with a hint ("did you mean
  ':='?"). Numbers are real 64-bit integers now (v0 tokenised them
  only to reject them).
- **Parser + AST** (`ast.rs`): full v0.2 grammar (see README).
  Expressions are precedence-climbed (comparison < additive <
  multiplicative < unary < primary); `if` is both a statement and an
  expression, `else if` chains work in both forms; chained
  comparisons (`a < b < c`) are rejected, not silently misread as
  `(a < b) < c`.
- **Typecheck + IR** (`ir.rs`): the v0 stub became a real, minimal
  checker — types Int/Str/Bool, function-wide scope, redeclaration
  and use-before-declare are errors, assignment must match the
  declared type, arithmetic needs numbers, ordering needs numbers,
  `==`/`!=` need the same type and refuse strings, `if`/`while`
  conditions must be boolean, `if`-expression branches must match.
  One error at a time, with the variable or operator named. An
  `if` value lowers to a temporary slot + an `If` instruction; a
  `while` condition carries its own instruction list, because the
  condition is re-evaluated every iteration (a `while` condition
  that is itself an `if` value must be re-set each time around the
  loop — tested end to end).
- **Codegen** (`codegen.rs`): variables are Cranelift stack slots
  (i64 each; booleans are 0/1, strings are pointers to data
  objects). `print` of a number calls libc `printf("%lld\n", v)`;
  of a boolean selects between "true"/"false" strings and calls
  `puts`; of a string calls `puts` as before. String data objects
  are collected by content, so emission order does not matter.

### Micro-decisions made during the build (zyel's scope call covers
### the shape; these are the implementer's calls, recorded here)

- `=` reassignment is included: a `while` loop without it cannot
  advance its counter, so FizzBuzz needs it.
- No `&&`/`||`, no `break`/`continue`, no string comparison, no
  chained comparisons — each is a clean diagnostic, never a silent
  behaviour. They are v0.3+ candidates, not v0.2 omissions by
  accident.
- Division and remainder by zero **trap** (the CPU raises a fault).
  That is honest, documented behaviour — a crash, not a silent
  wrong answer. No check is inserted yet.
- An `if` value used as a comparison operand needs parentheses:
  `if (if a { 1 } else { 2 }) == 3 { ... }`. Without them the
  parser reads the inner `if` as the whole condition and then
  chokes on `==`. The grammar (`expr := if_expr | comparison`)
  says so precisely.
- Type errors point at the **line, column 1**: the AST carries
  lines, not columns. The message always names the variable or
  operator, so the line is enough to find it. Parser errors keep
  exact columns.
- `print(42)` is now valid (v0.1 rejected it). The old
  `error_print_number` test was replaced by `print_number_now_compiles`.

### Cranelift 0.138 API findings (for the next person who touches codegen)

- No `brz`: use `brif(cond, then, &[], else, &[])`.
- No `bint`: convert a boolean to i64 with `select(cond, 1, 0)`.
- `stack_load`/`stack_store` take the pointer type first:
  `stack_load(I64, I64, slot, 0)`, `stack_store(I64, value, slot, 0)`.
- Stack slots: `create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 0))`
  (not `create_stack_slot` / `Explicit`).
- `icmp_imm` is `icmp_imm_s` / `icmp_imm_u` in this version.
- Calling variadic `printf` with the fixed two-argument signature
  works — verified by the FizzBuzz end-to-end test on x86_64; it
  must be re-verified on the phone (AArch64 has no `%al` varargs
  quirk, so it is expected to work there too).

### Verification (VM, 10 Dec 2026)

| Check | Result |
| --- | --- |
| `./scripts/test.sh` | **PASS** — 65 tests: 54 Rust + 11 Go |
| `cargo clippy --all-targets` | **PASS** — 0 warnings (after removing a duplicated `ty()` helper, and annotating the kept-but-unread `line` fields) |
| `go vet`, `gofmt` | **PASS** — clean |
| Release build, `grass version` | **PASS** — `grass 0.2.0` / `grassc 0.2.0` |
| `grass run examples/fizzbuzz.grass` | **PASS** — `1 2 Fizz 4 Buzz Fizz 7 8 Fizz Buzz 11 Fizz 13 14 FizzBuzz` |
| `grass run examples/calc.grass` | **PASS** — `7 9 3 -7 seven false true` |
| `grass check examples/fizzbuzz.grass` | **PASS** — `OK: examples/fizzbuzz.grass compiles` |
| Type-error rendering via the Go CLI | **PASS** — `/tmp/bad.grass:2:1: error: variable 'y' is not declared (declare it first with 'y := ...')`, exit 1 |
| Portability | **PASS** — `cargo check --target aarch64-linux-android`; `GOOS=android GOARCH=arm64 go build` produces an ARM aarch64 PIE with interpreter `/system/bin/linker64` |

### Open items

- **Phone**: runs 0.1.3 (confirmed 9 Dec 21:10 WIB). Needs `git
  pull` + `./scripts/build-termux.sh` to get 0.2.0; expected to
  work the same way as the 0.1.3 pull (plain fast-forward), with the
  first Rust build taking ~15–20s (only the changed crates recompile)
  and the second run near-instant.
- **Next scope**: v0.3 is now DECIDED (see §13): functions first,
  untyped. The `main:` / indent questions stay open for a later
  version.

## 13. v0.3 — Functions: untyped, inferred, `=>` bodies (10 Dec 2026)

### Scope decision

Zyel chose on 10 Dec 2026, on his way home from work: **functions
first, untyped** (tapped option 11:31 WIB). The fork was typed vs
untyped vs block-bodied + `return`; he picked untyped. That makes
v0.3 the direct next step from his "Grass Native Expression v0"
proposal, minus the type annotations (`fn square(x: int) -> int`
becomes `fn square(x) => x * x`).

Syntax (implementer's call, stated to zyel for veto): `fn
name(params) => expr` — no colon, no type annotations, no block
body. The `:` in his proposal opened a block; with a one-line `=>`
body there is no block to open, so the colon is dropped and `=>`
itself separates signature from body. `main` stays block-bodied.
Functions may be defined before or after `main`; calls are
expressions; recursion is allowed.

### What was built

- **Lexer** (`lexer.rs`): `=>` is one token (`FatArrow`, not `=`
  then `>`), plus `,` for parameter/argument lists. A lone `:` and
  a lone `!` keep their v0.2 hints.
- **Parser/AST** (`ast.rs`): `Program` is now `main` plus zero or
  more functions; `FnDef` carries parameters and a body that is
  either a block (`main` only) or one expression (`=>`); `Expr::Call`
  for calls. Duplicate function names and duplicate parameters are
  parser errors; a block-bodied non-`main` function and a `=>`-bodied
  `main` are parser errors with the token named.
- **Typechecker** (`ir.rs`): the v0.2 direct checker became
  **unification inference**. Each parameter and return value starts
  as a fresh type variable; the body and the call sites constrain it
  (`x * x` forces `x` to be a number; `f(42)` forces `f`'s parameter
  to be a number). Checking order: signatures first, then each
  function body in definition order, then `main` — so by the time
  `main` is checked, every function's types are as pinned down as
  the program allows.
- **The `id` problem, found by a test, fixed by design** (not by
  weakening the test): the first inference pass made `fn id(x) =>
  x` monomorphic — `id(42)` pinned `x` to a number, so `id("hi")`
  failed. That is the opposite of what "untyped" means. The fix is
  per-call-site substitution: a parameter the body left unconstrained
  is NEVER bound at a call site; instead the call's result type is
  computed from that call's arguments (`id(42)` is a number,
  `id("hi")` is a string, same function). A parameter the body DID
  pin down still refuses the wrong type (`square("a")` is a compile
  error). Two parameters the body forced equal (e.g. `x == y`) still
  need matching arguments. `Unknown` never binds a variable, so an
  unknown value cannot erase information a later unification would
  provide. Where a type genuinely cannot be determined, the compiler
  says so: printing an unknown-typed value is an error (currently
  unreachable from `main`, because every value there is anchored by
  a literal through the call graph — noted honestly here, not
  claimed as a tested path).
- **IR** (`ir.rs`): `IrType::Unknown` added; `IrFunction` now carries
  its parameter slots and an optional return expression (`None` for
  `main`); `IrExpr::Call` added.
- **Codegen** (`codegen.rs`): every Grass function is one Cranelift
  function — all declared before any is defined (so recursion,
  mutual recursion, and forward references work), parameters stored
  into their slots at entry, calls are direct `call`s, `main` is the
  exported entry point returning 0. String collection now also
  covers return expressions.

### Micro-decisions (implementer's calls, within the chosen scope)

- `=` reassignment is unchanged from v0.2 (still needed for loops).
- No `&&`/`||`, no `break`, no string comparison, no chained
  comparisons — same as v0.2.
- No type annotations, no block-bodied functions, no `return`
  statement — the `=>` expression IS the body.
- A variable and a function may share a name (separate namespaces);
  `square := 1` then `square(2)` calls the function, `square` alone
  reads the variable. Documented, not hidden.
- `main` cannot be called (`'main' cannot be called`).
- Calling an undefined function names it and suggests the `fn`
  definition shape.
- Type errors still point at the line, column 1 (AST carries lines,
  not columns — same v0.2 limitation).

### Verification (VM, 10 Dec 2026)

| Check | Result |
|---|---|
| `cargo test` (Rust) | **72 passed** |
| `go vet` / `gofmt` | clean |
| `go test` (Go CLI) | **11 passed** |
| `./scripts/test.sh` | **PASS — 83 tests: 72 Rust + 11 Go** |
| `cargo clippy --all-targets` | **0 warnings** |
| Release build (`cargo build --release`) | `grassc v0.3.0` |
| `grass version` | `grass 0.3.0` / `grassc 0.3.0` |
| `grass run examples/fib.grass` | `55`, `610` (fib(10), fib(15)) |
| `grass run examples/functions.grass` | `49`, `42`, `true`, `false` |
| `grass run examples/fizzbuzz.grass` | FizzBuzz 1..15, unchanged |
| `grass check examples/fib.grass` | `OK: examples/fib.grass compiles` |
| Type error via CLI | `square("a")` → `argument to 'square' is a string but the function expects a number`, exit 1 |
| `cargo check --target aarch64-linux-android` | PASS |
| `GOOS=android GOARCH=arm64 go build` | PASS, ARM aarch64 PIE, `/system/bin/linker64` |

### Open items

- Fresh-clone verification from GitHub: **PASS** — cloned
  `https://github.com/ZyeL13/grass` at `7ec1fd4` into a fresh
  directory, `./scripts/test.sh` printed `== All tests passed ==`
  (72 Rust + 11 Go). The release build, `grass version`, fib /
  functions / fizzbuzz runs, and the `square("a")` type-error check
  in the table above were verified in the main repo (same tree, same
  commit content); they were not re-run inside the fresh clone.
- Phone run: zyel is on his way home from a night shift; the phone
  pull/build/test will happen when he is home and rested, not
  tonight.
- v0.4 scope: DECIDED 10 Dec 2026 (zyel) — types: split `types.rs`
  (HIR) + immutable-by-default `let`/`mut` + accurate error columns.
  See §14.
- `Unknown`-typed print is currently unreachable from `main` (see
  above); if functions ever gain statements (e.g. block bodies),
  that path becomes reachable and needs an end-to-end test.

## 14. v0.4 — Types: types.rs split, let/mut, accurate columns (10 Dec 2026)

### Scope decision

- v0.4 decided 10 Dec 2026 13:03 WIB (zyel, tapped option): type
  annotations — "Parkir dulu, v0.4 tetap types". The JSON/HTTP fetch
  + contract/tx verifier idea was parked the same day (dependency
  chain: collections → HTTP → JSON → verifier; signing stays behind
  preview + explicit yes).
- The one open question blocking the build, from ROADMAP.md: once
  `let` / `let mut` arrive, what happens to `:=`? Decided 10 Dec
  2026 18:31 WIB (zyel, tapped option): **OPTION A — `:=` stays and
  means `let mut`; `let x = ...` is immutable.** Zero breakage:
  `fizzbuzz.grass` uses `i := 1` then `i = i + 1`, and fib/functions
  only use fn params, so they are unaffected either way. Keeps `:=`
  as one of zyel's three keepers (`:=`, `=>`, `|>`).
- Ruled out: `:=` as immutable-`let` shorthand (breaks fizzbuzz,
  makes `:=` redundant). Also proposed and rejected the same evening:
  replacing `:=` with an emoticon (`:)` or `:(`) — technically
  doable, lexer-clean, but reads like a typo and tooling would not
  understand it; zyel tapped "Nggak jadi, := tetap".
- ROADMAP.md was written the same day (local commit 264e11b) and
  pushes with v0.4 (see the push record below).

### What was built

- **types.rs (new module, ~700 lines): the type system.** The
  Checker + unification inference moved out of `ir.rs` into
  `compiler/src/types.rs`, producing a HIR (Typed AST) — `HirExpr`,
  `HirStmt`, `HirBody`, `HirFunction`, `HirModule` — where every
  expression already carries its static type (`IrType`, also moved
  here and re-exported by `ir.rs`). `ir.rs` now only lowers HIR to
  the flat instruction IR (names → stack slots, `if`-value temp
  slots). `main.rs` pipeline is now lex → parse → `types::typecheck`
  → `ir::lower` → codegen.
- **let/mut, immutable by default.** Lexer: `let` and `mut` are now
  keywords. Parser: `let x = ...` (immutable), `let mut x = ...`
  (mutable), `x := ...` (mutable shorthand, option A). The checker
  tracks mutability per variable; assigning to an immutable variable
  is a compile error naming the declaration form and the mutable
  alternatives. Redeclaring an immutable variable says it is
  immutable; redeclaring a mutable one keeps the old message.
  Function parameters are recorded as immutable (fn bodies are
  single expressions, so nothing can assign to them anyway).
- **Accurate error columns.** Every AST node (`Expr`, `Stmt`,
  `FnDef`) now carries `line` and `column` (mechanical change:
  13 struct fields + 18 construction sites, verified by `git diff`
  + the test suite). The checker's `err()` takes both; type errors
  now point at the exact token — `square("a")` in
  `print(square("a"))` reports line 3, column 11 (was column 1 in
  v0.2/v0.3). Parser errors already used token columns; only the
  checker hardcoded column 1.
- **Example:** `examples/letmut.grass` — `:=`, `let mut`, and `let`
  in one program, printing `2`, `20`, `42`.

### Micro-decisions (implementer's calls, within the chosen scope)

- The HIR deliberately mirrors `IrExpr`'s shape (typed Int/Str/
  Bool/Var/Neg/Bin/If/Call). Some duplication is the price of a real
  phase boundary: HIR variables are still *named*, IR variables are
  *slotted*. This is normal compiler architecture (rustc's HIR vs
  MIR), not accidental duplication.
- `HirStmt::Decl.mutable` is kept even though lowering does not read
  it (slots do not care) — marked `#[allow(dead_code)]` with the
  reason: v0.5's borrow analysis will need to know which locals may
  change. `HirExpr::ty()` is kept honest by using it in lowering
  (the declared type comes from the HIR, not the lowered value).
- Lowering uses `expect("typechecker proved the variable exists")`
  for slot lookups: after a successful typecheck, a missing slot is
  an internal error by construction, not a user error. The old
  checker returned diagnostics for those paths; the new split cannot
  produce them.
- Assignment checks in order: existence → value's own errors →
  immutability → type unification. So `let x = 1; x = "hi"` reports
  immutability (the assignment itself is illegal), while a broken
  value still reports its own error first.
- No `&&`/`||`, no `break`, no string comparison, no chained
  comparisons — same as v0.3. No type annotations yet (v0.4 is
  `let`/`mut`, not `x: int`).

### Verification (VM, 10 Dec 2026)

| Check | Result |
|---|---|
| `cargo test` (Rust) | **82 passed** (was 72; +10 new) |
| `go vet` / `gofmt` | clean |
| `go test` (Go CLI) | **11 passed** |
| `./scripts/test.sh` | **PASS — 93 tests: 82 Rust + 11 Go** |
| `cargo clippy --all-targets` | **0 warnings** (2 fixed during build: unused `HirExpr::ty`, unread `HirStmt::Decl.mutable`) |
| Release build (`cargo build --release`) | `grassc v0.4.0` |
| `grass version` | `grass 0.4.0` / `grassc 0.4.0` (verified below) |
| `grass run examples/letmut.grass` | `2`, `20`, `42` |
| `grass run examples/fib.grass` | `55`, `610`, unchanged |
| `grass run examples/fizzbuzz.grass` | FizzBuzz 1..15, unchanged |
| Immutable error via CLI | `let x = 1; x = 2` → `cannot assign to 'x': it is immutable ...` at **3:5**, exit 1 |
| Accurate column via CLI | `square("a")` → `argument to 'square' is a string ...` at **3:11**, exit 1 |
| `cargo check --target aarch64-linux-android` | PASS |
| `GOOS=android GOARCH=arm64 go build` | PASS, ARM aarch64 PIE, `/system/bin/linker64` |

### Open items

- Fresh-clone verification from GitHub: **PASS** — cloned
  `https://github.com/ZyeL13/grass` at `4ea9a17` into a fresh
  directory, `./scripts/test.sh` printed `== All tests passed ==`
  (82 Rust + 11 Go). The release build, `grass version`, letmut /
  fib / fizzbuzz runs, and the immutable/column error checks in the
  table above were verified in the main repo (same tree, same commit
  content); they were not re-run inside the fresh clone.
- Push record: snapshot `8a2c9a98` (25 files, incl.
  `compiler/src/types.rs`, `examples/letmut.grass`, `ROADMAP.md`)
  + exec-bit fix `4ea9a17` (GitHub `main` head). Local `main` is
  `6ea95fc` (v0.4 code) plus this doc update (local only, rides the
  next snapshot push).
- Phone run: **confirmed 13 Dec 2026 ~10:33 WIB** — zyel pulled,
  rebuilt (25.69s), `grass version` showed 0.4.0/0.4.0 and letmut
  printed 2/20/42 on the phone.
- v0.5 scope was split by zyel on 13 Dec 2026: collections first
  (array + index + `len`), `borrow.rs` after the heap exists. See
  §15. `|>` + `?` + `match` sit after that.
- `Unknown`-typed print is still unreachable from `main` (see §13);
  if functions ever gain statements, that path becomes reachable and
  needs an end-to-end test.

## 15. v0.5 — Collections: arrays on the heap (13 Dec 2026)

### Scope decision

The ROADMAP had v0.5 as heap/collections + `borrow.rs` together.
Zyel split it on 13 Dec 2026 (tapped option, after confirming the
phone on 0.4.0): **collections first** (array + index + `len`),
`borrow.rs` after the heap exists to analyse. Built the same morning
while zyel slept after his night shift.

### What was built

- **Syntax**: array literals `[1, 2, 3]` (empty `[]` allowed,
  element type inferred from use), postfix indexing `a[0]` (binds
  tightest; `a[0][1]` nested), index assignment `a[0] = ...`
  (variables only), and the builtin `len(x)` — a keyword, so it can
  never be shadowed; it measures arrays and strings. `len` of a
  value whose type is not pinned yet treats it as an array, the same
  way indexing does.
- **Types**: `Ty::Array` / `IrType::Array` (recursive, so nested
  arrays typecheck). Homogeneous elements, proved by unification.
  Indexing pins a free variable to an array of a fresh element type,
  so `fn first(a) => a[0]` is polymorphic in the element type.
  Immutable arrays refuse element assignment, like immutable
  variables refuse assignment. String/array comparison, string
  indexing, `len` of a number, and printing nested or
  unknown-element arrays are compile errors with exact columns.
- **Inference soundness fix (the important one)**: v0.4 checked
  function bodies in definition order and a call never bound the
  callee's variables, so `fn f(x) => g(x)` + `fn g(y) => y * 2`
  accepted `f("hi")` and printed a string pointer times two
  (verified against the v0.4 binary before fixing: output
  `195594583687188`, exit 0). Harmless-ish with numbers; with arrays
  it would have been `a[0]` on a number — a segfault. v0.5 checks
  bodies callees-first in mutually-recursive groups (Tarjan SCCs of
  the call graph), generalizing each group after checking
  (Hindley-Milner): unpinned variables are quantified and freshened
  per call, pinned ones must match. The old ad-hoc per-call
  substitution is gone. An occurs check refuses infinite types
  (`fn f(a) => f([a])`). Regression tests pin both behaviours.
- **Codegen**: arrays are heap blocks `[length, elem0, ...]` (i64
  each) from `malloc`. Indexing and index-assignment are
  bounds-checked with one unsigned comparison (a negative index is
  a huge unsigned number); out of range calls a helper that prints
  `grass: index 5 out of bounds (array length 3)` to stdout and
  exits 1. `print` of an array emits `[elem, elem]` via a loop
  whose counter is a block parameter. libc imports (`malloc`,
  `strlen`, `putchar`, `exit`) and the bounds helper are declared
  only when the IR needs them, so Hello World carries none of it.
- **Example**: `examples/arrays.grass` (print, `len`, recursive sum,
  in-place bubble sort) prints `[5, 2, 8, 1, 9, 3]`, `6`, `28`,
  `[1, 2, 3, 5, 8, 9]`.

### Micro-decisions

- **Arrays leak in v0.5.** Nothing frees them; dropping arrives
  with `borrow.rs`. Stated in README, ROADMAP, and codegen docs —
  the cost is not hidden. `malloc` failure is likewise unchecked
  (same class as the documented div-by-zero trap).
- Bounds errors go to **stdout**, not stderr: same stream as
  `print`, so output before the error stays in order, and no
  platform `stderr` symbol import is needed on Bionic.
- `print([])` is a compile error (element type unknown) rather
  than printing `[]` by guessing; `print(len([]))` works.
- Cranelift 0.138 API notes: memory ops take `MemFlagsData::new()`
  (not `MemFlags::new()`), block-call arguments are
  `BlockArg::Value(v)`, and the immediate arithmetic builders are
  `imul_imm_s` / `iadd_imm_s` (the unsuffixed forms are deprecated).

### Verification (VM, 13 Dec 2026)

| Check | Result |
|---|---|
| `cargo test` (Rust) | **101 passed** (was 82; +19 new: 1 lexer, 5 parser, 13 end-to-end) |
| `go vet` / `gofmt` | clean |
| `go test` (Go CLI) | **11 passed** |
| `./scripts/test.sh` | **PASS — 112 tests: 101 Rust + 11 Go** |
| `cargo clippy --all-targets` | **0 warnings** |
| Release build (`cargo build --release`) | `grassc v0.5.0` |
| `grass version` | `grass 0.5.0` / `grassc 0.5.0` |
| `grass run examples/arrays.grass` | `[5, 2, 8, 1, 9, 3]`, `6`, `28`, `[1, 2, 3, 5, 8, 9]` |
| `grass run examples/fib.grass` | `55`, `610`, unchanged |
| Bounds error | `a[5]` → `grass: index 5 out of bounds (array length 3)`, exit 1; `a[-1] = 9` likewise |
| Type-hole regression | `f("hi")` → `argument to 'f' is a string but the function expects a number` at 3:19, exit 1 |
| `cargo check --target aarch64-linux-android` | PASS |
| `GOOS=android GOARCH=arm64 go build` | PASS, ARM aarch64 PIE, `/system/bin/linker64` |

### Open items

- Fresh-clone verification from GitHub: **PASS** — cloned
  `https://github.com/ZyeL13/grass` at `e018e393` into a fresh
  directory, `./scripts/test.sh` printed `== All tests passed ==`
  (101 Rust + 11 Go). The release build, `grass version`, arrays /
  fib runs, bounds-error and type-hole checks in the table above
  were verified in the main repo (same tree, same commit content);
  they were not re-run inside the fresh clone.
- Push record: snapshot `69225a97` (26 files, incl.
  `examples/arrays.grass`; carried local docs commit `7004520`
  content too) + exec-bit fix `e018e393` (GitHub `main` head).
  Local `main` is `0f2c5ab` (v0.5 code) plus this doc update
  (local only, rides the next snapshot push).
- Phone run: **confirmed** — phone runs 0.5.0 since 13 Dec 2026
  ~11:10 WIB (zyel pulled, rebuilt, `examples/arrays.grass` printed
  `[5, 2, 8, 1, 9, 3]`, `6`, `28`, `[1, 2, 3, 5, 8, 9]` on the phone).
- Next: `borrow.rs` + drop insertion (arrays stop leaking) — done
  in v0.6, §16 below.

## 16. v0.6 — Ownership: borrow.rs v1, moves and drops (13 Dec 2026)

### Scope decision

Zyel chose the scope on 13 Dec 2026 11:33 WIB (tapped option, on his
day off): **borrow.rs v1 — ownership + drop, arrays stop leaking**;
the interactive dialog later. Rationale recorded in ROADMAP: the
dialog needs real strategies to choose between, and those need the
ownership foundation first. (Same chat: `Cargo.toml`/`Cargo.lock`
cannot be renamed — fixed Cargo names; Grass's own future manifest
name is zyel's to choose.)

### What was built

New module `compiler/src/borrow.rs` (~900 lines), a pass between the
typechecker and lowering: HIR in, rewritten HIR out (drops and moves
explicit), or diagnostics. Grammar unchanged — ownership is analysis,
not syntax.

- **Move semantics.** Every array has one owner. `b := a` moves;
  using `a` afterwards is a compile error at the exact column naming
  the new owner (`cannot use 'a': its array was moved to 'b' ...`).
  Reassigning revives. Numbers/strings/booleans still copy.
- **Borrows.** `len(a)`, `a[0]`, `print(a)`, and arguments to
  functions that only look are borrows. An element (`row := m[0]`)
  is borrowed from its array, never owned, so reassigning `row`
  cannot free `m`'s element.
- **Function summaries.** Per parameter: borrow / consumed (stored
  in the result, `fn wrap(x) => [x]`) / may-return (`fn id(x) => x`)
  / both; per result: fresh / borrowed / aliases these parameters /
  alias-anything (the conservative seed for recursive groups).
  Computed callees-first over mutually-recursive groups (the
  typechecker's Tarjan grouping, now shared), widening to a fixpoint.
  So `print(id(b))` borrows `b` but `c := id(b)` moves it, and a
  recursive `grow(a, n)` that may return its argument moves the
  argument when the result is stored.
- **Drops.** Owned arrays are freed at the end of `main` (reverse
  declaration order), on reassignment (`drop_old`), each iteration
  for loop-body declarations, and at statement end for temporaries
  (`print([1, 2])`, `len([1, 2])`, condition temporaries each
  iteration). Moving nulls the source slot and `free(NULL)` is a
  no-op, so a drop is safe on every control-flow path — including
  move-in-one-branch, which is a maybe-moved error to *use* but
  never a double-free to drop.
- **Flow analysis.** Branch joins widen (live/moved → maybe-moved;
  owned/borrowed → ambiguous, not dropped); loops iterate to a
  fixpoint, diagnostics collected only on the final pass. A variable
  declared inside a branch/loop and used after is an error
  (`may not be initialized`) for arrays.
- **IR/codegen.** `IrExpr::MoveVar` (load + null slot),
  `IrInstr::Drop` / `NullSlot`, owned temporaries lowered to temp
  slots freed at statement/condition end (mark-scoped, so an inner
  construct never frees an enclosing temporary early), all slots
  created and zeroed at function entry (a drop before the first
  declaration frees NULL; a loop declaration no longer zeroes the
  previous pointer before dropping it), libc `free` declared only
  when the program drops something.
- **Example:** `examples/ownership.grass` — move, revive, borrow
  through `id`, move through `id`, borrowed element, 100k-iteration
  loop declaration, temporary.

### Bugs found by adversarial testing (all fixed before release)

1. **Recursive fresh argument freed early.** `grow([7], n - 1)`
   wrapped `[7]` as an owned temporary because the summary said the
   parameter was borrowed; the frame freed it before the caller used
   the returned pointer (garbage output). Fix: an argument the callee
   may return (`Returned` usage) is never an owned temporary; if the
   result is only borrowed, the call itself is the temporary.
2. **Provenance gated on resolved type.** Inside a polymorphic body
   `first(a) => a[0]` has element type Unknown, so the result looked
   non-array and the summary said "fresh" — the caller owned (and
   later freed) `m`'s element. Fix: provenance never gates on the
   resolved type; consumption effects gate on whether the variable
   actually holds an array.
3. **Fresh conflated with non-array.** `print(square(7))` wrapped
   the number 49 as an owned temporary and freed it (segfault). Fix:
   `RetProv::NonArray` is distinct from `Fresh`; the alias-result
   provenance seeds from the join identity, so `id(42)` stays a
   number.

### Honest v1 limits (leaks, never unsoundness)

- Elements of a dropped nested array are not freed (outer block
  only); replacing an element leaks the old element.
- A variable that owns on one branch and borrows on another
  (ambiguous) is not dropped.
- An `if` value fresh on one branch and a moved variable on the
  other leaks conservatively; recursive summaries assume the result
  may alias any parameter.
- No interactive dialog, no policy file, no RC, no `clone()` yet —
  where a trade-off exists, v1 picks the safe answer and states the
  cost here and in the README.

### Verification (VM, 13 Dec 2026)

| Check | Result |
|---|---|
| `cargo test` (Rust) | **114 passed** (was 101; +13 ownership end-to-end/error tests) |
| `go vet` / `gofmt` | clean |
| `go test` (Go CLI) | **11 passed** |
| `./scripts/test.sh` | **PASS — 125 tests: 114 Rust + 11 Go** |
| `cargo clippy --all-targets` | **0 warnings** |
| Release build | `grassc 0.6.0` |
| `grass version` | `grass 0.6.0` / `grassc 0.6.0` |
| `grass run examples/ownership.grass` | `[1, 2, 3]`, `[9, 9]`, `[1, 2, 3]` ×3, `[1, 2]`, `[3, 4]`, `4999950000`, `[7, 8, 9]` |
| `grass run examples/arrays.grass` | unchanged: `[5, 2, 8, 1, 9, 3]`, `6`, `28`, `[1, 2, 3, 5, 8, 9]` |
| Use-after-move | `cannot use 'a': its array was moved to 'b' ...` at 4:11, exit 1 |
| `cargo check --target aarch64-linux-android` | PASS |
| `GOOS=android GOARCH=arm64 go build` | PASS, ARM aarch64 PIE, `/system/bin/linker64` |

### Open items

- Fresh-clone verification from GitHub: **PASS** — cloned
  `https://github.com/ZyeL13/grass` at `2e3fddf4` into a fresh
  directory, `./scripts/test.sh` printed `== All tests passed ==`
  (114 Rust + 11 Go). The release build, `grass version`, example
  runs and Android checks in the table above were verified in the
  main repo (same tree, same commit content); they were not re-run
  inside the fresh clone.
- Push record: snapshot `84930270` (28 files, incl.
  `compiler/src/borrow.rs` + `examples/ownership.grass`; carried
  local docs commit `065f15c` content too) + exec-bit fix `2e3fddf4`
  (GitHub `main` head). Local `main` is `2d51244` (v0.6 code) plus
  this doc update (local only, rides the next snapshot push).
- Phone run: phone is on 0.5.0 (confirmed 13 Dec 2026); pull/build
  of v0.6 waits for zyel (day off today, morning shift Mon 14 Dec).
- Next scope undecided: interactive dialog + policy file, `push` /
  `for` QoL, or the parked JSON/HTTP/verifier arc.

## 17. v0.6.1 — Audit round-4 fix (13 Dec 2026)

Independent audit of v0.6.0 (target `2e3fddf4`), verdict **REJECT**.
Zyel chose the scope: fix everything — blocking, medium, and low.
Every finding below was re-verified by execution before fixing.

### Blocking

- **SEC-1 (HIGH, use-after-free).** `b := if c { x } else { m[0] }`
  joined a moved variable with a borrowed element and claimed
  ownership, so `b = [5]` freed `m`'s element while `m` stayed live
  (`print(m[0])` read the next allocation, `[777]`). The §16 claim
  "leaks, never unsoundness" was false for this case. Fix:
  `join_prov` with a `Borrowed` side now yields `Borrowed` (sources
  unioned) — the variable side leaks, the element is never freed
  by the borrower. Borrower sources are tracked per variable, and
  reassigning a source while a borrower exists leaks the old array
  instead of freeing it, so a borrower can never dangle (this also
  covers `x := first([a, b])` then `a = [9]`).
- **H1 (HIGH).** `fn eq(a, b) => a == b` accepted arrays/strings and
  pointer-compared them: the rejection inspected only the resolved
  type at body-check time. Fix: equality on an unpinned variable
  records a constraint that travels with generalization (including
  transitively through `fn wrap(x) => eq(x, x)`) and is checked at
  every call site and at the end of typechecking.

### Medium

- **M1.** Looking through an `if` value (`print(if c { a } else
  { b })`) falsely moved the branch variables. Branches now take
  the `if` value's own position.
- **M2.** Borrowed array literals (`len([a, b])`, `first([a, b])`,
  `print(id([a, b])[0])`) falsely moved their elements. Elements
  now borrow when the literal is borrowed; a stored literal still
  moves them. (First attempt double-freed `print(id([1, 2]))`: the
  fresh argument and the call result were both owned temporaries.
  `Pos::ReturnedBorrowed` separates the two.)
- **M3.** `c := grow([5], 0)` leaked: the recursive summary's
  `AliasAny` provenance seeded `Borrowed` and swallowed the fresh
  argument's ownership (audit measured 64 MB vs 11 MB RSS at 2M
  iterations). The join now seeds from the identity, so fresh
  arguments stay owned and variable arguments still move.

### Low / info

- **L1.** `a = pick(a)` leaked when the fresh branch ran. Reassign
  drop is now conditional (`DropOld`: free only if the pointer
  changed).
- **L2.** `-9223372036854775808` (i64::MIN) is now writable.
- **L3.** `grass run` of a signal-killed program exits 128+signal
  (132 for the division trap), not 255.
- **M1 (harness, open since round 3).** `scripts/test.sh` builds
  the release `grassc` itself and runs `go test -count=1`, so the
  five compiler-exercising Go tests can no longer skip silently
  behind an "All tests passed".
- **SEC-F2.** `malloc` NULL is checked: `grass: out of memory`,
  exit 1, never a dereference.
- **N3.** `grass --help extra` / `grass help extra` exit 2.
- **S4/S5/W3/SEC-F4.** README opt-level claim corrected (Cargo
  `opt-level = 2`; Cranelift `opt_level = none`), README honest
  limits completed, stale v0.4/v0.5 labels in usage and
  diagnostics updated, stale codegen comments fixed, integer
  overflow documented as wrapping (I3), and the load-bearing
  nested-element leak recorded where nested freeing would land
  (I2).

### Verification (VM, 13 Dec 2026)

| Check | Result |
|---|---|
| `cargo test` (Rust) | **121 passed** (was 114; +7 audit regressions) |
| `go test -count=1` (Go CLI) | **13 passed** (was 11; +2: help args, signal exit) |
| `./scripts/test.sh` | **PASS — 134 tests**, release `grassc` built by the script |
| `cargo clippy --all-targets` | **0 warnings** |
| `grass version` | `grass 0.6.1` / `grassc 0.6.1` |
| SEC-1 trigger | `print(m[0])` → `[1]` (was `[777]`) |
| H1 triggers | compile errors naming the comparison; numbers/bools still compare |
| Division trap via `grass run` | exit 132 (was 255) |
| `cargo check --target aarch64-linux-android` | PASS |

### Open items

- Pushed 13 Dec 2026: snapshot `cb1ac30f` + exec-bit fix
  `956700b2` on GitHub `main` (local commit `189d0c1`; the
  previously local-only `e355daa` docs content rode along).
  Fresh-clone verification PASS: cloned `956700b2` from GitHub,
  `./scripts/test.sh` exit 0 — 121 Rust tests, release `grassc`
  built by the script, 13 Go tests, `== All tests passed ==`.
  (Release build, version, example runs, signal-exit and Android
  checks were verified in the main repo, not inside the clone.)
- Phone run: phone is on 0.5.0; pull/build of v0.6.1 waits for
  zyel (morning shift Mon 14 Dec).

## 18. v0.7.0 — Interactive dialog + policy file (13 Dec 2026)

Scope chosen by zyel 13 Dec 17:33 WIB (over push/for QoL and the
parked JSON/HTTP arc). First version that asks.

Design: the decision point is ambiguous ownership — an `if` value
owned on one branch, borrowed on the other, in a storing position
(the SEC-1 shape). `borrow.rs` resolves it by policy/mode and
reports every decision; `grassc` never prompts. JSON success output
gained `"decisions":[{kind,line,column,chosen,source}]`; the Go CLI
renders the dialogue (Flexible/Lightweight/Fast, Enter = Lightweight),
writes `grass.policy` next to the source, and recompiles so the
recorded strategy is what gets built. Auto mode picks leak and
prints the cost; strict errors without a policy. Strategies:
leak (treat as borrowed), clone (shallow block copy via memcpy,
result owned), reject (diagnostic). Every strategy is memory-safe;
confirmation never replaces the proof. Unknown policy keys/values
are errors, never silently ignored. EOF at the prompt uses the safe
default for that run only and records nothing.

Implementation: `Mode`/`Strategy`/`Policy`/`Decision` in borrow.rs;
`HirExpr::Clone` -> `IrExpr::Clone` -> codegen malloc+memcpy with
the v0.6.1 OOM check; `HirExpr::If` gained its span for decision
reporting; grassc `--mode`/`--policy` flags; Go `--interactive` /
`--strict` on run/build/check. Grammar unchanged.

Verified in the main repo 13 Dec 2026: 139 tests (126 Rust + 13 Go,
5 new decision/policy tests), clippy 0 warnings, go vet/gofmt clean.
End-to-end via the Go CLI: auto prints the leak note and shares
([5]/[5]); interactive choosing Flexible records
`ambiguous-ownership = "clone"` and the write no longer touches
m[0] ([1]/[5]); the recorded policy then applies silently; strict
without policy exits 1 with the ambiguous-ownership diagnostic.
Example: `examples/dialog.grass`.
- Pushed 13 Dec 2026: snapshot `7c0aaecf` (29 files, carried the
  local §17 docs commit too), exec-bit fix `4ef1096`, remote tree
  verified (dialog.grass present, scripts 100755), sync record 23
  entries. Fresh-clone verification PASS: cloned `4ef1096`,
  `./scripts/test.sh` exit 0, 126 Rust tests, release grassc built
  by the script, 13 Go tests, `== All tests passed ==`. (Dialog
  end-to-end, version and example runs verified in the main repo,
  not inside the clone.) Phone still on 0.5.0; pull waits for zyel.

## 19. v0.8.0 — Collections QoL (13 Dec 2026)

Path to v1.0.0 approved by zyel 13 Dec 18:02 WIB: v0.8 QoL ->
v0.9 block functions + return -> v0.10 diagnostics + fmt ->
v1.0.0 stabilization. Phone confirmed 0.7.0 at 17:57 WIB (dialog
chose clone, policy recorded, second run silent).

- `&&`/`||`: short-circuit codegen (merge block), precedence
  || < && < comparison, bool-only with named diagnostic.
- `break`/`continue`: typechecker loop-depth error outside loops;
  borrow analysis collects break/continue states per loop (break
  joins after-loop, continue joins head fixpoint), unreachable
  statements after break/continue are neither analysed nor emitted;
  codegen loop stack (exit, header) + dead block after jump.
- `for x in a`: fresh-name loop variable, borrowed element with
  borrower-source tracking; IR desugars to while over hidden index,
  array materialised once, increment in condition instructions
  (first-iteration flag) so `continue` advances.
- `push(a, v)`: functional grown copy; array borrowed, value
  consumed, result fresh/owned; exact-size malloc+memcpy, O(n^2)
  building stated in README. Borrower of an element stays valid
  across `m = push(m, ...)` (drop-old suppression).

Verified: 144 tests (131 Rust + 13 Go, 5 new), clippy 0 warnings.
Example `examples/collections.grass` prints [0, 1, 4, 9, 16] / 21.

## 20. v0.9.0 — Block-bodied functions + return (13 Dec 2026)

`fn name(params) { stmts }` with `return expr`; `=>` one-liners
unchanged. Typechecker: every path must return (block_returns:
return, or if/else both returning), return type unifies with the
signature, `return` in main is a named error, parameters mutable.
Borrow: return provenance joins into the function summary (same
machinery as expression bodies), owned locals drop at the return —
after the value is stored into a temp slot, because dropping first
freed the returned array itself (caught by smoke test: garbage
length + segfault; regression-tested). Call-graph collection walks
block statements. Codegen: Return instruction + dead block,
i64 fallthrough for block functions.

Verified: 148 tests (135 Rust + 13 Go; 2 stale tests updated for
the new legality), clippy 0 warnings. Example
`examples/blockfn.grass`: negative/zero/positive/10.

## 21. v0.10.0 — Diagnostics & formatter (13 Dec 2026)

Go CLI renders the offending source line with a caret under the
diagnostic column. `grass fmt [--check] file.grass`: reindent by
brace depth (4 spaces, braces in strings/comments ignored), trim
trailing space, collapse 2+ blank lines, single final newline;
line content otherwise untouched (conservative by design).
Usage header no longer says v0.6.

Verified: 149 tests (135 Rust + 14 Go, 1 new formatter test
including brace-in-string), snippet + fmt + fmt --check exercised
by hand. Grammar unchanged from v0.9.

## 22. v1.0.0 — Stabilization (13 Dec 2026)

Grammar frozen as documented in README. Whole-program proof:
`examples/sieve.grass` (sieve to 50: 15 primes, sum 328) using
block functions, push, for, &&/||, index assignment. Internal
adversarial audit probes: for-loop borrower across `m = push(m,..)`
stays valid; block-function parameter move (`b := a; return b`)
correctly makes the caller's variable use-after-move. No new
soundness issue found; known limits remain documented leaks.
149 tests. 1.x candidates unchanged: RC, maps, package manager,
LSP, LLVM, JSON/HTTP arc.

Fresh-clone verification (v1.0.0): cloned GitHub main 8d48b9c,
./scripts/test.sh exit 0 (grassc v1.0.0 release build 3m 56s in
clone, Go tests ok, "== All tests passed =="). Clone removed.
v0.8 fresh clone (58f5838) also passed earlier the same evening.

## 23. v1.0.1 — Audit round-5 fix (13 Dec 2026)

Round-5 audit verdict REJECT, three HIGHs execution-confirmed by
the reviewer and re-confirmed here before fixing. Fixes:
SEC-5-1 return drops exclude aliased variables + owned-local
return is Fresh in the summary (also fixes M-A leak, incl. sieve);
SEC-5-2 clone only for proven concrete arrays, and the deeper
cause — borrowed-variable reads now carry Borrowed provenance
(H-B), exact parameter aliases transfer ownership via AliasVars,
so the polymorphic pick shape neither clones nor frees a number;
H-B borrowed reads never move into full ownership. Lows: fmt
refuses symlinks, unreadable/duplicate policy errors, for-variable
scope, dead borrowers no longer suppress drops, interactive
reject removes attempt-0 binary, dialog fires for returned-arg
ambiguity, EOF answer compiles once, caret tab expansion, stale
docs/help labels. 153 tests (139 Rust + 14 Go, 4 new regressions).

## 24. v1.0.2 — Audit round-6 fix (15 Dec 2026)

Round-6 audit verdict REJECT: six HIGH (SEC6-1..5, SA-3) + SA-4
medium, one family — provenance losing its source, then code
guessing ownership. Tests written first: audit6_sec1/sec2/sec3/
sec4/sec5/sa3/sa4 FAILED at 46a7703; audit6_ma and the clone-policy
SEC-5-2 test passed at base (controls). Fix holds four invariants:
no empty-source provenance (fresh-temp elements are cloned when
proven, container leaked consciously otherwise); Fresh only when
proven on all paths with no parameter contact (exact-alias
tracking, doubt = Borrowed); Ambiguous/Borrowed never move into
full ownership; exactly one owner per path (conditional return
drops free the untaken branch, SA-4 RSS flat under memory cap).
Medium/low: SA-5 decision reports actual strategy, SA-6 block
return usage matches `=>`, SEC6-7 explicit missing --policy
errors, L-F eq diagnostic at the operator, L-G `-(i64::MIN)`,
docs/test.sh/build-termux.sh staleness (loud skips, CARGO_TARGET_DIR,
GRASS_GRASSC). 167 tests (153 Rust + 14 Go).

## 25. v1.0.3 — Audit round-7 fix (15 Dec 2026)

Round-7 REJECT: five HIGH in two families — join narrowing
(SEC7-1 exact-alias union) and temp discipline in borrowing
position (SEC7-2 if-value, SEC7-3 depth-3/for-store-out, SA7-2
index base, SA7-4 return container). Fixes: exact_alias_of joins
by intersection; if branches in borrowing position are not their
own temporaries (whole if is, freed once; mixed fresh/borrowed is
the ambiguous-ownership decision); Clone is now a deep clone by
type depth; stored borrowed-from-temp and mixed param/local
returns deep-clone at the boundary (move flags stripped so
originals drop normally — SA7-5 flat); unproven-type leaks are
declared decisions + README limit, never silent. Medium: dialog
discloses clone fallback and reports downgrade (SEC7-5). Low:
test.sh output/relative target/user GRASS_GRASSC, dangling policy
symlink, nested same-name for, docs, build-termux rollback +
source-version check + target layout. SA7-3 comment only.
Tests first: audit7_sec1, audit7_sec2, audit7_sec3,
audit7_sa4_sa2, audit7_leak_shapes_flat and expanded
property_ownership_sentinels FAILED at b1d5bf1;
audit7_missing_round6_tests and audit7_sa5 passed at base
(controls). 176 tests (160 Rust + 16 Go).

## 26. v1.0.4 — Audit round-8 fix (15 Dec 2026)

Round-8 REJECT: two HIGH in fix-adjacent positions. SA8-1 stored
push over a fresh base dangled outside Pos::Owning (index had the
Owning|ReturnedArg widening, push did not) — same gate now, plus
unproven-type push declares and honours the leak by stripping
temporary frees. SA8-2 polymorphic for-store-out emitted a
declared-leak decision and freed the container anyway — declared
leaks are now honoured (strip_owned_temps), variable proven types
beat frozen HIR types at boundaries (VarState.ty), and clone
codegen gets the proven type. SEC8-1 silent leaks: second-local
mixed return (ambiguous stored state widens, locals unmoved and
restored, boundary clone at return), pick literal arguments
(multi-alias call results clone, fresh argument temporaries
freed), borrowed result through identity wrapper (clone_result
fires in ReturnedArg/ReturnedBorrowed too). SA8-3 BorrowingBranch
literal elements borrow, not move. SA8-4/W1: boundary deep clones
that change observable aliasing announce a boundary-clone
decision; borrowed-vs-variable if-values in pure borrowing
position need no decision (strict compiles). SEC8-2 declared-leak
reporting: real spans (HIR statement/call spans), deduplicated
per variable, no NonArray false positives, honest guidance text,
downgrade check only for ambiguous-ownership. SEC8-3 clone
downgrade disclosed on every run with a recorded clone policy.
SA7-3 comment also at the Assign drop_old site. Docs/scripts:
README Tests body + limits, ROADMAP stage-7/commands, test.sh
stale GRASS_GRASSC version check, build-termux host-triple path
(no glob), exact rollback, checked backups.
Tests first, FAILED at 7554689: audit8_sa1_push_fresh_base,
audit8_sa2_declared_leak_honored, audit8_sec1_leak_shapes_flat,
audit8_sa3_borrowing_branch_literal,
audit8_sa4_w1_announced_clones,
audit8_sec2_declared_leak_reporting,
property_ownership_sentinels (expanded to 11 shapes/55 cases),
TestCloneDowngradeDisclosedOnLaterRuns,
TestDecisionNotesHonest. 184 tests (166 Rust + 18 Go).

## 27. v1.0.5 — Audit round-9 fix (15 Dec 2026)

Round-9 REJECT: five HIGH, all one class — the declared-leak /
boundary-clone gates were shape-specific, so a value whose
provenance was not proven owned-fresh dangled one boundary
deeper than the last fix. SEC9-1 declared leak freed through a
borrowed-result argument (`first(push([[x]],[x]))`, 13 shapes);
SEC9-2 for-store-out dangling via container/`id`/`first`/`wrap`
escapes; SEC9-3 dangling through `for` over a borrowed result,
plus a silent nested shape; SA9-2 ambiguous variable escaping
through container/call/push/index-assign (`return [b]` printed
`[777]`); SA9-3 unproven declared leak not suppressing the
local drop for container returns (`return [id(x)]` segfault).
Fix is the general principle, no new shape arms: risk markers
(`FRESH_TEMP`, `\0risk:<local>`) in provenance, propagated
through containers, calls, push, index and `for` elements
(VarState.risky_from); every boundary (return, store, consumed
call argument, index-assign, push value, container element,
for-array) deep-clones a risky value when its type is proven —
by the value, its elements/arguments, or the assignment
target (effective_ty) — announced as `boundary-clone` whenever
aliasing can change (SEC9-5: borrowed-result and index clones
included), or declared-leaks honoured when unproven: temporary
frees stripped, risky local drops suppressed, enclosing
for-container free stripped after body analysis. Positions
widened uniformly: BorrowedResultArg/ReturnedBorrowed/ForArray
are stored positions for clone_result, push and index gates;
declaring a leak now strips the call's argument temporaries.
SEC9-4 silent leaks: flat push no longer clones (no pointers
into the base); ownerless clone sources are freed after
cloning (CloneFree) and index chains over ownerless
intermediates free every level (CloneChain, var-free bases
only); polymorphic container/consumed-arg temp escapes declare
the leak exactly once. SA9-4 fresh-vs-local `if` is owned on
both paths: pending nulls no longer null a variable moved
inside the statement, so the untaken local drops at return —
flat under the memory cap (container/index-assign forms keep
the documented nested-element leak, exact output tested).
LOW: interactive EOF no longer suppresses later decision
notes and answered dialogs do not duplicate attempt-0 notes
(SEC9-6, ask-first/report-after); `$GRASS_GRASSC` directory or
non-executable rejected clearly (SEC9-7); declared leaks
announced once per statement expression at the value's span,
leak_declared captured from inside the value expression
(SA9-7); near-vacuous decision assertions made exact.
SA9-6 was NOT CONFIRMED by the reviewer and was not chased;
the read-only polymorphic for loop stays flat and decision-
free (control test a9-2ro).
Tests first, FAILED at 6ce9e64 (= GitHub 9a73ac3 content):
audit9_sec1_borrowed_result_arg, audit9_sec2_for_store_out_escapes,
audit9_sec3_for_borrowed_result, audit9_sa2_ambiguous_escapes,
audit9_sa3_declared_leak_suppresses_drop,
audit9_sec4_leak_shapes_flat,
audit9_sec5_sa4_announced_and_fresh_local,
property_ownership_sentinels (expanded to 17 shapes/85 cases),
TestInteractiveEOFReportsLaterDecisions,
TestInteractiveAnswerDoesNotDuplicateNotes,
TestFindGrasscEnvDirectoryRejected. Controls passed at base
(concrete-type clone, direct store-out, direct ambiguous
return, direct element aliasing, flat push-over-variable).
194 tests (173 Rust + 21 Go).

## 28. v1.0.6 — Audit round-10 fix (16 Dec 2026)

Round-10 REJECT: four HIGH. SEC10-1 contained borrowed element
(`wrap(a[0])`, `[a[0]]`, `push([], a[0])`, `push(a, [9])`,
`c[0] = a[0]`) escaped as Fresh, caller temporary freed, silent
UAF; SEC10-2 temp-borrowed/exact-alias laundered through
container/`wrap`/decl/for-store-out/recursive wrappers, declared
leak not honoured at the real owner; SA10-1 `effective_ty`
proved a borrowed result's type from an unrelated argument and
the clone read a length from a non-pointer (segfault); SA10-2
CloneFree freed a borrowed element returned by a recursive
AliasAny call (segfault). MEDIUM: SEC10-3 silent
borrowing-position leaks, SA10-4 mention-only risk markers,
SA10-5 `id(x)` fresh-vs-local leak. SA10-6 NOT CONFIRMED, not
chased.
Fix, general principle: containment mints a borrow marker
(`\0borrow:<source>`) — a plain borrowed element contained in a
container element, consumed argument, push value/base, or
index-assign value can never launder provenance to Fresh;
boundaries deep-clone it when the type is proven (announced
`boundary-clone`; direct borrowing `row := m[0]` still aliases
truthfully) or declared-leak honoured when unproven: temporary
frees stripped, owner drops suppressed following borrow
markers through sources, enclosing for-container stripped, and
borrowed-from parameters marked consumed when the value escapes
to an unknown owner (index-assign into a borrowed container,
consumed argument stored outside the result). Index-assign
risks merge into the target's `risky_from`. A fresh-outer /
borrowed-inner summary (FreshBorrowed, proven by a containment
marker) lets the caller CloneFree the outer block after
cloning instead of leaking the callee container; a temp-borrowed
element alone stays Borrowed. Recursive AliasAny results widen
to Borrowed with borrow markers when a fresh argument contains
variables (`rfirst([[x]], 2)`). SA10-1: borrowed-result type
proof comes only from the HIR type or assignment target, never
from an argument (AliasParams proof kept: result type unifies
the aliased parameters, disagreement proves nothing). SA10-2:
CloneFree ownerless test is ArrayLit/Push or Fresh/FreshBorrowed
summary call only. SEC10-3: ownerless fresh-outer temporaries
in borrowing position are freed at statement end
(`len(wrap(b))`, `len(push([], b))`, `print([wrap(e)])` shapes
flat under the cap), push values borrow when the push result is
only borrowed, and storing an exact/ambiguous alias no longer
marks the parameter consumed (escape sites record usage), so
caller temporaries die on schedule. SA10-4: risk markers attach
to containment, not mention (`wrap(len(e))`, `[e[0]]`,
`if len(e) > 0` announce nothing and stay flat); boundary-clone
announcement uses aliasing vars, not mentions. SA10-5:
conditional MoveNullIf nulls the local only when the holder
actually holds its array (`b := if c { [4] } else { id(x) }`
flat both branches, grow variant included).
Declared leaks that remain, announced and honoured: unproven
polymorphic containment/container escapes (container really
leaks), nested-element leak of dropped containers, recursive
untaken fresh arguments. Phone v1.0.6 NOT VERIFIED.
Tests first, FAILED at 81fdb91: audit10_sec1_contained_borrowed_element,
audit10_sec2_laundered_escapes, audit10_sa1_unrelated_arg_proof,
audit10_sa2_clonefree_aliasany, audit10_sec3_borrowing_leaks_flat,
audit10_sa4_mention_only_markers, audit10_sa5_id_fresh_local,
property_ownership_sentinels (expanded to 23 shapes/115 cases).
Controls passed at base (direct borrowed return, caller-variable
argument, concrete borrowed clone, recursive growth, direct
element aliasing, fresh-vs-local headline).
201 tests (180 Rust + 21 Go).

## 29. v2.0.0 — Reference counting replaces provenance ownership (16 Dec 2026)

Round-11 REJECT: three execution-confirmed HIGHs. SEC11-1
`FreshBorrowed` laundered a borrowed element (`[a[0]][0]` and
wrap/push/local/borrowing/index-assign/push-base forms printed
`[777]/[7]/[777]`, depth-3 segfaulted); SA11-2 an owned risky
container returned Fresh (`[777]/[777]`); SA11-3 consumed-argument
escape marking gaps (`[777]/[777]`, `1/[777]/[777]`). Seventh
consecutive REJECT (rounds 4–11). Zyel's directive: stop patching
triggers one by one; re-audit the ownership model from the
foundation and prove the invariant before implementing.

Foundation audit (`OWNERSHIP-FOUNDATION.md`): the provenance model
maintained "exactly one owner, freed exactly once" through local
annotations over Pos × Prov × VarState × Summary × boundaries ×
type-provenness; information was lost at summaries, containment
laundering, and joins, so each fix's mechanism hosted the next
HIGH. Candidates compared: clone-on-store, RC, arena, prove
provenance, GC/regions/borrow checker/monomorphization+ownership.
Chosen: reference counting, harness first. Zyel approved:
"Gas RC: bangun harness bukti dulu, baru implementasi".

Phase 1, proof harness before implementation (`harness/`):
independent oracle interpreter written from README/examples
(shared-reference semantics, shares no code with the compiler),
exhaustive-to-a-bound enumeration (272 generated: 15 producers ×
12 placements + 33 return-escape bodies × {fresh-temp, live-var} +
depth-3 + stash/sink + controls; ≤2 helpers + main, depth ≤3, one
suspect per program, sentinel `[777]`), round 4–11 trigger corpus
(44), leak mode (18 loop-amplified shapes under `ulimit -v`
16384 KB; calibration: flat control passes at 6144 KB, nested leak
fails to 24576 KB). Against v1.0.6: 272/334 pass (corpus 32/44,
enum 236/272, leak 4/18) — all 12 round-11 corpus programs fail,
rounds 4–10 corpus 32/32 pass, plus generated return-escape
UAFs/crashes, 11 boundary-clone semantic divergences, 6
use-after-move rejections, 14 leak failures. Recorded in
`harness/V106-RESULTS.md`. Only then was RC implemented.

Phase 2, RC as built (`compiler/src/rc.rs` replaces `borrow.rs`,
deleted): header `[refcount][length][depth]`; one store rule for
decl/assign slot, container element, push value, index-assign
value, call argument, return — owned transfers, borrowed retains,
scalar does nothing; recursive release frees nested elements;
released slots are nulled so loop re-entry cannot double-release.
Deviation from the foundation doc's stage (b)(1), recorded in
`OWNERSHIP-FOUNDATION.md` §6: a header-flag announced leak is not
sound, because an unproven value can escape to a counted consumer
more than once (`b := a[0]`; `use(b); use(b)`) and the second
release underflows — announcing does not fix the count. Shipped
design closes the corner exactly: unproven values travel with a
runtime depth tag (`-1` scalar/string, `>=0` array depth) in a
second slot/argument/return word, retain/release conditional on
the tag, container depth set from the element tag at construction.
Invariant: refcount equals live references (slots + elements +
temporaries + in-flight arguments/returns), free exactly at zero,
no leak corner, monomorphization not needed for exactness. Cost:
3-word header, retain/release at stores, one tag word in flight
for polymorphic values only. Reference cycles are impossible
(occurs check rejects infinite types), so no cycle collector.
Definite assignment moved into the type checker: a variable
declared in a branch/loop and used after is still a compile error
(`may not be initialized here`).

Semantics changes (grammar unchanged, hence major bump):
sharing/write-through everywhere (containment no longer clones);
use-after-move errors gone — previously rejected programs compile;
dialog retired: `--interactive`/`--strict`/`grass.policy` accepted
and validated (dangling symlink still errors) but inert with a
one-line note, decision JSON always empty, no policy written.
That retires the v0.7 signature feature; stated plainly in README.
Examples rewritten: `dialog.grass` prints `[5]/[5]`,
`ownership.grass` is the RC proof program. Version 2.0.0
everywhere (Cargo, grassc, Go CLI).

Evidence: harness 334/334 against release grassc (corpus 44/44,
enum 272/272, leak 18/18, zero allow-leak entries;
`harness/V200-RESULTS.md`), integrated into `scripts/test.sh`
(missing python3 fails loudly; Termux `pkg install python`).
207 automated tests (186 Rust + 21 Go), 0 skips; clippy 0
warnings, go vet/gofmt clean; all 12 examples exact vs the oracle.
New RC tests: cycles as type errors, duplicate unproven escape
exact in a capped loop, stash/pick/sink/first/wrap sharing,
nested arrays freed in a capped loop, for-store-inside-while
regression (the nulled-slot bug the harness caught at 332/334),
dialog sharing. Audit-shape tests from rounds 6–10 re-asserted
under sharing semantics. Claim is exhaustive-to-the-bound, not
formal proof. Leaks remaining: none by design; memory is not
reclaimed only on process exit, runtime trap, or OOM. Phone
v2.0.0 NOT VERIFIED.

## 30. v2.0.1 — Leak-capped tests work on Termux (16 Dec 2026)

Phone evidence (itel S23, Termux, v2.0.0): build all stages PASS,
sieve/dialog exact, `test.sh` Rust 174 passed / 12 failed — all 12
failures were `compile_and_run_capped` leak tests, each exit 2 with
empty stdout; every non-capped test passed. Root cause assessment:
the capped helper ran `sh -c "ulimit -v 49152; exec prog"`
(RLIMIT_AS 48 MB; harness leak mode 16 MB). On Android, bionic/
Scudo virtual-address reservations exceed those caps before
`main()` runs, so the program cannot start at all — the failure is
the enforcement mechanism, not a leak (the same shapes are flat on
the VM and the harness was 334/334 there).

Fix, same design in the Rust helper and `harness/enumerate.py`:
probe first — a trivial allocating program must start and print
under the VA cap. Where it can (glibc/VM), enforcement is unchanged
RLIMIT_AS. Where it cannot (Termux), fall back to polling VmRSS in
`/proc/<pid>/status` and fail if peak-minus-minimum growth exceeds
cap/2 (Rust 24 MB vs ~52 MB leak; harness 8 MB vs ~25 MB+ leak).
Minimum sample is the baseline so a pre-exec fork image cannot mask
growth; leaked blocks are touched, so RSS grows however much VA
the allocator pre-reserved. `GRASS_LEAK_CAP_MODE=va|rss` forces a
mode. If neither mechanism can run (no VmRSS samples), the test
panics/fails loudly — never a silent pass. Documented in TERMUX.md
§6 and harness/README.md. One new unit test
(`rss_growth_uses_minimum_as_baseline`): 208 tests (187 Rust + 21
Go). Version 2.0.1 everywhere.

VM verification: `scripts/test.sh` green, 0 skips, harness 334/334
(VA mode, unchanged); harness also 334/334 forced RSS mode.
Leak-bite proof: temporary release-no-op injection (not committed)
made `audit10_sec3_borrowing_leaks_flat` fail in RSS mode with
"RSS grew 282028 KB, allowance 24576 KB"; injection reverted.
Phone v2.0.1 NOT VERIFIED until zyel re-runs `test.sh` on Termux.

## 31. v2.0.2 — Harness accepts arch-dependent trap signal (18 Dec 2026)

Phone evidence (itel S23, Termux ARM64, v2.0.1): build all stages
PASS, banner `Grass v2.0.1 | Termux ARM64`, Rust 187/187, Go PASS,
harness 333/334 with `leak enforcement: rss`. Only failure:
`ctl_mod_zero` — expected exit=136 stdout='', actual exit=132
stdout=''. 136 = 128+SIGFPE is the x86_64 hardware `idiv` trap for
`%`; on ARM64 Cranelift traps both `/` and `%` with SIGILL
(132 = 128+4). Compiler behaviour is correct on both arches; the
oracle/harness expectation was arch-specific. This also verifies
the v2.0.1 RSS leak fallback on the phone (leak 18/18).

Fix: `harness/enumerate.py` `exit_matches` accepts either signal
exit (132 or 136) when the oracle expects a div/mod trap; stdout
must still match exactly. Oracle docstring and harness README now
state the signal is arch-dependent. No Rust test assumed 136
(grep clean; Go signal test already accepts any 128+signal).
Counts unchanged: 208 tests (187 Rust + 21 Go) + 334-program
harness. Version 2.0.2 everywhere.

VM verification: `scripts/test.sh` green, 0 skips, harness 334/334.
Phone retest expectation: harness 334/334 (ctl_mod_zero exit 132
accepted). Phone v2.0.2 NOT VERIFIED until zyel re-runs `test.sh`.

## 32. v2.1.0 — Maps (18 Dec 2026)

Built before the independent audit of the RC foundation, by zyel's
choice (maps first, audit after; the audit covers maps too).
Grammar change = minor bump; first grammar change since the v1.0.0
freeze. Phone v2.1.0 NOT VERIFIED.

Design settled (README "Maps", OWNERSHIP-FOUNDATION §7):

- String keys (any string expression), one homogeneous value type
  per map inferred like arrays. Heterogeneous JSON-style values
  deliberately not invented: no dynamic `Value` type; mixing value
  types is a compile error naming the limit. JSON/HTTP stay parked
  behind audit + that decision.
- Literal `{"a": 1}`, empty `{}` typed from context (like `[]`, no
  `map()` builtin), `m["a"]` read (missing key prints
  `grass: key not found: "a"`, exit 1), `m["a"] = v` insert/update,
  `len(m)`, `for k in m` keys in insertion order, builtins
  `has(m, "a")` / `del(m, "a")` (del returns whether an entry was
  removed; both are keywords now). `has`/`del` builtins over an
  `in` operator: `in` already means iteration, `len`/`push` set
  the builtin precedent, grammar grows minimally.
- Insertion order is semantic: update keeps position,
  delete-then-reinsert appends, duplicate literal key updates in
  place. Printing one level like arrays (`{"a": 1, "b": hi}`, keys
  quoted/escaped, string values raw, `{}` empty); nested print and
  map equality are compile errors, including polymorphic equality
  instantiated with a map. Immutable `let` map: index-assign and
  direct `del` are compile errors; mutation through an alias is
  allowed (binding-level immutability, like arrays).
- Inference pinning limits stated in README: `m["a"]`/`has`/`del`
  pin an unproven value as a map; `len(x)`, `for k in x`, and
  `c[k]` with neither side proven pin it as an array (pre-map
  behaviour; no union types in HM inference).
- Mutate-during-iteration defined (live index walk: inserts
  visited, deleting the current key skips the next), documented
  as do-not.

RC design (the point of the version):

- Header `[refcount][length][shape][capacity][entries_ptr]` +
  separate entries buffer of `[key_ptr][value]` pairs; growth
  doubles the buffer without moving the header aliases point at,
  so write-through insert is safe. Linear-scan lookup/insert/
  delete/has, O(n) stated; no hash table yet.
- The v2.0.0 depth word/tag generalised to a shape word
  (`2 * (child_tag + 1) + kind`, kind 0 array / 1 map; children
  counted iff shape >= 2), so one release helper walks nesting in
  any order. Kind bit and child-counted bit exact; deeper bits may
  understate under unproven child types, harmless because release
  recurses through child headers. Shape-from-value replaces
  max-depth on push/index-assign/put (other elements share the
  value's type instantiation; empty containers have none to
  disagree). Argument recorded in OWNERSHIP-FOUNDATION §7.
- Keys copied into map-owned storage on insert, freed on
  delete/drop; values retained/released on insert/update/delete/
  drop by the one store rule. Iterated keys are interned
  (deduplicated process-lifetime copies) so a stored/returned loop
  key never dangles; the intern table is bounded by distinct
  string literals today and must be revisited when dynamic
  strings/JSON arrive — stated limitation, not a hidden leak.
- Cycles impossible: occurs check rejects `T = Map<T>` directly,
  mutually, and through a polymorphic stash (tested).
- Map get / has / del materialise immediately (error and
  side-effect timing exact; a later delete cannot free a value in
  use).

Harness: oracle extended with map semantics (dict = insertion
order, live-index key iteration, missing-key trap, print format);
enumeration +152 (8 map producers × 12 placements, 14 map shapes,
28 return escapes incl. returned loop key from a temporary map,
14 controls), corpus +6 `map_*.grass`, leak +8 map shapes.
334 → 500 programs (424 enum + 50 corpus + 26 leak).

Verification (VM, 18 Dec 2026): `scripts/test.sh` green, 0 skips —
218 tests (197 Rust + 21 Go; +10 map tests incl. golden
diagnostics, cycle/type errors, capped map loop) and harness
500/500, leak-allowed 0, under both VA cap and forced RSS mode
(`GRASS_LEAK_CAP_MODE=rss`, the phone mechanism). Clippy
`--all-targets -D warnings` clean; `gofmt`/`go vet` clean; all 13
examples compiled output byte-identical to the oracle, including
new `examples/maps.grass` (formatter-stable). Version 2.1.0
everywhere (Cargo, grassc usage, Go CLI, version test).

Not done: independent audit (next, per plan), phone verification,
heterogeneous values, hash table, JSON/HTTP.

## 33. v2.1.1 — Quiet test.sh (18 Dec 2026)

`scripts/test.sh` is quiet by default: stage headers, final
summaries with counts (Rust `test result:` lines, Go passed
count, harness programs/pass/fail), passing per-test lines
hidden. Failures print the stage's full output (failing names,
panic/assert messages) and exit nonzero, unchanged; Go SKIP
detection still captures `-v` internally and fails loudly;
missing `python3` still loud. `--verbose` /
`GRASS_TEST_VERBOSE=1` restores full output. Verified on VM:
quiet run green; temporary forced Rust and Go failures both
visible with nonzero exit (reverted, not committed); verbose
mode shows per-test lines. Counts unchanged: 218 tests
(197 Rust + 21 Go) + harness 500. Version 2.1.1 everywhere.
Phone v2.1.1 NOT VERIFIED.

## 34. v2.1.2 — Fix audit v2.1: F1 + RC-1 + F2 + RC-3 (18 Dec 2026)

The first independent audit of RC+maps (target v2.1.1 `b911098`,
base v2.0.1) verified the harness/maps/quiet test.sh and REJECTED
on a finite blocking list. Zyel chose fix-all. Tests first, every
new test/shape proven failing at `b911098` (fail-at-base list in
the local commit body, `841f492`; note the GitHub snapshot-push
commits are title-only — the push tooling does not transfer
commit bodies — so the list is not visible on GitHub; this
section is the in-repo record):

- **F1 HIGH** — kind proofs keyed by variable name per function:
  a `for` variable's proof poisoned a later same-name declaration
  (scalar released as container, segfault exit 139; container
  leaked as scalar). Fix: proofs + declared types per-binding
  (binding ids in scan order, scope mirrors the typechecker,
  lowering allocates in the same order). Rule: kind/shape proofs
  per-binding/per-value, never name-global across redeclaration.
- **RC-1 HIGH** — compiler totality: container literals
  superlinear in depth, depth-10000 shapes and 10000-term flat
  chains SIGABRT with no diagnostic. Fix: parser nesting limit
  256 (expressions/blocks/else-if/flat operator+index chains
  counted together) with a clean `nested too deep` diagnostic;
  compile pipeline on a 256 MB-stack thread so the limit decides,
  not the stack. Depth-250 literal compiles in ~0.24 s release.
- **F2 MEDIUM** — shape word `2*(child_tag+1)+kind` overflowed
  i64 at ~62 nesting levels, silently leaking inner blocks. Fix:
  bounded shape 0..=3 (kind + counted-children bits); release
  recurses through child headers, deeper bits were never
  load-bearing. Exact at every depth.
- **RC-3 MEDIUM** — harness: exact count assertion per kind,
  duplicate names refused (two existed: `main_wrap_index_assign`,
  `map_alias_delete`), stderr asserted, 8 compile-error negatives
  (cycles + deep nesting), F1 for-name-reuse templates, depth-70
  leak shapes, early-return/break/continue heap + depth-4 shapes,
  `--limit` labelled partial. Remaining gaps named in
  harness/README (no allocator/poison oracle, thin string
  lifetime, bound fraction).
- **LOWs** — silent-default shape/release arms fail loudly on
  invariant break; raw NUL in string literals is a diagnostic
  (F5); `cargo fmt` clean (32 hunks); docs scoped (nesting limit,
  trap contract per arch, binding-level immutability, empty-map
  print, OWNERSHIP-FOUNDATION §8 + status).

Verification (VM, 18 Dec 2026): `scripts/test.sh` green quiet,
0 skips — 222 tests (201 Rust + 21 Go) and harness 529/529
(438 enum + 8 negative + 52 corpus + 31 leak), leak-allowed 0,
VA cap; forced RSS rerun 529/529 (one earlier RSS run 528/529
leak-fail under parallel load, not reproduced). Clippy
`--all-targets` clean; `go vet`/`gofmt` clean; `cargo fmt
--check` clean; 13 examples exit 0, sieve exact. Version 2.1.2
everywhere.

Not done: independent re-audit (next), phone v2.1.2 NOT VERIFIED,
runtime-built extreme-depth release recursion (loop-built
containers release recursively; depth bounded by construction),
heterogeneous values, hash table, JSON/HTTP.

## 35. v2.1.3 — Fix v2.1.2 re-audit warnings (18 Dec 2026)

The re-audit of v2.1.2 (`1accd7f`) closed F1/RC-1/F2 by
execution and PASSED WITH WARNINGS. Zyel chose fix-warnings
before JSON. Tests first where applicable, proven failing at
`1accd7f` (list in the local commit body; GitHub snapshot-push
commits are title-only, so this section is the in-repo record —
that gap was itself warning D1, now fixed in the docs):

- **Compile-time polynomial (statement-chained type depth).**
  `x1 := [x0]`, `x2 := [x1]`, ... bypasses the 256 literal
  limit; 800 decls took ~18 s release, 2,000 timed out.
  Algorithmic fix, no new cap: container types share by `Rc`,
  unify/occurs/substitute walk by reference (head bindings
  only), `describe` caps depth, HIR node types cap at three
  container levels (consumers read at most two; full type
  stays in the checker), RC kind inference reads types by
  reference. Measured release: 800-chain 0.26 s, 2,000-chain
  0.40 s, 5,000-chain 1.2 s, all run correctly. One regression
  caught by the suite during the fix: same-variable unify
  through a var-to-var binding tripped occurs (8 tests);
  equality arm restored, suite green.
- **Recursion guard.** `f(1000000)` segfaulted 139, no
  diagnostic. Now `main` runs on a dedicated 64 MiB-stack
  pthread when user functions exist; every function entry
  compares its frame address to a 56 MiB budget below main's
  frame and stops with `grass: recursion too deep (stack
  budget exceeded; split the recursion or use a loop)` +
  exit 1. Byte budget, not call count: large frames trip
  sooner. Inline fallback (pthread failure) keeps a
  conservative 7.5 MiB budget. Verified: `f(100000)` and
  `f(500000)` print; `f(1000000)`, mutual even/odd 1,000,000,
  and a 50-local frame at depth 100,000 stop cleanly exit 1.
- **Harness gate load-flaky.** Deep-70 leak shapes timed out
  at `--jobs 4` under contention (526–528/529). Deep shapes
  now run 20k iterations (was 200k; per-iteration leak ~70
  blocks still overshoots the cap by an order of magnitude),
  leak runs get a 60 s timeout, default jobs 4 → 2 (harness
  and `scripts/test.sh`). Proof: full gate under 4 busy-loop
  CPU hogs on this 1.5-CPU VM — VA 529/529 (114.5 s), forced
  RSS 529/529 (85.5 s), leak-allowed 0 both.
- **D1 docs false pointer.** BUILD-REPORT §34,
  OWNERSHIP-FOUNDATION §8, ROADMAP cited the fail-at-base
  list "in the commit body"; GitHub snapshot commits are
  title-only. Docs now point at BUILD-REPORT sections + local
  commit hashes and state the limitation.
- **Cheap LOWs:** binding-id agreement assertion between the
  kind-proof scan and lowering (audit warning #5); PARTIAL
  RUN banner when `--corpus`/`--leak` are dropped, not just
  `--limit` (verified: `--leak` alone banners, exit 0).

Verification (VM, 18 Dec 2026): `scripts/test.sh` green quiet,
0 skips — 224 tests (203 Rust + 21 Go) and harness 529/529
(438 enum + 8 negative + 52 corpus + 31 leak), leak-allowed 0;
contended VA+RSS gate runs above. Clippy `--all-targets`
clean; `go vet`/`gofmt` clean; `cargo fmt --check` clean; 13
examples exit 0, sieve exact. Version 2.1.3 everywhere.

Not done: independent re-audit (next), phone v2.1.3 NOT
VERIFIED (pthread stack + guard on bionic unconfirmed),
runtime-built extreme-depth release recursion, heterogeneous
values, hash table, JSON/HTTP.

## 36. Phone test hang fix (v2.1.4, 2026-12-18)

Evidence: first v2.1.3 phone run — build PASS, then
`./scripts/test.sh` sat 23+ minutes at `== Rust tests (grassc) ==`
with no output. `top`: CPU 800% idle, two grassc test binaries
sleeping 0% CPU (two test.sh runs concurrent), accumulated CPU
time 56:39 and 4:30, swap 1.5 GB used, no child prog/cc
processes visible. VM suite passed (203 Rust ~27-31 s debug).

Diagnosis (code + evidence, bionic not directly observable
from the VM): no single proven deadlock. The mechanisms that
together make a silent multi-ten-minute stall, and that v2.1.4
removes/bounds:

- Quiet capture (`$(cargo test --quiet ...)`) showed nothing
  until the stage ended: progress and hang were
  indistinguishable.
- Debug suite on the phone: a second (debug) Cranelift build
  plus ~104 tests each compiling + linking a program through
  cc, on 8 default test threads, times two concurrent runs,
  under memory/swap pressure. Accumulated CPU time proves the
  binaries had burned substantial CPU before going idle
  (waiting on memory/IO/children), not a clean deadlock at
  start.
- `run_binary` in the Rust suite used `Command::output()` with
  no timeout: one hung compiled program would hang the suite
  forever, silently.
- The v2.1.3 recursion guard itself (pthread 64 MiB stack,
  frame-address budget) was NOT proven faulty: no hung prog
  process was visible. Hardened anyway: pthread attr/tid/
  retval stack slots now request 16-byte alignment instead of
  relying on frame layout.

Fix:

- test.sh Rust stage runs `cargo test --release` (reuses the
  release dependency cache build-termux.sh already built;
  VM suite run 31 s debug -> ~14-24 s release) with
  `--test-threads=2` (GRASS_TEST_THREADS). Trade-off stated:
  release tests lose debug overflow panics; the F2 shape word
  is bounded 0..=3 by construction and debug `cargo test`
  remains available. Enabling release overflow-checks was
  tried and rejected: it invalidates every cached release
  dependency and forces a full Cranelift rebuild on the phone.
- Every quiet stage: heartbeat every 30 s
  (GRASS_TEST_HEARTBEAT), stage timeout 1200 s
  (GRASS_TEST_STAGE_TIMEOUT) killing the stage's process group
  (setsid when available) and dumping partial output, exit 124.
  Proven on VM with a 10 s timeout: heartbeat printed, partial
  test output dumped, exit 124.
- Lock directory `.grass-test.lock.d` refuses a second
  concurrent test.sh with pid + stale-lock instructions
  (GRASS_TEST_NO_LOCK=1 bypasses). Proven on VM (exit 1).
- Suite `run_binary` timeout 120 s: kills the program, panics
  naming it with partial stdout. New test
  `run_binary_timeout_kills_hung_program` (infinite loop,
  2 s bound) — at v2.1.3 the same shape hangs forever by
  construction (`Command::output()` has no deadline).
- Counts: 225 tests (204 Rust + 21 Go), harness 529/529
  unchanged.

Verification (VM): recorded in the v2.1.4 local commit body
(snapshot-push commits may be title-only; this section is
the in-repo record). Phone v2.1.4 NOT VERIFIED:
expect banner v2.1.4, heartbeat lines during long stages,
Rust 204 passed, Go 21 passed, harness 529/529 `rss`, total
under ~10 minutes. Bionic pthread behavior still only
confirmable on the phone.

## 37. RSS pipe deadlock fix (v2.1.5, 2026-12-18)

Phone evidence (v2.1.4, Termux ARM64): build PASS, then the
Rust stage hit the 1200s stage timeout with partial output
`174/204` and `test tests::audit212_f1_for_name_reuse has been
running for over 60 seconds`. One test, not the suite.

Mechanism: that test's leak variant runs under
`compile_and_run_capped` and prints `a` 200,000 times
(~400 KB stdout). On Termux the VA cap probe fails (bionic VA
reservations), so enforcement is RSS mode: `run_rss_capped`
piped stdout and read the pipe only after the child exited.
Past the ~64 KB pipe buffer the child blocks on write and the
parent polls `try_wait` forever — a textbook pipe deadlock,
with no deadline on that wait. VM runs VA mode, where
`Command::output()` drains concurrently, so it never showed.
Not ARM64 codegen, not the recursion guard, not RC: reproduced
on x86 by forcing `GRASS_LEAK_CAP_MODE=rss` (hangs >60s at
v2.1.4; both that test and the new regression test pass in
0.47s at v2.1.5).

Fix: every subprocess wait is now file-captured and bounded.
`run_rss_capped` stdout to file + 120s deadline kill/panic
naming the program; VA-capped runs and the cap probe go
through `run_bounded_capture` (file + deadline); the harness
Python RSS branch redirects to temp files (same latent
deadlock); the production linker `cc` invocation in
`codegen::link` captures to a log file with a 120s deadline —
the last unbounded wait in the compiler. New regression test
`rss_capped_large_stdout_no_deadlock` forces the RSS runner
directly with 200k lines of stdout, so it bites on any
platform. Counts: 226 tests (205 Rust + 21 Go), harness
529/529 unchanged.

Verification (VM): recorded in the v2.1.5 local commit body
(snapshot-push commits may be title-only; this section is
the in-repo record). Phone v2.1.5 NOT VERIFIED at the time;
verified green 2026-12-18 (Rust 205, Go 21, harness 529/529
RSS, ~3 min):
expect banner v2.1.5, heartbeat lines during long stages,
Rust 205 passed, Go 21 passed, harness 529/529 `rss`, total
under ~10 minutes; `audit212_f1_for_name_reuse` should pass
in seconds. Bionic pthread behavior still only confirmable
on the phone.

## 38. Fix v2.1.5 re-audit 3 MEDIUMs (v2.1.6, 2026-12-19)

Re-audit of v2.1.5 (`37e9efb`): PASS WITH WARNINGS, no HIGH,
JSON not blocked. Three MEDIUM residuals, each one boundary
deeper than its v2.1.3/v2.1.4 fix. All three proven failing at
`37e9efb` before the fix:

- **test.sh interrupt path.** Trap was cleanup-only: PTY
  Ctrl-C during the Rust stage left the script alive, removed
  the lock immediately, and orphaned the setsid stage (cargo
  reparented to PPID 1); a second test.sh could start
  concurrently. Reproduced with a stub cargo: SIGINT to the
  script, still alive after 12s, lock gone, stage orphaned.
  Fix: trap INT/TERM kills the stage process group (TERM, 2s
  grace, KILL), reaps it, only then removes the lock, exits
  130/143; the lock is only ever removed by the run that
  created it. Verbose Rust/build/harness stages run through
  the same bounded stage machinery (timeout + interrupt);
  invalid `GRASS_TEST_STAGE_TIMEOUT`/`HEARTBEAT`/`THREADS`
  fail loudly (exit 2) instead of silently defaulting;
  ignored Rust tests fail the gate like Go skips; poll
  latency 5s -> 1s. Proven: stub-cargo SIGINT exit 130,
  SIGTERM exit 143, PTY Ctrl-C exit 130, verbose SIGINT exit
  130, no orphans, lock removed only after stage death;
  lock refusal exit 1 with the other run's lock preserved;
  timeout path still exit 124 with partial dump.
- **Recursion fallback segfault.** pthread_create failure
  (forced `ulimit -v 65536`) plus host main stack under the
  assumed 8 MiB (`ulimit -s 512`/`1024`) segfaulted exit 139
  with no message: the inline budget was a fixed 7.5 MiB.
  Fix: if the dedicated 64 MiB thread cannot be created
  (attr destroyed on every path), the inline budget derives
  from the
  actual host stack limit via getrlimit(RLIMIT_STACK) — half
  the limit, capped at 7.5 MiB, floored at 32 KiB
  (RLIM_INFINITY or getrlimit failure keeps the cap).
  `pthread_join` return is checked: failure prints to stderr
  and exits 1 instead of inventing an exit code. The
  recursion diagnostic moves from stdout to stderr (fputs).
  Smaller dedicated stacks (16/4 MiB) were tried and
  rejected: under the leak gate's 48 MiB VA cap a 16 MiB
  thread stack succeeds but starves the heap arena, every
  malloc mmaps, and 2M-iteration leak shapes timed out
  (4 suite failures) — the inline rlimit budget alone closes
  the segfault. Proven: `f(1000000)` clean exit 1 + stderr
  message under
  `ulimit -v 65536` with `-s 512` and `-s 1024`, and under
  `-v 32768 -s 512`; shallow `f(100)` exact under the same
  caps; `f(500000)` still runs on the normal path.
- **Quadratic deep-type repeated use.** Index checking (and
  siblings: if-result, push, len, index-assign, for, print,
  equality, generalization) full-clone `resolve()`d the
  container type per statement: 5,000-deep chain + 5,000 uses
  `yi := x4999[0]` took 13.5s release wall on this VM
  (auditor: 14.7-19.5s), 33.6s in the debug test. Every
  caller only inspected the head, so `resolve` is replaced
  by `head`: follow bindings, shallow-copy the head with the
  original element `Rc` (O(1)); generalization collects
  unbound vars by reference through the binding table;
  substitute with nothing quantified is an O(1) clone;
  try_unify scalar equality no longer deep-compares nested
  types on a kind mismatch. Same program: ~1.6s release wall
  including link. Correctness unchanged (full suite +
  harness below).

Tests first: `audit215_deep_type_repeated_use_compiles_fast`
(33.6s debug at base vs 10s bound) and
`audit215_recursion_fallback_small_stack_guarded` (signal
death, code -1, at base) added;
`audit213_recursion_depth_guarded` now asserts the diagnostic
is on stderr with stdout empty (message was on stdout at
base). Counts: 228 tests (207 Rust + 21 Go), harness 529/529
unchanged.

Verification (VM): recorded with the v2.1.6 commit; this
section is the in-repo record. Phone v2.1.6 NOT VERIFIED:
expect banner v2.1.6, Rust 207 passed, Go 21 passed, harness
529/529 `rss`, total under ~10 minutes; Ctrl-C during a stage
should stop it (exit 130) instead of orphaning it. Bionic
getrlimit/pthread behavior still only confirmable on the
phone.

## 39. JSON dynamic value (v2.2.0, 2026-12-19)

Context: the v2.1.6 re-audit (target `9b94f89`) PASSED WITH
WARNINGS, no HIGH. Phone v2.1.6 gate RED 206/207 (screenshot
2026-12-19 02:43 WIB): the recursion-fallback test's
`ulimit -v 65536` prevents `exec` itself under bionic/Scudo
(`exec: Out of space`, exit 2, empty stdout) — a
test-portability defect repeating the v2.0.0 trap, no product
defect shown. The owner chose "Langsung JSON" (dynamic value
design) with the v2.1.6 MEDIUMs deferred except that
phone-gate fix. Deferred, named so they are not silently
dropped: test.sh env validation (`00`/huge orphaning the
stage), verbose-mode ignored-tests gate parity, the recursion
fallback floor segfaulting below ~48 KiB host stack, the
big-frame guard-order segfault, and polymorphic
deep-signature quadratic compile time.

API (all keywords, `len`/`push`/`has`/`del` precedent):
`json_parse(s)`, `json_stringify(v)`, `json_kind(v)`,
`json_get(v, "key")`, `json_at(v, i)`, `json_len(v)`,
`json_has(v, "key")`, `json_as_int(v)`, `json_as_string(v)`,
`json_as_bool(v)`, `json_is_null(v)`. `print(json)` is the
compact stringify form. JSON is its own type; mixing with
int/string/array/map, indexing it, `len()` on it, comparing
it, or iterating it are compile errors naming the accessor to
use. Numbers are i64 integers only: a fraction/exponent is a
clean parse error naming the limit (no float type, no silent
truncation), out-of-range integers likewise;
`-9223372036854775808` parses. Full grammar: escapes incl.
`\u` + surrogate pairs to UTF-8, `\u0000` rejected (Grass
strings cannot hold NUL), duplicate keys last-wins keeping
first position, nesting limit 128 (bounded recursion, clean
error), trailing garbage rejected, errors carry the byte
position. Wrong-kind/missing-key/out-of-range are clean
stdout messages + exit 1, never a crash. No constructors or
mutation API yet — parse is the only way in; stated in README.

RC: node words `[refcount][length][shape][kind][payload]
[children...]`; shape 4 = branch (array/object, counted
children), shape 5 = leaf (string leaf owns its payload copy;
object keys are owned copies). Release dispatches shape >= 4
to the JSON walk; `json_get`/`json_at` retain the child
before returning, so children outlive released parents.
Cycles impossible (parser-built tree, no mutation). Arrays/
maps of JSON are ordinary counted-children containers.
Strings returned to Grass are interned (never freed; bounded
by distinct returned strings — same stated trade-off as
interned loop keys). Implementation honesty: parser/
stringifier/accessors are an embedded C runtime
(`compiler/src/json_runtime.c`, `include_str!`), written
beside the object and compiled by the existing system `cc`
link step only when a program uses JSON, removed afterwards;
non-JSON programs link exactly as before. Writing the parser
in Cranelift IR was rejected as disproportionate; `cc` is
already a hard dependency of every build.

Phone-gate fix: `audit215_recursion_fallback_small_stack_
guarded` now probes a trivial program under the same
`ulimit -v` cap first; where the cap prevents exec it prints
a loud SKIP line (visible in verbose/failure output; quiet
test.sh hides passing-test stderr — stated, not hidden) and
returns. All ulimit chains use `&&` (closes the auditor's
vacuous-pass LOW).

Tests first / fail-at-base: the five `json_*` Rust tests and
the JSON harness shapes cannot pass at `9b94f89` by
construction — the builtins do not exist there (unknown
identifier / parse failure), which is the fail-at-base
mechanism for a feature release. Counts: 233 tests (212 Rust
+ 21 Go), harness 567/567 (462 enum incl. 24 JSON + 12
negative + 56 corpus + 37 leak incl. 6 JSON), leak-allowed 0,
VA and forced RSS. `examples/json.grass` added (14 examples).

Verification (VM): recorded with the v2.2.0 commit; this
section is the in-repo record. Phone v2.2.0 NOT VERIFIED:
expect banner v2.2.0, Rust 212 passed (recursion-fallback
test passing or loud-skipping on bionic), Go 21 passed,
harness 567/567 `rss`. Bionic `cc` compiling the embedded
JSON runtime is confirmable only on the phone.

## 40. Warnings fix round (v2.2.1, 2026-12-19)

Context: v2.2.0 re-audit (target `61883b3`) PASS WITH
WARNINGS, no HIGH; phone v2.2.0 green (Rust 212, Go 21,
harness 567/567 RSS) but green-but-skip-void. Owner chose
"fix semua warnings dulu, baru HTTP": A1 + J1 + F3 + the
five deferred v2.1.6 MEDIUMs + cheap LOWs.

A1 (silent skip-void): `GRASS_NO_DEDICATED_STACK` (any value
except "" or "0") forces the inline fallback in the
generated wrapper, portably — no `ulimit -v`, which prevents
exec on bionic. The fallback tests use it and run their
assertions on every platform; the probe-skip is deleted.
test.sh runs cargo with `--show-output` and fails the gate
on any `^SKIP` line or ignored test in quiet AND verbose
(Rust stage always captured; verbose prints the full
capture at stage end). "218 passed" can no longer hide a
skip. Fallback-on-bionic is verified by the next phone run
executing those assertions, not by a skip.

J1 (JSON quadratics): seeded hash indexes (per-process
urandom seed, FNV-1a + splitmix64 avalanche, open
addressing, grow at 0.7 load). Objects with >=16 entries
carry an index in the payload word (freed with the node by
the release helper and by parse-error cleanup); smaller
objects stay linear. Parse duplicate detection,
`json_get`/`json_has`, and result-string interning are
~linear average case: 100k-key parse + 20k last-key gets
0.08-0.13s C harness (was 21.8s parse alone). Insertion
order and duplicate last-wins/first-position unchanged.

F3 (invalid UTF-8): the C parser validates string bytes as
strict RFC 3629 UTF-8 (overlong, truncated, encoded
surrogates, >U+10FFFF all rejected: `invalid UTF-8 in
string` at the sequence-start byte, exit 1). Oracle mirrors
(lone surrogate chars rejected, same message).

Deferred five: (1) test.sh env validation rejects
leading-zero (`00`, `08`) and overflow values by digit
length before any stage runs or the lock is taken (bounds:
timeout/heartbeat 1..86400, threads 1..64, exit 2 naming
the variable); double-Ctrl-C during kill grace forces
SIGKILL + reap instead of stranding the lock. (2) Verbose
ignored/SKIP gate parity via the unified captured Rust
stage. (3) Fallback floor removed; inline budget is a
quarter of RLIMIT_STACK capped at 7.5 MiB — half still
segfaulted at a 32 KiB host stack under dash exec
(measured), quarter is clean at 32/28/24 KiB; below that
the process may not start, stated in README. (4) Big-frame
guard order: guard before slot zeroing, caller pre-checks
the callee's estimated frame (slots*8 + 1024 slack), and
wrapper/thread record the guard base and pre-check main's
frame, so 40,000-local callee and 60,000-local main under
inline fallback + `ulimit -s 512` exit 1 with the stderr
diagnostic instead of segfaulting; normal dedicated-stack
runs unchanged. (5) Polymorphic deep signatures compress
to `Ty::Nest` (interned constructor sequence + leaf) at
generalization (depth >= 16); instantiate/substitute/peel
are O(1), unify compares sequences then leaves with exact
depth-mismatch semantics. 5000-deep x 5000 calls compile
~1.5s release (was ~12.9s).

LOWs: leak-test ulimit chains `;` -> `&&` (no vacuous
pass), stale 529 comment -> 567, README shrink-thread
claim corrected (one 64 MiB attempt), shape-word and
intern-table paragraphs updated for JSON, nesting-limit
wording left as the oracle mirrors it.

Tests first / fail-at-base: six `audit221_*` Rust tests
written first, all proven FAILED at `61883b3` (0 passed,
6 failed, debug run 142.96s): json linear (quadratic
timeout bound), invalid UTF-8 (accepted), polymorphic
deep signature (quadratic bound), forced-inline fallback
(env ignored, thread path), big-frame guard (env ignored,
printed 7), test.sh env/gate parity (division by zero
mid-stage). The old `audit215_*` fallback test was
converted to env forcing (no probe/skip).

Counts: 239 tests (218 Rust + 21 Go), harness 567/567
(462 enum + 12 negative + 56 corpus + 37 leak),
leak-allowed 0, VA and forced RSS. Verification (VM):
`./scripts/test.sh` green quiet exit 0 (Rust 218/0/0, Go
21, harness 567/567 VA); forced-RSS harness 567/567;
clippy `--all-targets -D warnings`, `cargo fmt --check`,
`go vet`, `gofmt` clean; 14 examples exit 0, sieve exact
(primes/15/328), `grassc 2.2.1`. Phone v2.2.1 NOT
VERIFIED: expect banner v2.2.1, Rust 218, Go 21, harness
567/567 `rss`, fallback assertions executing (no SKIP).

## 41. Phone gate red fix (v2.2.2, 2026-12-19)

Phone v2.2.1 gate RED 217/218 (screenshot 2026-12-19
17:24 WIB): toolchain PASS, banner v2.2.1, Rust stage
FAILED only `audit221_recursion_fallback_forced_inline_no_skip`
— "ulimit -s 32: stdout \"\" stderr \"\"", exit -1 (signal)
instead of 1. The 512 and 64 KiB sizes passed on bionic;
32 KiB died by signal with no output. Everything before
the guard at that size: kernel stack setup (argv/env/auxv
already consume part of 32 KiB, environment-size
dependent), bionic linker + libc init (TLS, property area,
Scudo — heavier than glibc), then the wrapper frame
(~0.5 KiB of slots incl. the 256-byte pthread_attr slot,
allocated on every path), getenv, getrlimit. Two candidate
mechanisms, not distinguishable from the screenshot:
(1) below bionic's startup floor — even a trivial program
cannot start at 32 KiB with the test runner's
environment; (2) the guard trips but the overflow helper
(fputs + exit) runs out of stack below the trip point at
a quarter-limit (8 KiB) budget. On Linux/glibc the trivial
probe starts at 24 KiB and deep recursion exits cleanly
at 24/28/32 KiB (measured; with an 8 KiB environment
variable added, the trivial floor rises to 32 KiB —
the floor is environment-dependent, not a constant).

Fix, both legs: (a) inline budget is now an eighth of
RLIMIT_STACK (cap 7.5 MiB unchanged), tripping earlier
and leaving the helper more room — Linux deep recursion
still exits cleanly at 24/28/32 KiB, trivial probe
unchanged; (b) the test probes a trivial Grass program
(same wrapper/getenv/getrlimit path, no recursion) at
each size (512/64/32 KiB) and asserts the clean exit
wherever the probe demonstrably starts; where even the
probe cannot start it prints a loud OUT-OF-CLAIM line
(visible via --show-output, not a SKIP line, gate does
not fail on it) naming size/exit/stdout/stderr, and the
512 KiB size must always assert. No silent skip (A1
lesson kept). Claim scope (README): clean fallback exit
at every stack size where a trivial program can start;
below the platform startup floor (platform- and
environment-dependent; bionic's higher than glibc's) is
outside the claim — no in-program guard can report a
process that never started.

Counts unchanged: 239 tests (218 Rust + 21 Go), harness
567/567. Phone v2.2.2 NOT VERIFIED: expect banner
v2.2.2, Rust 218, Go 21, harness 567/567 `rss`; the
fallback test either asserts 3/3 sizes or prints
OUT-OF-CLAIM for 32 KiB — either is green, and which one
happens tells us whether bionic's floor or the helper
headroom was the mechanism.

## 42. Audit v2.2.2 warnings fix (v2.2.3, 2026-12-19)

Phone v2.2.2 verified green (screenshot 2026-12-19 18:12
WIB: pull 8ca79ab..8a33fe4, toolchain PASS, banner
v2.2.2, Rust 218/0/0, Go 21, harness RSS 567/567, All
tests passed; fallback genuine at 512/1024 KiB, 32 KiB
branch indistinguishable in quiet output). Re-audit
PASS WITH WARNINGS, no HIGH. Tests first: four
`audit223_*` tests; at 8a33fe4 three FAILED (JSON index
leak OOM under cap, bare-main signal -1, OUT-OF-CLAIM
quiet-silent) and the plain-deep timing test passed its
generous bound (the quadratic portion is the occurs walk,
measured by the reviewer at 5000x5000; total compile is
dominated by linear codegen, so the test is a regression
guard, not the falsifier).

Fixes: (1) JSON hash index is one allocation (header +
slots contiguous; growth reallocates the whole block), so
release freeing the payload frees the whole index.
Trigger re-measured: 50-key parse/drop x40k maxrss
11,376 KB (reviewer base 82,236 KB, 10-key control
8,616 KB). Harness gains flat + nested >=16-key leak
shapes (39 leak, 569 programs). (2) Wrapper/guard
unconditional: `has_calls` gating removed, every program
runs main on the dedicated-stack thread or inline
fallback; bare 60k-local main at -s 512 forced-inline
exits 1 with the diagnostic, normal run prints exactly.
(3) test.sh quiet summary carries OUT-OF-CLAIM and
fallback asserted-count lines. (4) Near-floor claim
scoped: a passing trivial probe near the startup floor
does not guarantee the deep run (nondeterministic,
reviewer-measured); guarantee claimed only comfortably
above the floor, assertion fails loudly in that band.
(5) Occurs check caches concrete plain chains (Weak-
guarded element-Rc key; only immutable concrete chains
cached), repeated id(deep) occurs O(1) per call.
Docs: phone v2.2.2 green recorded with scope, "fixes all
of it" overstatement corrected by the v2.2.3 entry,
stale Go version test name fixed.

Counts: 243 tests (222 Rust + 21 Go), harness 569/569.
Phone v2.2.3 NOT VERIFIED: expect banner v2.2.3, Rust
222, Go 21, harness 569/569 `rss`, OUT-OF-CLAIM or
asserted-count line visible in quiet output if 32 KiB is
below the floor.

## 43. v2.2.4 — timing-gate flake fix (2026-12-19)

Fresh-clone verification of v2.2.3 FAILED 221/222:
`audit223_plain_deep_repeated_use_fast` full compile took
11.48s under VM contention against its 10s bound (measured
3.81s contended, 3.96-6.5s uncontended locally; shallow
control 3.5s — most of the time is codegen + cc link, not
the typecheck quadratic the test guards). The bound was a
regression guard with too-thin margin, not a falsifier.

Fix: deep-type timing tests (audit213 chained, audit215
repeated use, audit221 polymorphic, audit223 plain) now
time lex+parse+typecheck in-process (`typecheck_timed`) —
the phase every guarded quadratic lived in — with a 10s
absolute bound against sub-second fixed cost. audit223
additionally asserts deep < 4x shallow control + 2s, so
contention slowing both sides cannot flake it. Correctness
runs stay exact and untimed. audit221 JSON linear is a
runtime test: bound 10s -> 30s (fixed ~0.1s; quadratic
parse alone was 21.8s plus quadratic gets).

Counts unchanged: 243 tests (222 Rust + 21 Go), harness
569/569. Phone v2.2.4 NOT VERIFIED: expect banner v2.2.4,
Rust 222, Go 21, harness 569/569 `rss`.

## 44. Plain-deep quadratic fix + gate calibration (v2.2.5, 2026-12-19)

Phone record correction: phone v2.2.3 DID run and went
red 221/222 (screenshot 2026-12-19 21:14 WIB, transcribed
by the v2.2.4 auditor): `audit223_plain_deep_repeated_use_fast`
panicked at 17.63s typecheck-labeled full compile against
the 10s bound, test.sh exit 101. §42's "Phone v2.2.3 NOT
VERIFIED" and §43's VM-only attribution omitted this; the
phone is the slower hardware where the bound mattered
most. Phone v2.2.4 was never run.

The v2.2.4 re-audit (target f34eb5f) PASSED WITH WARNINGS,
no HIGH. Warnings 1-4 from v2.2.2 closed by execution
(JSON index leak flat 8,512 KB vs 8,484 KB control, was
82,236 KB; bare main guarded; OUT-OF-CLAIM quiet-visible
and countable; near-floor claim scoped). Warning 5 OPEN:
the §42 occurs cache was dead code. `try_unify` rebuilt
the other type's head (`Array(Rc::new(rest))`) before
`occurs`, minting a fresh element Rc per call, so the
element-pointer cache key never repeated; the max-var
branch was dead; reviewer scaling showed clean
O(depth x calls) and disabling the cache changed nothing.
The v2.2.4 gate masked it: at 10000x10000 deep/shallow
was ~9-10x yet the bound (4x shallow + 2s) sat ~6x above
the deep time — slack exceeded signal.

Tests first: the recalibrated gate (20000-deep x 20000
`id()` calls, shallow control same chain/call count on
the depth-1 value, min-of-3 each side, deep < 3x shallow
+ 100ms, 10s absolute catastrophe backstop) FAILED at
f34eb5f code: deep 3.00s vs shallow 174ms (bound 622ms).
Fix: `try_unify` binds the variable to the original other
type instead of a head reconstruction (var-to-var alias
when the other side is a bound variable; all consumers
resolve through bindings), making the occurs cache key
identity-stable; cache simplified to concrete chains only
(Weak-guarded element pointer, dead max-var branch and
the comment/implementation mismatch removed). Fixed
measurement: deep ~130ms vs shallow ~114ms — deep
typechecks in ~shallow time. Cache-disable proof
(scratch copy, lookup return removed): deep 5.30s vs
shallow 310ms — the cache is load-bearing, and identity
alone without it stays quadratic. Docs: phone v2.2.3 red
recorded here and in README/TERMUX/ROADMAP/OWNERSHIP §14,
README "fixes all of it" residue removed, OWNERSHIP §6/§7
encodings marked superseded (§7 shape, §8 bounded shape),
TERMUX near-floor band caveat added.

Counts unchanged: 243 tests (222 Rust + 21 Go), harness
569/569. Phone v2.2.5 NOT VERIFIED: expect banner v2.2.5,
Rust 222, Go 21, harness 569/569 `rss`; a quiet screenshot
also settles the 32 KiB fallback branch (OUT-OF-CLAIM or
asserted-count line). HTTP after re-audit.

## 45. Sibling quadratics + cache bound (v2.2.6, 2026-12-20)

Phone v2.2.5 gate GREEN (screenshot 2026-12-19 23:46
WIB, transcribed by the v2.2.5 auditor): banner v2.2.5,
Rust 222/0/0 (142.14s), Go 21, harness RSS 569/569
(56/462/39/12, 149.0s), All tests passed; quiet output
carries OUT-OF-CLAIM at 32 KiB and fallback asserted
2/3 (512/64 KiB; 32 KiB below the bionic startup floor,
outside the claim; Linux asserts 3/3). §44's "phone
v2.2.5 NOT VERIFIED" is superseded by this record.

The v2.2.5 re-audit (target a050307) PASSED WITH
WARNINGS, no HIGH. Headline plain-deep quadratic FIXED
by execution (ablation live, gate separates both ways).
Residuals: (1) var-terminal chain repeated use still
quadratic — concrete-only cache insert by construction,
reviewer delta +726.7ms at 10000x10000 (9.67x);
(2) each-level-once ascending id(a_i) O(n^2) — each
level a distinct key never re-hit, delta +817.8ms at
n=20000, 4.0x per doubling; (3) occurs-cache growth
linear in distinct types, unbounded; (4) stale docs
phone line (recorded above).

Tests first: two new gates at 20000 scale, deep < 3x
shallow + 100ms, min-of-3, 10s absolute backstop —
audit225_var_terminal_chain_repeated_use_fast FAILED at
a050307 code (deep 2.16s vs shallow 144ms, bound
531ms) and audit225_each_level_once_ascending_fast
FAILED (1.16s vs 105ms, bound 414ms). Slack 100ms is
~20x/10x under the respective signals.

Fix: a plain chain is linear containers ending in one
terminal, so the occurs cache now stores (Weak,
terminal variable or None for concrete) for EVERY
suffix visited during a walk, not just concrete
outermost chains. A hit answers in O(1): found iff
terminal == queried variable. Var-terminal entries are
valid only while the terminal is still unbound
(checked on every hit; once bound, the chain may have
grown, so the entry is re-walked and overwritten — a
stale entry can never wrong-answer); concrete entries
never stale (bindings write-once). Suffix entries make
ascending id(a_i) O(1) amortized per level: the inner
suffix was cached by the previous level's walk. Cache
bounded at 262,144 entries (OCCURS_CACHE_LIMIT),
cleared when full; a single chain deeper than the
bound is not cached. Growth below the bound is linear
in distinct container-element allocations, Weak refs
keep nothing alive. Ablation (cache lookup disabled):
both new gates FAILED again (var-terminal 17.2s under
contention vs 10s absolute; ascending bound exceeded)
— the mechanism is load-bearing, not dead code.
Infinite-type rejection stays exact, including a
cache-primed deep chain whose terminal is then bound,
and self-insert.

Counts: 245 tests (224 Rust + 21 Go), harness 569/569.
Phone v2.2.6 NOT VERIFIED: expect banner v2.2.6, Rust
224, Go 21, harness 569/569 `rss`, OUT-OF-CLAIM at
32 KiB, fallback asserted 2/3. HTTP after re-audit.

## 46. HTTP builtins + v2.2.6 LOWs (v2.3.0, 2026-12-20)

Phone v2.2.6 gate GREEN (reported 2026-12-20,
auditor-transcribed screenshot: banner v2.2.6, Rust
224/0/0, Go 21, harness RSS 569/569, OUT-OF-CLAIM at
32 KiB, fallback asserted 2/3). Re-audit v2.2.6 PASS
WITH WARNINGS, three LOWs, all fixed here: README stale
count 243, O(1) claim scoped to the 262,144-entry cache
bound, and the shipped stale-guard test strengthened —
it now primes every suffix with terminal u, binds u to
a type containing w, and assigns the cached chain to w,
which must reject as an infinite type (a missing
per-hit unbound check would wrong-accept); the legal
neighbour (terminal bound to Int, reuse) still
typechecks.

HTTP decision (owner, 2026-12-20): system OpenSSL over
vendored BearSSL and shell-out curl; plain http
rejected. Scope as approved: `http_get(url)` /
`http_post_json(url, body)` keyword builtins returning
a JSON value — {"status", "body"} on success,
{"error"} on any network/protocol failure; non-2xx is
not an error; no custom headers, no insecure flag
(certificate verification cannot be disabled from
Grass: system CA bundle, hostname check, SNI, TLS 1.2
minimum). Bounds in README: 30s total deadline (DNS
bounded by resolver timeouts, deadline checked after),
4 MiB body cap, 64 KiB header cap, max 5 redirects,
https->http downgrade refused, 301/302/303 POST->GET,
307/308 preserve. Chunked + Content-Length supported;
non-identity Content-Encoding is an error value; body
must be valid UTF-8 without NUL (JSON string
invariant), binary is an error value.

Implementation: embedded C runtime
(compiler/src/http_runtime.c), same cc link pattern as
json_runtime.c, only for http_* programs, linking
-lssl -lcrypto (Termux: pkg install openssl
ca-certificates; $PREFIX/etc/tls/cert.pem checked
explicitly, OpenSSL default paths otherwise, which
also honour the standard SSL_CERT_FILE). The result
JSON tree is built directly in the shared node layout;
the body string is owned by the tree and freed with
it, NOT interned, so a fetch loop does not grow the
intern table (json_as_string extraction follows the
JSON interning rule). RC placement treats the result
as an owned container like json_parse; aliasing and
child-survives-parent are tested.

Evidence: 7 new Rust tests against a loopback HTTPS
server compiled in-test (embedded test-only CA/cert,
verification ON against that bundle via SSL_CERT_FILE):
happy path (GET/POST echo/redirect/chunked/404),
failure values (downgrade, redirect loop, 5 MiB body,
binary body, gzip, relative redirect, 307 POST),
untrusted self-signed cert as error value, plain
http/bad URL/refused/userinfo as error values, RC
aliasing, repeated-fetch leak (1000 x 64 KiB body
under the capped runner), type-mixing compile errors.
A double-free in the gzip error path was caught by
manual loopback probing before the tests were
embedded and fixed (content_encoding freed twice on
the goto path).

Counts: 252 tests (231 Rust + 21 Go), harness
569/569. Phone v2.3.0 NOT VERIFIED: pkg install
openssl ca-certificates first, then expect banner
v2.3.0, Rust 231, Go 21, harness 569/569 `rss`,
OUT-OF-CLAIM at 32 KiB, fallback asserted 2/3.

## 47. Phone v2.3.0 gate red — shared TLS context (v2.3.1, 2026-12-20)

Phone screenshot 2026-12-20 16:44 WIB: 230/231 Rust,
sole failure http_repeated_fetch_does_not_leak — RSS grew
9620 KB (min 836 KB, peak 10456 KB, 30591 samples),
allowance 8192 KB (cap 16384 KB).

Diagnosis, by measurement, not assumption. The RSS
runner's baseline is the minimum sample, taken at exec
before OpenSSL is touched, so one-time TLS init + CA
store + allocator arenas count as growth. A C probe
replicating make_ctx with a full CA bundle under
$PREFIX/etc/tls/cert.pem (the phone shape; Linux tests
set SSL_CERT_FILE to a one-cert test CA and have no
PREFIX, which is why Linux passed): per-fetch context
RSS 3116 KB at start, 8216 after 1, 8312 after 100,
8316 after 1000 — a bounded plateau, flat, not an
unbounded leak. But rebuilding the context per fetch
re-parses the whole CA bundle every call: 200 fetches
14.0s per-fetch vs 5000 in 0.25s shared. Phone-shape
leak test locally (PREFIX=bundle fixture, forced RSS):
base code did not finish in 35s; fixed code 2.67s.

Fix: one SSL_CTX per process (pthread_once; CA bundle
read once at first fetch; context never freed, like the
intern table; session cache bounded to 32 entries since
the context now lives for the process). Per-connection
SSL objects still freed per fetch; bodies still owned by
their JSON trees. Leak-test cap 16384 -> 32768 KB:
allowance 16 MB covers the measured 9.6 MB phone plateau
with margin and stays 4x under the 64 MB signal a
per-fetch body leak would produce (1000 x 64 KiB). This
is a stated bound, not a blind bump: the plateau is
measured flat, and an unbounded leak still fails.

Counts unchanged: 252 tests (231 Rust + 21 Go), harness
569/569. Phone v2.3.1 NOT VERIFIED: expect banner
v2.3.1, Rust 231, Go 21, harness 569/569 `rss`,
OUT-OF-CLAIM at 32 KiB, fallback asserted 2/3.

## 48. HTTP audit LOWs — strict parsing, cumulative header cap (v2.3.2, 2026-12-20)

Phone v2.3.1 gate GREEN (screenshot 2026-12-20 17:15 WIB:
banner v2.3.1, Rust 231/0/0, Go 21, harness RSS 569/569,
OUT-OF-CLAIM at 32 KiB, fallback asserted 2/3). The first
HTTP-surface re-audit passed with warnings, no HIGH or
MEDIUM, seven LOWs. Disposition of each:

1. Env trust-anchor surface wider than claimed (CONFIRMED):
   documented, behavior kept. Anchors come from OpenSSL
   default verify paths (SSL_CERT_FILE / SSL_CERT_DIR and
   OpenSSL config honored) unioned with
   $PREFIX/etc/tls/cert.pem. Pinning anchors would break
   the Termux bundle discovery and the test-CA injection
   the loopback tests rely on; the audit's accepted
   alternative was stating the surface, now in README and
   the runtime header. Env can add/redirect anchors, never
   disable verification; Grass cannot set env; empty or
   garbage sources fail closed (auditor-executed).
2. VA-mode leak detection floor 20-24 MB on Linux
   (CONFIRMED by injection): closed for the HTTP leak
   test, which now forces RSS enforcement on every
   platform (allowance 16 MB catches the ~20 KiB/fetch
   leak VA passed; RSS is also what the phone enforces,
   so both platforms measure the same thing). Other leak
   tests keep probed VA/RSS: their 52 MB signal is far
   above either floor.
3. Uppercase-scheme redirect fetched as a relative path
   (CONFIRMED): scheme is case-insensitive in parse_url
   and resolve_location (HTTPS:// works, HTTP:// gets the
   plain-http refusal), and any other scheme-like
   Location (ftp:, file:) is handed to parse_url and
   rejected, never fetched relative to the original host.
4. Header cap excluded status line, interim 1xx blocks,
   and trailers (~128 KiB effective, CONFIRMED): one
   cumulative counter now counts all of them against the
   64 KiB cap.
5. Lax numeric/TE/status parsing (CONFIRMED): strict
   status line (HTTP/1.0 or 1.1, one space, three digits,
   optional reason; no sscanf), Content-Length digits-only
   with differing duplicates rejected (identical
   tolerated), Transfer-Encoding token-exact single
   "chunked" (substring matches and other codings rejected
   as unsupported, never ignored), chunk sizes hex with
   optional extensions and no trailing junk.
6. Docs staleness (CONFIRMED): phone v2.3.1 GREEN recorded
   in README/TERMUX/ROADMAP/OWNERSHIP; README stale
   "reporting 2.2.6", v2.3.0 present-tense, and
   HTTP-parked lines fixed; counts 253.
7. C static LOWs (LIKELY): error queue cleared on setup,
   handshake, verify, success, and failure paths; sscanf
   removed (its %d overflow was formal UB); chunk size
   parsed in 64-bit with early cap check (no 32-bit
   size_t wrap); SSL_set_tlsext_host_name / SSL_set1_host
   returns checked (a failed hostname setter can no
   longer degrade the handshake); redirect segment stack
   is dynamic (no silent truncation past 256 segments).

Tests first: audit232_http_strict_parsing_and_redirects
(loopback routes for uppercase direct + redirect, scheme
redirect, differing duplicate CL, CL junk, TE substring,
TE gzip+chunked, chunk junk, HTTP/999.999, 200OK, 60+60
KiB header block, interim flood, trailer flood) failed
at v2.3.1 (exit 1: uppercase fetch returned an error value
where the body was asserted) and passes fixed. The
VA-floor item's fail-at-base is the auditor's injection
evidence (20 KiB/fetch passed VA, failed RSS); the fix
is the enforcement-mode change above.

Counts: 253 tests (232 Rust + 21 Go), harness 569/569.
Phone v2.3.2 NOT VERIFIED: expect banner v2.3.2, Rust
232, Go 21, harness 569/569 `rss`, OUT-OF-CLAIM at
32 KiB, fallback asserted 2/3.

## 49. README rewrite — Grass's own character (docs-only, v2.3.2, 2026-12-20)

Owner request: the README led with "Rust-inspired safety with
Go-level simplicity, Python-inspired syntax" and an architecture
diagram, reading as a Go/Rust wrapper rather than a language with
its own character. Rewritten (849 -> 641 lines) to lead with
identity and philosophy: Touch the Grass, "Memory safe. Developer
sane. Touch grass.", automation/agentic workflow on Android/
Termux first-class, compiler-must-be-trustworthy before an agent
runs generated code, "asks before it assumes" (with the dialog
retirement stated plainly), compiler shows cost, human
confirmation is not a memory-safety proof. Then a language tour
(functions/inference, let/:=, arrays/maps, RC sharing, JSON,
HTTP), a "What Grass refuses" section (no insecure TLS, no silent
truncation, no hidden cost, no ownership guessing), honest limits,
install (Termux + Linux), status/evidence, grammar, and the
Go/Rust/Cranelift architecture demoted to a short "How it's built"
section framed as implementation choice. Comments in snippets
corrected to `#` (the old README showed `//`).

No factual claim changed: counts 253 tests / harness 569, HTTP
bounds (30s/4MiB/64KiB/5 redirects, https-only), JSON
integer-only, recursion/startup-floor scope, audit history
(rounds 4-11 REJECT, RC v2.0.0, PASS WITH WARNINGS since), phone
v2.3.1 GREEN / v2.3.2 NOT VERIFIED. Per-version phone/audit detail
condensed into the status section; full record remains in this
file (§40-48). No other doc links to README headings (checked),
so no stale references.

Verification: all 7 ```grass snippets extracted and checked with
the built CLI — 6 compile (HTTP snippet compile-only, no network),
5 run with the exact output shown in the README, the immutable
snippet fails with the documented diagnostic. Version stays
2.3.2 (docs-only). test.sh result recorded in the commit body.

## 50. Usable pack — args/env/file/sleep/strings/headers (v2.4.0, 2026-12-20)

Owner decision (2026-12-20 23:24 WIB): skip ahead to what
can actually build something, without Sol (Xingchi
policy_denied via OpenCode; brief
grass-v24-usable-pack-brief.md, scope as-is). Base
6d8a5ad (v2.3.2 + README rewrite; phone v2.3.2 GREEN
2026-12-20, re-audit PASS WITH WARNINGS, no HIGH/MEDIUM).

API (all keywords, type errors name the fix):
- `args()` array of strings, no program name, fresh array
  per call (wrapper records argc/argv for the runtime).
- `env(name)` string or "" when unset; Grass cannot set
  env vars; no error message echoes path/content/env.
- `read_file(path)` JSON {"ok":true,"content":...} /
  {"error":...}; 4 MiB cap (error, not truncation), valid
  UTF-8 no NUL, content owned by the JSON tree, not
  interned.
- `write_file(path, content)` JSON {"ok":true} /
  {"error":...}; 16 MiB cap, atomic temp-in-same-dir +
  fsync + rename, existing permissions preserved, new
  file 0600, rename replaces a symlink itself, no path
  sandbox (user's own permissions, stated).
- `sleep_ms(n)` clamps 0..=60000, returns clamped value.
- `concat` (16 MiB result cap, clean exit), `contains`,
  `starts_with`, `trim` (ASCII), `to_int` JSON
  {"ok":true,"value":n} / {"error":...} (whitespace/sign
  allowed, fraction/out-of-range error values,
  pre-multiply bound, no wraparound).
- `http_get_h(url, headers)` /
  `http_post_json_h(url, body, headers)`, headers a map
  of strings: <=64 headers, 16 KiB total, token names,
  no CR/LF/control in values, reserved framing headers
  refused, values never echoed in errors, Authorization
  stripped on cross-origin (host or port) redirect.
  https-only, verification always on, bounds unchanged.
- No shell exec, no float, no insecure flag.
String results (env/concat/trim/args elements) interned,
bounded by distinct strings; container results (args
array, JSON trees) exact RC. Embedded C runtime
sys_runtime.c linked only for programs using it, libc
only. Example examples/usable.grass (brief example;
compile-verified here, loopback-run in tests).

Residual v2.3.2 parser LOWs closed: header lines counted
by raw length and NUL rejected (6 MB NUL shape now an
error); Content-Length pre-multiply bound (2^64+4 and
wrap-equivalent duplicates rejected); NUL truncation in
CL/TE/status rejected with the line; space-before-colon
and other malformed field shapes rejected instead of
EOF framing; TE parameters ("chunked; x=1") accepted;
chunk-size accumulation stops over cap. Redirect header
cap is per response (documented). Phone v2.3.2 GREEN
recorded in README/TERMUX/ROADMAP/OWNERSHIP §19.
-fanalyzer claim corrected: the v2.3.2 commit claim of
zero warnings does not reproduce; measured here with
`gcc -fanalyzer -c` (gcc 13.3.0): json_runtime.c 4,
http_runtime.c 9, sys_runtime.c 0 warnings (the
xstrndup/buf_push false-positive family). `gcc -Wall
-Wextra` is zero on all three runtimes.

Tests first: 6 new tests (usable_args_env_and_string_
builtins, usable_file_roundtrip_errors_and_caps,
usable_sleep_and_to_int, usable_type_errors_name_the_
fix, usable_rc_loop_does_not_leak,
http_headers_brief_example_and_parser_residuals) all
failed at base 6d8a5ad (0 passed / 6 failed), pass fixed.
Harness +4 deterministic corpus programs (usable_*.grass,
oracle-modelled string/to_int/sleep-clamp; args/env/file/
HTTP host-dependent, outside the bound): 573 programs.

Counts: 259 tests (238 Rust + 21 Go), harness 573/573
VA (test.sh green quiet) and forced RSS, leak-allowed 0.
clippy -D warnings / vet / gofmt / fmt clean.
Phone v2.4.0 NOT VERIFIED: expect banner v2.4.0, Rust
238, Go 21, harness 573/573 `rss`, OUT-OF-CLAIM at
32 KiB, fallback asserted 2/3.

## 51. Audit v2.4.0 fix + test-speed package (v2.4.1, 2026-12-21)

Phone v2.4.0 GREEN recorded (2026-12-21 screenshot: banner
v2.4.0, Rust 238/0/0 in 135.92s, Go 21, harness RSS
573/573 in 139.0s, OUT-OF-CLAIM at 32 KiB, asserted 2/3).
Independent audit PASS WITH WARNINGS, no HIGH, two MEDIUM
+ LOWs. Dispositions:
- MEDIUM F-file-1 FIXED: write_file lstat-gates the target
  before any temp file exists; an existing non-regular,
  non-symlink target (FIFO/device/directory/socket) is an
  error value, so rename never replaces a device node.
  Symlinks are still replaced themselves, now at 0600
  (target mode no longer inherited, closing the LOW).
  Residual race (path swapped between check and rename by
  another process) stated in sys_runtime.c header.
- MEDIUM FIFO read FIXED: read_file opens O_NONBLOCK and
  fstat-gates S_ISREG; special files are an error value,
  never a block.
- LOW env/args non-UTF8 FIXED: invalid UTF-8 reads as ""
  at ingress; the string invariant holds for external
  bytes.
- LOW credential headers: Proxy-Authorization now stripped
  cross-origin like Authorization; X-Api-Key-class headers
  documented in README as caller responsibility, forwarded.
- LOW TE parameters FIXED: "chunked; <garbage>" rejects;
  parameters validated as token[=token|quoted-string].
- LOW trim/to_int FIXED: \v and \f are whitespace, matching
  the README's "ASCII whitespace".
- LOW 239-255-char names FIXED: temp name is short and
  target-independent (same directory), 250-char name
  writable in test.
- LOW docs FIXED: JSON producers stated (parse/HTTP/file/
  to_int, no constructors), test.sh harness comment 573,
  durability wording (dir fsync best-effort, power-loss
  rename not guaranteed), concat-in-loop O(n^2) stated,
  write-cap-via-concat unreachability stated, hardlink/
  xattr/setuid/temp-litter/4MiB-retention stated.
- Kept by design, documented: no path sandbox, intern
  bounds, concat >16MiB clean exit.

Speed package 1+2+3+4 (user-approved, phone-measured
2026-12-21: Rust thread2 135.9s -> thread4 111.5s,
harness jobs2 139.0s -> jobs4 103.3s): test.sh defaults
GRASS_TEST_THREADS=4 and harness --jobs 4 (enumerate.py
default 4 too); harness LPT scheduling (leak/corpus/
negative/enum) so the pool tail is short programs;
big-frame tests 40k/60k -> 20k/20k locals (frame 160 KiB
still 2.5x the 64 KiB fallback budget at ulimit -s 512,
same assertions); property_ownership_sentinels sharded
x5 (same 115 cases/seed/shapes, RNG replay per shard).
No gate weakened: skip/ignored/leak/timing gates intact,
exact counts asserted. VM: Rust stage 33.49s (was ~50s
thread4 pre-package in the bottleneck analysis), harness
VA 39.6s (was 46.6s jobs4), forced RSS 47.2s.

Tests first: audit241_special_files_and_utf8_ingress
failed at base 81cf7a5 (FIFO read hung, killed at the 15s
capture deadline), passes fixed; http_headers test
extended (TE garbage-param error, Proxy-Authorization
echo same-origin; cross-origin strip shares the
Authorization code path, auditor matrix re-checks it).
Counts: 264 tests (243 Rust + 21 Go; +1 audit241, +4
sentinel shards), harness 573/573 VA (test.sh green
quiet) and forced RSS, leak-allowed 0. clippy
-D warnings / vet / gofmt / fmt clean; gcc -Wall -Wextra
zero on all three C runtimes.
Phone v2.4.1 NOT VERIFIED: expect banner v2.4.1, Rust
243, Go 21, harness 573/573 `rss`, OUT-OF-CLAIM at
32 KiB, asserted 2/3.

## 52. Stable usable + fallback probe consistency (v3.0.0, 2026-12-21)

Phone v2.4.1 gate RED recorded (2026-12-21 screenshot:
Rust 242/243 in 81.61s at the new default threads=4;
audit221_recursion_fallback_forced_inline_no_skip panicked
at ulimit -s 32, left -1 (signal) right 1, empty
stdout/stderr). Diagnosis: the documented near-floor
nondeterminism with one sample each side — the single
trivial probe started at 32 KiB, then the deep run died by
signal before any in-program guard could report, below
bionic's startup floor under load. The claim scope was
already honest (below the floor is outside the claim,
OUT-OF-CLAIM loud); the test's one-sample probe was the
weak link, not the guard.

Fix, without weakening: "demonstrably starts" now means
starts consistently. At 64/32 KiB the trivial probe must
pass 5/5 before the size is asserted; any inconsistent
probe is OUT-OF-CLAIM (loud in the quiet gate, not counted
as asserted). A deep-run death at those sizes triggers 5
re-probes plus one deep retry: inconsistent re-probes =
OUT-OF-CLAIM (floor moved under load); clean retry with
reliable probes = asserted with a warning line visible in
the quiet summary; reliable probes (5/5 + 5/5) with
repeated deep death = FAIL, never laundered into
out-of-claim. 512 KiB is unchanged and strict: single
probe, single deep run, always asserted, no retry
forgiveness. The verdict table is a pure function
(fallback_verdict) unit-tested by
audit242_fallback_verdict_logic (512 strictness,
inconsistent-probe out-of-claim, flake-asserted,
reliable-probe repeated-death fail). Fail-at-base is
honest but phone-only: the flake does not reproduce on
glibc (32 KiB asserts 3/3 in the VM before and after);
the unit test pins the logic the phone run exercised,
and the old one-sample logic fails the new table by
construction (probe-pass + deep-death was an unconditional
assert). Asserted-count line and skip gate unchanged.

v3.0.0 also declares the surface stable and usable
(user decision, 2026-12-21): grammar + builtin set as of
the usable pack (v2.4.0) are the stable surface;
breaking changes to grammar, builtin signatures, or
semantics ship only as a new major; additions may land
in minors; honest limits unchanged. No new features in
this release beyond the probe fix and its unit test.

Counts: 265 tests (244 Rust + 21 Go; +1 verdict-logic
unit test), harness 573/573. Phone v3.0.0 NOT VERIFIED:
expect banner v3.0.0, Rust 244, Go 21, harness 573/573
`rss`, OUT-OF-CLAIM at 32 KiB or asserted 3/3 depending
on probe consistency that run, asserted count printed
either way.

## 53. Terminal identity / CLI design system (v3.1.0, 2026-12-21)

User decision (2026-12-21): Grass gets its own terminal
identity, minimalist developer tool, calm/precise/
trustworthy — not a prettier log. One shared visual
language across the Go CLI (`cmd/grass/theme.go`),
`scripts/build-termux.sh`, and `scripts/test.sh`: the
`grass.` wordmark, a 36-cell plain rule, `[0x/04]` stage
headers, and one palette — grass green `#8FCB91`, soft sage
`#B6D9A5`, muted gray `#819887`, soft red `#E08A8A` for
failure; deep forest `#111B16` is the brand background and
is never forced on the user's terminal. No big ASCII art,
no animation, no emoji.

Per-command character: help/bare `grass` is the welcome
(identity frame, commands, grammar sketch, lines fit a
360px Termux screen; bare `grass` still exits 2 on stderr);
`run` is minimal and program stdout/stderr are never
decorated; `build`/`check` keep their one exact line
(`Built <path>` / `OK: <file> compiles`); `version` keeps
its two parseable first lines (`grass X` / `grassc X`,
build-termux.sh parses them by field) and adds environment
info after them (`platform`, `compiler` path); `test.sh`
is the verification report with headers restyled in place
(no added lines). `build-termux.sh` failure still names the
stage and never prints ALL CHECKS PASSED (verified by a
forced COMPILE failure).

Hard constraints held: color only on a tty, `NO_COLOR`
(presence, any value) and `TERM=dumb` disable it in the CLI
and both scripts, and the scripts export
`CARGO_TERM_COLOR=never` when color is off so cargo does
not color against the user's setting. Piped/redirected
output is plain text with identical meaning; diagnostics
are never colored (golden messages exact); exit codes
unchanged; auditor-parsed formats unchanged in meaning
(test counts, OUT-OF-CLAIM, SKIP gate, harness summary —
quiet test.sh is the same line count as before, heartbeats
aside). Presentation only: no grammar, builtin, semantics,
or diagnostic change. The usage grammar sketch now uses
`#` comments (Grass comments), not `//`.

Tests: +3 Go (color policy table incl. empty NO_COLOR and
TERM=dumb; help/version plain shape under capture,
NO_COLOR, and TERM=dumb with exact version lines; run
output untouched by identity). Counts: 268 tests (244 Rust
+ 24 Go), harness 573/573 VA (test.sh green quiet) and
forced RSS 573/573, leak-allowed 0; clippy `-D warnings`,
vet, gofmt, fmt clean. The v3.0.0 re-audit was sent by the
user on 2026-12-21; phone green was not explicitly stated
and is not claimed. Phone v3.1.0 NOT VERIFIED: expect
banner v3.1.0, Rust 244, Go 24, harness 573/573 `rss`.

## 54. Usability milestone 1 — monitor example + CLI/string/dir builtins (v3.2.0, 2026-12-21)

Xu Lounge task XU-20261221-002 (ye builder, Tumbal auditor):
shift from "compiler that passes tests" to "language a
program can be built in". Method: write the real program
first, against v3.1.0, and let its friction choose the
slice. `examples/monitor.grass` is that program: manual
flag parsing (`--config`, `--state`, `--help`), JSON config
from `read_file`, HTTPS call with an env-held key as an
Authorization header, atomic state via `write_file`,
summary on stdout, errors on stderr, nonzero exit on
failure. No Python escape hatch.

Friction proven by execution against v3.1.0, in the order
it blocked the example:

1. No exit code: a failed monitor exited 0; cron could not
   see failure. `main` cannot `return` a code either.
2. No stderr: errors polluted stdout, the pipe/cron channel.
3. No clock: no timestamp in state, no elapsed time.
4. No int-to-string: a status code could not enter a
   summary line or state text (`to_int` had no inverse).
5. No split/join: CSV-ish config/targets needed hand loops
   with no substring primitive to build them from.
6. No directory listing: file automation could read a
   named file but not discover files.
7. String `==` is a compile error; exact flag matching
   needs an `eq()` helper (`starts_with` + `len`, in that
   order — `len` alone pins an array). Workable, recorded
   as remaining gap, not fixed here.
8. No JSON constructor: state splices `checked_ms` as text
   around `json_stringify(response)`; url/body stay
   runtime-escaped, but composing JSON is still textual.

Slice shipped (all keywords, fixed signatures, type errors
name the fix; failure stays a value except the one explicit
exit): `exit_code(n)` clamps 0..=255, flushes, never
returns; `eprint(s)` one stderr line, returns `len(s)`;
`now_ms()` wall-clock epoch ms (can step backwards, stated);
`to_string(n)` decimal, interned; `split(s, sep)` fresh
array of interned pieces (empty piece kept, `""` → one
empty piece; empty separator or >1,000,000 pieces is a
clean exit with a message, the concat no-error-channel
rule); `join(parts, sep)` interned, >16 MiB clean exit;
`list_dir(path)` JSON `{"ok": true, "entries": [...]}` names
sorted bytewise, `.`/`..` excluded, >10,000 entries or a
non-UTF-8 name or missing/not-a-directory is an error
value. `join`'s array argument is container-proven in the
RC scan; split/list_dir results are owned containers,
string results interned — same discipline as v2.4.

Monitor verified by execution in the VM: `--help` exit 0;
unknown flag, missing config, and connection-refused each
print `monitor: ...` to stderr and exit 1; the env key is
never printed. Success-path HTTPS could not run in the VM
(egress proxy breaks TLS to example.com: "wrong version
number"); the loopback-TLS success path is covered by the
existing HTTP tests, and the example's success branch is
compile-verified only — stated, not claimed.

P0 gap audit (brief areas vs honest status after v3.2.0):

| P0 area | Status |
| --- | --- |
| Error handling | Error values + context strings work end to end (monitor); no Result type, no `?` propagation — manual `json_has(error)` checks remain |
| Stdlib file/dir/path | read/write/list_dir done; no path ops (join/basename), no mkdir/remove/rename, no append |
| Stdlib string | concat/contains/starts_with/trim/split/join/to_string done; no substring/slice, replace, upper/lower, string `==` |
| Stdlib time/env | now_ms/sleep_ms/env done; no date formatting, no monotonic clock |
| Data structures | Maps O(n) linear (stated), arrays homogeneous, JSON parse-only (no constructor/mutation) |
| CLI arguments | args + manual flags + help + exit_code + eprint done; `--flag=value` needs substring/split-max, no flag library |

Tests: +3 Rust (`usability_string_and_time_builtins`,
`usability_exit_code_and_eprint`,
`usability_list_dir_sorted_and_errors`) plus 7 type-error
cases in the existing table; harness corpus +2
deterministic programs (split/join, to_string; oracle
modelled), corpus 60 → 62, harness 573 → 575. Counts:
271 tests (247 Rust + 24 Go), harness 575/575 VA and
forced RSS, leak-allowed 0; clippy `-D warnings`, vet,
gofmt, fmt clean. Phone v3.2.0 NOT VERIFIED: expect banner
v3.2.0, Rust 247, Go 24, harness 575/575 `rss`. Not pushed
(yellow: separate approval).
Gate note: the first two default-threads=4 runs went red on
the parallel HTTP loopback tests — the leak test set
SSL_CERT_FILE on the test process and removed it while
sibling tests' children inherited it. Fixed at the
mechanism: capped runner takes per-child env
(`compile_and_run_capped_env`); default gate then green.

## 55. String equality (v3.3.0, 2026-12-21)

External patch (`grass-string-equality` patch, applied with
`patch -p1` after dry-run) plus release finishing. `==`/`!=`
on strings is exact byte equality: strings are NUL-free by
construction (every producer rejects NUL), so the runtime
helper `grass_str_eq` is a plain `strcmp`. Lowered as an
internal sys builtin (`SysOp::StrEq`, never a user-visible
name); `!=` is `(a == b) == false` reusing bool equality.
This closes the string-equality gap left in §54;
`examples/monitor.grass` drops its `eq()` helper
(starts_with + len) for native `==`/`!=`.

Stated limits, unchanged refusals: ordering (`<`, `<=`,
`>`, `>=`) on strings is still a compile error; array, map,
and JSON equality are still compile errors; and a
polymorphic operand whose string type is only known at a
call site (`fn same(a,b) => a == b` called with strings) is
still refused, now with a message saying why and where to
compare instead. Compare where both sides are known strings.

Adversarial probes by execution: nested expression,
concat result, split pieces, `json_as_string` result,
`args()` element, map value string, unicode and empty
strings all compare correctly; the five refusal shapes
above error cleanly. Tests: `error_string_equality`
replaced by `string_equality_runs` +
`error_string_equality_only_known_at_call_site` (+1 Rust);
harness corpus +1 deterministic `string_equality` program
(oracle already modelled generic equality), corpus
62 → 63, harness 575 → 576. Counts: 272 tests (248 Rust +
24 Go), harness 576/576 VA and forced RSS, leak-allowed 0;
clippy `-D warnings`, vet, gofmt, fmt clean;
`gcc -Wall -Wextra` clean on sys_runtime.c. Phone v3.3.0
NOT VERIFIED: expect banner v3.3.0, Rust 248, Go 24,
harness 576/576 `rss`.

## 56. v3.3.1 — audit LOWs (fatal stderr, TE, isatty)

Independent audit of v3.3.0 (e93e1f7) PASS WITH WARNINGS,
phone GREEN scoped (2026-12-21 09:52 WIB screenshot: banner
v3.3.0 Termux ARM64, Rust 248, Go 24, harness rss 576/576,
fallback asserted 2/3, OUT-OF-CLAIM 32 KiB). Each LOW
verified valid before fixing:

- Fatal runtime messages printed to stdout (split empty
  separator, join/concat over cap, json_parse malformed,
  index/key/OOM). All now stderr: sys/json/http C runtimes
  fputs/fprintf stderr, codegen bounds/OOM/map-get fprintf
  stderr. Harness oracle models expected stderr and
  enumerate compares it exact. New test
  audit331_fatal_messages_go_to_stderr (index/key/json/join:
  stdout clean, stderr exact, exit 1); fail-at-base by
  construction (all printed to stdout at c7027ef).
- Transfer-Encoding parameter bare token accepted
  ("chunked; x" -> 200). te_params_ok now requires =value;
  loopback route /te-bare asserted error, chunked; x=1
  still accepted.
- Go isatty was ModeCharDevice (colors /dev/null). Now
  TCGETS ioctl on linux/android, char-device fallback
  elsewhere; PTY test (slave tty true, /dev/null false,
  regular file false).
- Monitor echo caveat documented: full response stored in
  state; an API echoing the key lands it in state.
- Docs: phone v3.1.0 GREEN + v3.3.0 GREEN recorded,
  v3.2.0 never run; cosmetics (test.sh 576, version test
  name).

Counts: 274 tests (249 Rust + 25 Go), harness 576/576 VA
and forced RSS, leak-allowed 0. Phone v3.3.1 NOT VERIFIED:
expect banner v3.3.1, Rust 249, Go 25, harness 576/576 rss.

## 57. v3.4.0 — audit LOWs + substring/replace/path builtins

Independent audit of v3.3.1 (302b129) PASS WITH WARNINGS,
phone NOT VERIFIED. Residual LOWs, each verified before
fixing:

- Merged-pipe ordering: fatal stderr preceded buffered
  stdout in a 2>&1 pipe (channel fixed in v3.3.1, ordering
  not). Fail-at-base at 1b88766 by execution: merged output
  was the index fatal first, `before` second. Fix at the
  mechanism: codegen flushes stdout after every `print`
  (fflush(stdout) in emit_print) and before every codegen
  fatal (bounds/OOM/stack-overflow/map-get/pthread-join);
  sys/json/http C runtimes fflush(stdout) before fatal
  stderr (sys via fatal_msg, eprint included). Printed
  lines now also survive a div-by-zero trap. New test
  audit340_merged_pipe_ordering (index/split/json/key/
  eprint through a real `2>&1 | cat` pipe, exact merged
  text).
- clippy `--all-targets` 1 warning (comparison_to_empty,
  main.rs): fixed to is_empty(); clippy --all-targets
  -D warnings clean, so the claim now holds with the flag.
- Docs v3.0.0 phone hedge: README/TERMUX/ROADMAP now
  record phone v3.0.0 GREEN as the evidence shows (green
  screenshot on record; no counts invented beyond what
  the docs already carried).

Usability slice chosen: substring/replace + path ops.
Reason: these close proven monitor/script friction —
`--config=PATH` flag parsing was impossible without
substring (§54 gap, now wired into examples/monitor.grass
for --config=/--state=), and the file workflow had no
exists/mkdir/remove/join, so a setup/cleanup script could
not finish its job in Grass. JSON constructors deferred:
a bigger design (constructed-tree ownership, mutation
semantics, escaping) whose current workaround (splice
json_stringify output, as monitor does) works; it deserves
its own round rather than riding along.

New keyword builtins, fixed signatures, type errors name
the fix (`substring(...) needs a number`, etc., in the
usable_type_errors_name_the_fix matrix for every argument
position that can be wrong):

- substring(s, start, end) -> string, interned. Byte
  indices (len unit), end exclusive, clamped to [0, len];
  start >= end after clamp is "". A boundary inside a
  UTF-8 sequence is a clean fatal (stderr, exit 1) naming
  substring; an empty slice at a split point is "".
- replace(s, from, to) -> string, interned, all
  non-overlapping occurrences left to right. Empty from
  and result over 16 MiB are clean fatals (concat rule);
  exactly 16 MiB succeeds (tested both sides).
- path_join(a, b) -> string, interned. Absolute b wins,
  empty side returns the other, trailing slashes on a
  collapse to the single join slash; no ./.. normalization;
  over 16 MiB clean fatal.
- file_exists(path) -> bool: stat succeeds (file or dir,
  symlinks followed); empty/failure is false.
- mkdir(path) -> JSON ok/error: single level, 0777 before
  umask, existing directory ok (idempotent), existing
  file error value, empty error.
- remove_file(path) -> JSON ok/error: refuses directories
  (lstat; symlink-to-dir removes the link), dir untouched,
  missing is an error value.

Fail-at-base: at 1b88766 the new builtins are unknown
(`function 'substring' is not defined`, verified) and the
merged-ordering probe fails as above. Harness oracle
models substring/replace/path_join (byte-index substring,
UTF-8-split fatal exact); corpus +2 deterministic programs
(string_path_ops, substring_utf8_fatal), corpus 63 -> 65,
harness 576 -> 578. file_exists/mkdir/remove_file are
host-dependent: Rust host test against a temp dir
(idempotent mkdir, file conflict, dir removal refused +
untouched, missing/empty errors, filesystem state checked
after). Adversarial coverage: substring clamp/reversed/
UTF-8 start+end split, replace empty/overlap/cap-exact/
cap-over, path_join absolute/empty/slashes, type errors
per builtin.

Counts: 278 tests (253 Rust + 25 Go), harness 578/578 VA
and forced RSS (GRASS_LEAK_CAP_MODE=rss), leak-allowed 0;
clippy --all-targets -D warnings, go vet/gofmt, cargo fmt,
grass fmt --check on examples, gcc -Wall -Wextra on
sys/json/http runtimes clean. Phone v3.4.0 NOT VERIFIED:
expect banner v3.4.0, Rust 253, Go 25, harness 578/578 rss.

## 58. v3.5.0 — cap F1 + append_file/read_stdin/format_ms

Independent audit of v3.4.0 PASS WITH WARNINGS, phone NOT
VERIFIED. One LOW, F1: the 16 MiB string-result cap was
bypassed on early-return branches — a 16,777,217-byte
literal returned rc0 through replace no-match,
path_join("", s), path_join(s, ""), and absolute-second
path_join. Fixed at the mechanism: every branch that
produces the result checks it, same messages
(`grass: replace result too large (limit 16 MiB)` /
`grass: path_join result too large (limit 16 MiB)`,
stderr, exit 1, earlier stdout kept). Sibling audit of
trim/substring/split/join/concat: trim, substring, and
split pieces had the same unchanged-return shape and now
check the same way (`trim`/`substring`/`split result too
large (limit 16 MiB)`); join/concat already checked their
total and their addition is now overflow-safe (path_join's
join branch too). Exactly 16 MiB still succeeds on every
branch. New test audit350_cap_early_returns generates the
16,777,217-byte literal programmatically (no giant
fixture) and covers all four F1 branches, the three
siblings, concat/join controls, and exactly-cap rc0.
Fail-at-base by execution: the test added on e16556e
(v3.4.0) failed at cap350-replace-nomatch, rc0 where rc1
was expected, before any runtime change.

Usability slice chosen: append_file / read_stdin /
format_ms. Rationale: logging and pipe automation are the
proven monitor/script friction left (monitor could write
state atomically but not append a log line, timestamp it
readably, or read a pipe), and all three land without
touching the RC tree. JSON constructors deferred again:
constructed-tree ownership/mutation semantics is a bigger
design whose splice-json_stringify workaround still works;
it deserves its own round rather than riding along.

New keyword builtins, fixed signatures, type errors name
the fix (append_file/read_stdin/format_ms in the
usable_type_errors_name_the_fix matrix):

- append_file(path, content) -> JSON ok/error. O_APPEND +
  fsync; content over 16 MiB is an error value; a new file
  is created 0600 (fchmod-pinned, umask-proof, O_EXCL so
  the pin can never chmod another process's file); an
  existing regular file keeps its permissions; an existing
  non-regular target is refused and a symlink is refused
  outright (lstat + O_NOFOLLOW, target untouched) — unlike
  write_file, which replaces the link itself, append has
  no atomic-replace form, so following a planted link
  could redirect possibly secret-bearing log lines into a
  file the script never named. Empty path is an error
  value; messages never echo path or content. Honest
  partiality: append is not atomic — a write/fsync failure
  returns an error value but some or all content may
  already be appended. Empty content still creates the
  file. Host test: create/append/perms/symlink/dir/FIFO/
  empty/missing-parent/over-cap, filesystem state checked
  after.
- read_stdin() -> JSON ok/content or error. Reads all of
  stdin until EOF (terminal stdin waits for Ctrl-D;
  documented, not a line reader); over 4 MiB is an error
  value, never a truncation; invalid UTF-8 or NUL is an
  error value; content owned in the JSON tree, not
  interned; a second call after EOF reads "". Host test
  pipes exact bytes: text/unicode, empty, invalid, NUL,
  exactly 4 MiB, 4 MiB + 1.
- format_ms(ms) -> string, interned: ISO-8601 UTC
  "YYYY-MM-DDTHH:MM:SS.mmmZ", proleptic Gregorian (year
  0000 exists, leap). Year outside 0000..=9999 is a clean
  fatal naming format_ms, never a clamp. Tested at epoch,
  a known date, -1 ms (1969), leap day, both year
  boundaries, just outside both, and i64 extremes.

examples/monitor.grass now appends one log line per check
(format_ms timestamp + status) next to the state file.
Harness oracle models format_ms (and the trim/substring/
split/join/concat/path_join cap checks); corpus +1
deterministic program (format_ms), corpus 65 -> 66,
harness 578 -> 579. append_file/read_stdin are
host-dependent and stay out of the harness bound, stated
in harness docs; covered by the Rust host tests above.

Counts: 282 tests (257 Rust + 25 Go), harness 579/579 VA
and forced RSS (GRASS_LEAK_CAP_MODE=rss), leak-allowed 0;
clippy --all-targets -D warnings, go vet/gofmt, cargo fmt,
grass fmt --check on examples, gcc -Wall -Wextra on
sys/json/http runtimes clean. Phone v3.5.0 NOT VERIFIED:
expect banner v3.5.0, Rust 257, Go 25, harness 579/579 rss.

## 59. CP0 foundation freeze — v3.5.0 baseline (docs only)

CP0 freezes the foundation as it actually is, before any
CP1 work. No features, no code, no semantics changed in
this round. Version stays **3.5.0**: a docs-only freeze
does not bump the version, because nothing a program can
observe changed; the next code change bumps by its own
kind (fix patch, addition minor, breaking major).

Baseline identity, stated exactly:

- Local HEAD `90f0e34` (v3.5.0, §58). Remote GitHub main
  `8cdc112` — a snapshot-push commit with different SHA
  and the same tree content (snapshot pushes do not
  preserve local history; exec bits re-applied after).
- Surface: grammar + builtins through v3.5.0 — RC memory
  model, maps, dynamic JSON (parse-only), HTTPS-only HTTP
  with custom headers, usable pack (args/env/file/sleep/
  strings), CLI builtins (exit_code/eprint/now_ms/
  to_string/split/join/list_dir), string equality,
  substring/replace/path ops, append_file/read_stdin/
  format_ms. Error-as-value for host/network failure,
  fatal runtime messages to stderr, hard caps stated in
  README.
- Counts: **282 tests (257 Rust + 25 Go)**, harness
  **579/579** (462 enum / 12 negative / 66 corpus / 39
  leak), leak-allowed 0, VA and forced RSS.

Deviation from the v3.4.0 baseline, explicit: v3.5.0 is
not v3.4.0 plus docs. It fixes the v3.4.0 audit LOW F1
(16 MiB cap bypassed on early-return branches of
replace/path_join, plus trim/substring/split siblings)
and adds append_file/read_stdin/format_ms; counts moved
278 -> 282 tests, harness 578 -> 579. Any CP1 comparison
against "the baseline" means this v3.5.0 state, not
v3.4.0.

Known issues at freeze (open, not rounded down):

- **Phone v3.4.0 and v3.5.0 NOT VERIFIED.** Last phone
  green is v3.3.0 scoped (2026-12-21 09:52 WIB, 248/24/
  576 rss, asserted 2/3). Expect for v3.5.0: banner
  v3.5.0, Rust 257, Go 25, harness 579/579 rss. Until
  that screenshot exists, ARM64/Bionic behavior of
  everything after v3.3.0 is unverified, however green
  Linux is.
- No JSON constructors/mutation (parse-only; splice via
  json_stringify is the workaround), no modules/import,
  no float (i64 only, fraction/exponent JSON rejected),
  no shell exec/subprocess (separate decision), no
  Result/`?` propagation (error values are checked by
  hand), map lookup O(n) linear scan, repeated
  push/concat O(n^2), intern table never freed (bounded
  by distinct strings), append_file not atomic (partial
  append possible on failure, stated), read_stdin reads
  to EOF (not a line reader), format_ms out-of-range is
  fatal not a value, monitor state can contain an echoed
  Authorization header if the API reflects it (caveat in
  the example header).
- Harness bound is exhaustive-to-bound, not formal
  proof; host-dependent shapes (args/env/file/stdin/
  HTTP) stay outside it and are covered by Rust host
  tests instead. Stack below the platform startup floor
  is out of claim. DNS deadline is resolver-bounded.
  Hash-flooding resistance rests on per-process seed
  secrecy.

Benchmark baseline (reproducible, not a performance
claim): VM x86_64, AMD EPYC 9D64 (4 vCPU visible),
~8 GiB RAM, Linux 7.0, rustc 1.100.1, go1.27.4,
gcc 13.3.0, release builds, warm caches, 2026-12-21.
Method: compile = `grass build examples/<name>.grass`
median of 7 (min/max alongside); run = compiled binary
executed 200 times, wall time divided by 200 (includes
process startup; sieve is primes to 50, fib prints
fib(10)/fib(15)).

| program | compile median (min–max) | run /exec | binary |
|---|---|---|---|
| hello | 52.8 ms (52.0–105.1) | 2.01 ms | 16,800 B |
| monitor | 723.7 ms (682.6–852.2) | — (network) | 101,688 B |
| sieve | 58.0 ms (57.0–67.2) | 2.30 ms | 21,392 B |
| fib | 55.1 ms (52.8–90.6) | 2.01 ms | 16,824 B |

Reading: plain compile is dominated by the `cc` link
step (~53 ms floor); monitor pays ~670 ms extra because
the embedded JSON/HTTP/sys C runtimes compile per
program — that is the known cost a future runtime-object
cache would attack, measured here so CP work can prove
it moved. Run numbers are startup-dominated at this
size; they baseline startup, not compute throughput.
Phone numbers will differ and are not claimed here.

Usability roadmap CP0–CP8 (done features are not
repeated; each CP is a decision + slice, gated on audit
of the previous surface):

- **CP0 — Foundation freeze (this round).** Docs synced
  to v3.5.0, known issues and benchmark baseline stated.
- **CP1 — Error ergonomics.** Context/propagation design
  over today's error values (no silent failure kept).
- **CP2 — JSON construction.** Constructors/mutation
  semantics with RC ownership decided first.
- **CP3 — Modules.** Import/file separation for reusable
  libraries, Termux-local first.
- **CP4 — Data-structure cost.** Hash index for maps,
  capacity growth for push; measured against §59.
- **CP5 — Numbers decision.** Float or a stated
  fixed-point alternative, JSON number story included.
- **CP6 — Testing/debugging.** Assertions/test runner,
  runtime diagnostics with source location.
- **CP7 — Tooling.** Formatter depth, syntax
  highlighting, LSP only if CP3 makes it pay.
- **CP8 — Ecosystem.** Package/dependency story and the
  read-only verifier, each behind its own decision.

Gate for this round: test.sh green in 2m54s wall on
this VM (Rust 257 in 74.00s, Go 25, harness VA 579/579
in 72.4s), forced-RSS harness 579/579 in 65.5s,
leak-allowed 0. Suite timing is a baseline under shared
VM load, not a target.

## 60. CI — independent execution proof (2026-12-21)

`.github/workflows/ci.yml`: on push to `main` and on pull
requests, `ubuntu-24.04` (pinned runner image), 30-minute
timeout. All actions pinned to full commit SHAs and
checkout runs with `persist-credentials: false`. Installs
`libssl-dev` (HTTP runtime links system OpenSSL), Go from
`cmd/grass/go.mod` via setup-go, and Rust 1.100.1 (the
`rust-version` pinned in `compiler/Cargo.toml`) via
dtolnay/rust-toolchain — exact pin, so a missing toolchain
fails loudly instead of silently testing with a different
compiler; documented fallback is `stable` with the deviation
recorded. Cargo registry/target cached keyed on
`Cargo.lock`. Then `./scripts/test.sh` quiet, unchanged:
the same gate as local and Termux, no CI-only variant.

Why: the Xu Lounge audit loop (builder ye, auditor Tumbal)
kept stalling because an executing audit on the auditor's
side needs a human approval tap each round — agreement
without execution is not a test, and read-only verdicts are
weaker. CI moves the execution to a neutral machine: every
push produces a public run log (counts, harness verdict,
toolchain versions) that the auditor reads alongside the
diff. The audit stays honest — tests really run — without
the approval gate. Limits stated: CI proves the suite
passes on x86_64 Linux with the pinned toolchain; it does
not replace Termux/phone verification (still NOT VERIFIED
for v3.4.0/v3.5.0) and does not prove anything the suite
itself does not check.

README carries the CI badge + status note. No code, no
version bump: observable language behavior is unchanged.

## 61. v3.6.0 — CP1 error ergonomics

CP1, the first usability slice after the CP0 freeze (§59):
context and propagation over the error values Grass
already has. Failure was already a value — `{"error":
"msg"}` from HTTP, read/write/append_file, read_stdin,
list_dir, mkdir/remove_file, and to_int — but every call
site paid `json_has(r, "error")` plus
`json_as_string(json_get(r, "error"))`, and adding context
("cannot read config: ...") was hand-rolled concat at
each site, as examples/monitor.grass showed four times.
The smallest coherent design is four keyword builtins
over that existing shape. No new syntax, no new type, no
change to any existing builtin's signature or result.

An error value is defined exactly: a JSON object whose
`"error"` entry is a string. Extra entries do not
disqualify it (a future ok/error hybrid stays an error);
a non-object, a missing key, or a non-string `"error"`
entry (`{"error": 1}`, `{"error": null}`) is not an error
value and is never fatal to ask about — unlike json_has,
which fatals on a non-object, is_error answers false for
every JSON kind.

- `is_error(v) -> bool`: the predicate above.
- `error_message(v) -> string`: the message, or `""` for
  a non-error. Interned, following json_as_string (bounded
  by distinct messages, stated in README).
- `with_context(v, ctx) -> json`: error value + non-empty
  ctx gives a NEW `{"error": "ctx: msg"}` — extra entries
  of the original are not carried over, the original is
  unchanged. Non-error or empty ctx passes `v` through
  unchanged. Chaining nests outermost-first
  (`outer: inner: msg`), which is the propagation order a
  call stack reads in. The constructed message is capped
  at 16 MiB like other string results: exactly the cap
  succeeds (tested), one byte over is a clean fatal
  `grass: with_context result too large (limit 16 MiB)`,
  stderr, exit 1, earlier stdout kept. Passthrough
  branches construct nothing and are not capped (tested
  with a 16 MiB context on a non-error).
- `expect_ok(v, ctx) -> json`: passthrough for a
  non-error; on an error value, flush stdout, print
  exactly `grass: <ctx>: <msg>` to stderr (`grass: <msg>`
  for an empty context), exit 1. The one explicit stop in
  the set: propagation stays a value until a caller
  chooses to end the program here, in the open.

Implementation follows the existing JsonOp pattern end to
end (lexer keywords, AST/parser fixed arity, typechecker
fixed signatures, RC/IR JsonCall, codegen symbols into
json_runtime.c) — the ops are JsonOps because the value
they consume, and for with_context/expect_ok return, is a
JSON tree; the json runtime now links for them like any
json_* builtin. Type errors name the argument that is
wrong (`with_context(...) needs a JSON value first`,
`with_context(...) second argument (context) must be a
string`); wrong counts use the same parser diagnostics as
the existing JSON builtins. RC is the load-bearing part:
every JSON result is one owned reference — with_context's
new object is a fresh tree (owned key + message, built
like sys_runtime's result_error), both passthrough
branches and expect_ok retain their argument exactly like
json_get retains a child, so a passthrough result
survives the original variable being reassigned (tested)
and the argument temp's release cannot double-free it.
error_message interns through the existing json-runtime
table. The harness oracle models all four (expect_ok's
fatal included); corpus +1 deterministic program
(error_ergonomics, expect_ok success path only — the
fatal path is a Rust test, including merged-pipe ordering
2>&1) and leak +2 shapes (new-object branch; both
passthrough branches), corpus 66 -> 67, leak 39 -> 41,
harness 579 -> 582.

Alternatives rejected, and why:

- **Result type + `?` propagation syntax.** The honest
  long-term design in many languages, but here it is a
  new type, new grammar, and a second error channel
  beside the JSON error values every host builtin already
  returns — either every builtin changes shape (breaking
  the v3.0 stability promise) or programs convert between
  two error representations forever. CP1's job was
  ergonomics over the frozen foundation, not a foundation
  change; if a Result design ever lands it is a major
  version decision of its own.
- **Exceptions (throw/try).** Hidden control flow is the
  opposite of this language's stated character: failure
  as a value a script can retry on, exits only where the
  caller writes them (exit_code, now expect_ok). An
  exception mechanism would also need an unwinding story
  through exact RC — every frame's releases on the throw
  path — which is precisely the class of mechanism the
  audit rounds spent v1.x rejecting.
- **Error codes (integer status + separate message).**
  Loses the message at the point of failure, needs a
  code registry nobody maintains, and still leaves the
  caller hand-assembling context strings. The message
  *is* the context channel in a scripting language; codes
  solve a binary-ABI problem Grass does not have.

examples/monitor.grass now checks its four error sites
with is_error/with_context/error_message. Its fail()
semantics were checked first: `monitor: <msg>` on stderr,
exit 1 via exit_code. expect_ok would change the message
shape to `grass: <ctx>: <msg>` (same exit code), so
monitor deliberately keeps fail() and the messages are
byte-identical to before (verified: missing config still
prints `monitor: cannot read config: read_file failed:
No such file or directory`, exit 1). One unreachable
difference, stated: the old json_has check would have
fataled in json_as_string on a non-string "error" entry;
is_error treats it as not-an-error — read_file/http/
write_file/append_file only ever produce string messages,
so no reachable behavior changes.

Fail-at-base by execution: the five new Rust tests added
on cde75e9 (tests only, no implementation) failed 5/5
with unknown-function diagnostics (`function
'with_context' is not defined`, likewise is_error/
error_message/expect_ok) before any implementation
landed.

Counts: 287 tests (262 Rust + 25 Go), harness 582/582 VA
and forced RSS (GRASS_LEAK_CAP_MODE=rss), leak-allowed 0;
clippy --all-targets -D warnings, go vet/gofmt, cargo
fmt --check, grass fmt --check on examples, gcc -Wall
-Wextra on sys/json/http runtimes clean. Phone v3.6.0 NOT
VERIFIED: expect banner v3.6.0, Rust 262, Go 25, harness
582/582 rss.

## 62. v3.7.0 — CP2 JSON construction

CP2, the second usability slice after the CP0 freeze
(§59) and CP1 error ergonomics (§61): building JSON
values in-program instead of splicing text. Until now a
JSON value could only come from json_parse or a host
builtin, so examples/monitor.grass assembled its state
file by concatenating a timestamp around
json_stringify(response) — correct only because the
runtime escaped the spliced part. The smallest coherent
design is eight keyword builtins in the existing JsonOp
pattern, no new syntax and no new type:

- `json_obj()` / `json_arr()` / `json_null()` — the empty
  object/array and null.
- `json_from_string(s)` / `json_from_int(n)` /
  `json_from_bool(b)` — leaves, the explicit inverse of
  json_as_string/json_as_int/json_as_bool. (json_null,
  not json_from_null: there is no Grass null value to
  convert from. json_string/json_int were rejected as
  names — they read as accessors, and the from_/as_ pair
  states the direction.)
- `json_set(obj, key, val)` / `json_push(arr, val)` —
  build up an object/array. Setting an existing key
  replaces its value and keeps its position (the
  duplicate-key rule of json_parse and map literals); a
  new key appends.

**Design choice: functional shallow copy, no in-place
mutation.** json_set/json_push return a new node copying
the base's child pointers and retaining every child they
store (copied children and the new value); the base and
every alias of it are unchanged, and the caller reassigns
to keep the result (`o = json_set(o, ...)`), exactly
like Grass push(a, v). This is the safer semantics here
for three reasons. First, aliasing of JSON values is
pervasive and invisible: json_get/json_at hand out
retained children, values sit in arrays/maps and cross
function boundaries, so an in-place write would surface
through names the writer cannot see — the opposite of
the stated sharing semantics for arrays/maps, where the
write sites (index-assign, del) are at least syntactically
mutation. Second, in-place mutation admits cycles
(`json_set(a, "self", a)` mutating a), which exact RC
cannot reclaim and stringify/release cannot terminate
on; preventing them needs a reachability check per store
(exponential on a shared DAG without a visited set).
Under copy semantics the same program stores the old a
as a child of the copy — a DAG, acyclic by construction,
refcounts still reach zero. Third, depth stays bounded
by construction (below) instead of growing through
alias writes nobody checks. The cost is stated: each
copy is O(children), building by repeated
json_push/json_set is O(n^2) in the final size (the same
honest bound as push), and a nested update rebuilds the
path explicitly
(`json_set(o, "inner", json_set(json_get(o, "inner"), "n", v))`).
Shallow rather than deep copy is safe precisely because
no operation mutates a node: shared children cannot
change under either parent.

Bounds, consistent with the existing JSON limits: the
result depth — edges to the deepest leaf, leaf/empty
branch = 0 — is capped at 128, the same limit json_parse
enforces (128 wrappers around a leaf succeed, the 129th
is a clean fatal `grass: json_push result too deep
(limit 128)`, likewise json_set), so a constructed value
stringifies and releases within the same stack bound as
a parsed one. A constructed string leaf and a json_set
key are capped at 16 MiB like other string results
(exactly the cap succeeds; over it,
`grass: json_from_string result too large (limit 16 MiB)`
/ `grass: json_set key too large (limit 16 MiB)`).
Wrong-kind bases are the same clean fatal convention as
json_get/json_at/json_len (`grass: json_set needs an
object (found array)`, stdout flushed first, exit 1) —
construction failure is a programmer error, not a host
failure, so it is not an error value. There is
deliberately no element/entry count cap: json_parse,
array push and map insert have none, and allocation
failure is already the clean OOM fatal. Type errors name
the argument and the fix per argument (the value
arguments say to wrap scalars with json_from_*/json_null;
the base arguments say to build one with
json_obj()/json_arr() or json_parse(...)); wrong counts
use the established parser diagnostics (zero-argument
constructors follow args()/read_stdin wording).

Implementation follows the JsonOp pattern end to end
(lexer keywords, AST/parser fixed arity 0–3, typechecker
fixed signatures, RC/IR JsonCall, codegen symbols into
json_runtime.c). RC: every JSON result is one owned
reference — constructors allocate a fresh node, the copy
retains what it stores, so a stored value and a copied
child both survive their variables being reassigned
(tested), and the argument temps' releases cannot
double-free the result. A copied object at/above the
16-entry threshold rebuilds its hash index over its own
key copies, so json_get/json_has stay ~linear on
constructed objects and the index frees with the node.
Depth is encoded in the node's shape word (branch shape
= 4 + 2*depth, leaf 5; the release helper now dispatches
branch on shape parity, and the counted/tag reading —
shape >= 4, tag sign — is unchanged): the parser
computes it bottom-up, sys/http result trees state their
exact shallow depths at their construction sites, and
json_set/json_push recompute the result depth from child
headers only. That makes the cap check O(children)
instead of a tree walk (a naive depth scan is exponential
on a shared DAG built by repeated self-store), and exact
under replacement: replacing a deep child with a leaf
shrinks the recorded depth, so the shallow result can be
wrapped again (tested). The harness oracle models all
eight builtins with the same copy semantics and caps;
corpus +1 deterministic program (json_construct) and
leak +2 shapes (both json_set branches + json_push; a
>=16-key copy rebuilding its index), corpus 67 -> 68,
leak 41 -> 43, harness 582 -> 585.

Alternatives rejected, and why:

- **In-place mutation** (`json_set` mutates and returns
  the same object, like map index-assign/del). Rejected
  above: invisible alias writes, self-store cycles RC
  cannot reclaim, unbounded depth through aliases. The
  map precedent does not carry: map writes are syntactic
  mutation on a value whose aliases the program made,
  while JSON children escape through accessors.
- **Deep copy on json_set/json_push.** Functional like
  the chosen design but O(tree) per call and destroys
  sharing for no safety gain: with no mutation API, a
  shared child cannot change, so the deep copy buys
  nothing and makes nested rebuilds quadratic in depth
  as well as size.
- **A mutable builder handle type** (build, then freeze
  to JSON). A new type, a second JSON representation to
  convert between, and a freeze step every call site must
  remember — for a slice whose job is constructing the
  values the language already has.
- **JSON literal syntax** (bare `{...}`/`[...]` as JSON).
  Those literals already mean homogeneous maps and
  arrays; overloading them by context would make the
  same text two types and break the v3.0 stability
  promise. Constructors keep extraction and construction
  equally explicit.
- **Error values for wrong-kind/over-cap construction.**
  Host failures are values because a script can retry
  them; json_set on an array is a bug in the script, and
  the existing wrong-kind accessors already fatal
  cleanly. Two conventions for the same class of mistake
  would be worse than either.

examples/monitor.grass deliberately keeps splicing its
state text: building it with json_set would stringify
compactly (`{"checked_ms":123,...}`) and change the
state file's established spaced format, so the output
would not be byte-identical; the comment there now says
so instead of claiming no constructor exists.
examples/json.grass shows construction and the alias
rule.

Fail-at-base by execution: the five new Rust tests added
on ba2cb42 (tests only, no implementation) failed 5/5
with unknown-function diagnostics (`function 'json_push'
is not defined`, likewise json_set/json_obj/
json_from_string) before any implementation landed.

Counts: 292 tests (267 Rust + 25 Go), harness 585/585 VA
and forced RSS (GRASS_LEAK_CAP_MODE=rss), leak-allowed 0;
clippy --all-targets -D warnings, go vet/gofmt, cargo
fmt --check, grass fmt --check on examples, gcc -Wall
-Wextra on sys/json/http runtimes clean. Phone v3.7.0 NOT
VERIFIED: expect banner v3.7.0, Rust 267, Go 25, harness
585/585 rss.

## 63. LOW fix — CI lint gate + stale docs (2026-12-23)

CP2 audit LOWs, no code or version change (stays v3.7.0):

- **LOW `CI-LINT-ABSENT` fixed:** CI now enforces the same
  lints run locally, before test.sh: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings` (clippy +
  rustfmt components added to the pinned toolchain install),
  `go vet ./...` + gofmt-empty check, and
  `gcc -Wall -Wextra -fsyntax-only` on the json/http/sys C
  runtimes. A lint regression now fails the push instead of
  relying on the builder remembering.
- **LOW `DOC-STALE` fixed:** §60 runner wording corrected
  to the pinned `ubuntu-24.04` (plus SHA pins /
  persist-credentials), ROADMAP header version updated
  v2.1.0 → v3.7.0, harness README history extended through
  CP1/CP2 to the current 585 programs.

Gate: YAML validated, all four lint commands green locally
on this VM; full test.sh not re-run (workflow/docs only,
no observable behavior change; last full gate §62:
292 tests, harness 585/585). CI run after push is the
execution proof for the new lint steps. Phone unchanged:
v3.7.0 NOT VERIFIED.

## 64. CP3 — local modules / import (v3.8.0, 2026-12-23)

Design (smallest coherent slice): `import "lib.grass"`
lines at the top of a file, before the first `fn`.
Imported files contribute their functions to one flat
namespace; the entry file alone owns `fn main` (a module
defining `main` is a clean error). Paths resolve relative
to the importing file; absolute local paths are allowed.
There is no network, registry, search path or package
concept: a URL-shaped path (`://`) is rejected naming the
fix, and the path must end in `.grass`. Imports are
transitive; diamond imports merge once by canonical path
(so symlinked aliases of one file also merge once);
an import cycle is a clean diagnostic naming the chain
(`a.grass -> b.grass -> a.grass`), detected on canonical
paths so symlink cycles count too. Duplicate function
names across files are errors naming both files — silent
shadowing would make call sites lie about which body runs.
Diagnostics name the file a function came from: `FnDef`
carries its source file, the typechecker sets its current
file per function, and pending equality checks carry
their file too, so an imported-file type error points at
that file, not the entry. Bounds, all clean diagnostics:
import depth 16, 64 files per program, 32 MiB per
source file (entry included; above the 16 MiB string
literal cap tests), 64 MiB total source bytes.

Rejected alternatives: namespaced modules
(`lib.double(x)`, visibility/`pub`) — a bigger design
round; the flat merge is what single-file Grass already
means, extended across files, and namespacing can layer
on later without breaking import lines. Textual include
(preprocessor-style splice) — diagnostics would point at
spliced text and duplicate definitions would be
order-dependent; parsing per file keeps spans honest.
Search paths / `GRASS_PATH` / registry — CP8 ecosystem
decision, not needed for local Termux scripts and a
supply-chain surface this slice does not open.

Harness limit stated: the proof harness compiles
single-file programs, so multi-file shapes are outside
its bound; the six new Rust integration tests cover
basic relative import, transitive + diamond dedupe,
cycle, missing/duplicate/module-main errors, diagnostic
file naming, and depth/no-network bounds. Harness count
unchanged at 585. Example: `examples/modules/`
(main.grass imports lib.grass).

Fail-at-base by execution: the six new tests on 3dee337
(tests only, no implementation) failed 6/6 with
`expected 'fn' but found identifier 'import'` before any
implementation landed.

Counts: 298 tests (273 Rust + 25 Go), harness 585/585 VA
and forced RSS, leak-allowed 0; clippy --all-targets
-D warnings, go vet/gofmt, cargo fmt --check, grass fmt
--check on examples, gcc -Wall -Wextra clean. Phone
v3.8.0 NOT VERIFIED: expect banner v3.8.0, Rust 273,
Go 25, harness 585/585 rss.

## 65. v3.8.1 — CP3 audit MEDIUM+LOW fix (2026-12-24)

MEDIUM `CP3-NONREGULAR-UNBOUNDED-READ` fixed by mechanism
class, not by trigger: every file read in the compiler and
CLI now goes through a bounded regular-file reader —
non-blocking open (a FIFO cannot hang the open), fstat on
the open handle rejecting non-regular files (a symlink to
/dev/zero reports len 0 in metadata, then reads forever),
and a cap+1 read so a file growing between stat and read
still hits the cap. Sites: module/entry loader
(`read_source`, 32 MiB/file, 64 MiB total unchanged),
policy file (1 MiB), Go CLI `fmt` and diagnostic source
snippets (32 MiB). The C runtime `read_file` already had
this shape (O_NONBLOCK + S_ISREG + cap+1) and is unchanged.
Remaining `read_to_string` sites are test-only captures of
files the tests themselves wrote, and /proc status reads.

LOW `CI-C-GATE-SOFT`: C lint step is now
`gcc -Wall -Wextra -Werror -fsyntax-only`. LOW
`CP3-CYCLE-CHAIN-DISPLAY`: cycle chains display canonical
paths, no `./` spellings.

Fail-at-base by execution: the new
`audit381_nonregular_source_is_clean_diagnostic` test on
7151fe7 hung on the FIFO import and was timeout-killed
before any fix landed. New Go test
`TestFmtNonRegularIsCleanError` covers fmt on a /dev/zero
symlink.

Counts: 300 tests (274 Rust + 26 Go), harness 585/585 VA
and forced RSS, leak-allowed 0; clippy --all-targets
-D warnings, cargo fmt --check, go vet/gofmt,
gcc -Wall -Wextra -Werror clean. Phone v3.8.1 NOT
VERIFIED: expect banner v3.8.1, Rust 274, Go 26, harness
585/585 rss.

## 66. CP4 — data-structure cost (v3.9.0, 2026-12-24)

CP4, measured against the §59 baseline method: the known
costs frozen at CP0 were map lookup/insert/delete O(n)
linear scan, repeated push O(n^2) exact-size copying, and
repeated concat O(n^2). No syntax, builtin signature, or
semantics changed; this is a cost slice only, minor bump.

Benchmark method (reproducible, `bench/run_bench.py` in
repo): the script generates one Grass program per
(case, n), compiles with the release grassc, runs the
binary 1 warmup + 5 timed times, and reports the median
wall time (process startup included) and per-operation
cost. Repetitions inside each program keep total ops
constant per case (200k map/push ops, 20k concat calls).
Map keys are a literal array in the generated source, so
key construction is not measured; concat appends one byte
per call and its interned intermediates are part of the
measured cost. Machine: same VM class as §59 — x86_64,
AMD EPYC 9D64 (4 vCPU visible), ~8 GiB RAM, Linux 7.0,
rustc 1.100.1, go1.27.4, gcc 13.3.0, release builds, warm
caches, 2026-12-24. Before = v3.8.1 (61ea7dc), after =
v3.9.0, same script, same programs, checksums identical.

| case | n | before median | before/op | after median | after/op |
|---|---|---|---|---|---|
| map_insert | 100 | 284.35 ms | 1421.7 ns | 65.88 ms | 329.4 ns |
| map_insert | 1000 | 1805.18 ms | 9025.9 ns | 44.80 ms | 224.0 ns |
| map_insert | 10000 | 13089.42 ms | 65447.1 ns | 79.21 ms | 396.0 ns |
| map_lookup | 100 | 188.49 ms | 942.4 ns | 8.15 ms | 40.8 ns |
| map_lookup | 1000 | 2720.99 ms | 13604.9 ns | 9.67 ms | 48.4 ns |
| map_lookup | 10000 | 14698.48 ms | 73492.4 ns | 17.89 ms | 89.4 ns |
| push | 100 | 15.29 ms | 76.5 ns | 6.67 ms | 33.4 ns |
| push | 1000 | 117.17 ms | 585.8 ns | 5.48 ms | 27.4 ns |
| push | 10000 | 975.77 ms | 4878.8 ns | 7.84 ms | 39.2 ns |
| concat | 100 | 8.14 ms | 406.9 ns | 6.06 ms | 303.1 ns |
| concat | 1000 | 87.59 ms | 4379.3 ns | 66.82 ms | 3340.9 ns |
| concat | 10000 | 966.04 ms | 48302.2 ns | 390.87 ms | 19543.6 ns |

Reading (corrected 2026-12-24, CP4 audit MEDIUM
CP4-BENCH-BEFORE-AFTER-NOT-REPRODUCIBLE): the table
above was measured before/after in separate runs under
unequal load and its multipliers are NOT reproducible
claims. The auditor's interleaved A/B on one machine at
n=10000 measured insert ~90x, lookup ~275x, push ~71x,
concat ~1.0x (0.97-1.03x across n). Direction and
mechanisms reproduce; exact ratios are load-sensitive
and machine-dependent, so treat insert/lookup/push as
order-of-magnitude wins (tens-to-hundreds x at n=10000)
and concat as mechanism-only (~1x measured). The perf
gates' fail-at-base is likewise machine-dependent: they
passed at base on the auditor's machine. Per-op cost is now flat in n for
insert/lookup/push (the n=100 insert number is dominated
by per-repetition map allocation/free and index build at
2000 repetitions, not by the scan). Concat per-op still
grows linearly in n: the quadratic is reduced by a
constant factor only, stated below. Phone numbers will
differ and are not claimed here.

Map design: the header gains an index word,
`[rc][len][shape][capacity][entries][index]`. Below 16
entries the index is null and find is the old linear scan;
at 16, `grass.map_index_build` allocates one block
`[index_capacity][slot...]`, slot = entry position + 1
(0 = empty), power-of-two capacity grown before load
passes 0.7 — the JSON runtime's object-index design
(§62/`json_runtime.c`), including the seeded hash:
FNV-1a over the key bytes with a splitmix64 finalizer,
seed drawn once per process from `/dev/urandom` with the
pointer/time/pid/clock fallback, so externally supplied
keys cannot be precomputed into one bucket. Insert adds
one slot (or rebuilds at the threshold / load bound);
update and `has` touch no index state; entries never move
except on delete, which shifts and rebuilds the index
(dropping it below 16), so delete stays O(n). Iteration,
print, and `MapKeyAt` read the entries buffer exactly as
before: insertion order is a property of the entries, the
index only stores positions. The index holds no counted
references and is freed with the header in
`grass.release`; alias mutation is consistent because the
index lives in the shared header. Helpers are generated
Cranelift like the old map helpers, not a new C runtime:
a map-only program still links no embedded C, so the §59
compile floor does not regress for map programs.

Push design: the array header gains a capacity word,
`[rc][len][shape][capacity][elem...]` (literals and
sys-runtime arrays are exact-size, capacity = length).
The copy path now allocates capacity `max(4, 2*(len+1))`.
In-place append is allowed only where the placement pass
accounts for every reference: `a = push(a, v)` (target
slot + materialised base temporary = refcount 2) or an
owned base value (base temporary alone = refcount 1),
and only when the runtime refcount equals that account
exactly and spare capacity exists; the result retains the
block once so the temporary/target releases still land on
the exact count. Any alias, container element, in-flight
reference, or a value expression that itself references
the base (`push(a, a)`) raises the count and forces the
copy, so functional semantics and alias visibility are
unchanged — proven by the alias/container/borrower tests
and the harness corpus/leak shapes, not by inspection.
Repeated `a = push(a, v)` is amortized O(1) per append;
pushing onto a shared array still copies O(n), and nested
`push(push(a, 1), 2)` copies per level. Capacity waste is
at most about the length again, stated in README.

Concat: `intern_adopt` in sys_runtime.c — concat/join/
replace/path_join hand their malloc'd result buffer to
the intern table instead of copying it a second time and
freeing the original (on an intern hit the buffer is
freed, existing entry returned). One allocation and one
full-length copy saved per call; interleaved A/B
measured ~1.0x, so no concat speedup is claimed.
Repeated concat in a loop remains O(n^2) in total length:
each call copies and hashes the whole result and interns
it, intermediates retained. A rope/builder type would be
a new surface decision, not a cost fix, and is not
smuggled in here. `json_push`/`json_set` likewise stay
O(children) copies: JSON has no reuse path, because only
the copy keeps self-storage a DAG (§62).

Alternatives rejected, and why:

- **Map helpers in a new embedded C runtime.** Easier to
  write, but every map program would pay the per-program
  C compile §59 measured (~670 ms for the JSON/HTTP/sys
  runtimes on monitor) where today it links no C at all.
  Generated helpers keep the compile floor and match the
  existing map implementation's shape.
- **Tombstone entries for O(1) delete.** Deleting without
  shifting needs dead-entry markers that iteration, print,
  `len`, and `MapKeyAt` index mapping must all skip — a
  second representation invariant across every reader, to
  speed up the one operation whose O(n) is now stated.
  Rebuild-on-delete keeps one invariant (entries are
  exactly the live entries, in order).
- **Unconditional in-place push (mutating `push`).**
  Breaks the functional semantics the language promises:
  `b := push(a, v)` must leave `a` untouched, and aliases
  must not see appends. The refcount account is the proof
  that nobody can observe the mutation; without it, copy.
- **Realloc growth on the reuse path.** A moved block
  would leave the target slot and base temporary pointing
  at freed memory for their releases. Copying at capacity
  exhaustion (doubled) is the same amortized bound with
  no slot fixups.

Tests: +8 Rust (index order/delete/reinsert/alias across
the threshold, growth boundaries 15/16/17/22/23/45/1000
plus duplicate literal keys past the threshold, counted
values, push alias/container/borrower safety, capacity
boundaries, concat-adopt semantics, and two timing-ratio
perf gates: 100k lookups in a 4000-entry map and 20
builds of 20000 by push, each bounded at 1 s against
measured base runs of 3.8 s / 4.5 s wall for the same
programs under the v3.8.1 binary and tens of ms after —
fail-at-base by execution, slack far below signal).
Harness +2 corpus (map_index_order, push_reuse_alias)
and +2 leak shapes (leak_map_index_big: index freed on
release and delete-rebuild; leak_push_reuse: grown block
released once, not per append), counts asserted exactly
in the harness.

Counts: 308 tests (282 Rust + 26 Go), harness 589/589
VA (69.9s) and forced RSS (107.9s), leak-allowed 0;
test.sh quiet green in 3m57s wall; clippy --all-targets
-D warnings, cargo fmt, go vet/gofmt, grass fmt --check
on examples, gcc -Wall -Wextra -Werror on the three C
runtimes clean. Phone v3.9.0 NOT VERIFIED: expect banner
v3.9.0, Rust 282, Go 26, harness 589/589 rss.

## 67. CP5 — numbers: f64 float scalar (v3.10.0, 2026-12-24)

Decision: Grass gets a real **f64 float scalar type**, not
fixed-point helpers. CP5 was the numbers decision left open
at CP0 ("float atau fixed-point, termasuk cerita angka
JSON"); this section records the rationale and the rejected
alternative, per the CP0 rule that the decision is written
down before it is built on.

Why f64:

- **The data is already float-shaped.** JSON from real APIs
  carries fractions and exponents (`1.5`, `1e3`); before
  CP5 those were parse errors, which made the JSON surface
  (CP2) unusable against exactly the payloads it exists
  for. A numbers story that cannot represent `0.1` or
  `1.5e-3` from the wire is not a numbers story.
- **IEEE-754 f64 is the predictable choice.** Native on
  x86_64 and AArch64 (Termux first-class), correctly
  rounded parsing (Rust literal parse, libc `strtod` for
  JSON) and formatting, and semantics every programmer can
  look up: division by zero is inf/nan, NaN comparisons
  are false except `!=`, `-0.0 == 0.0`. Grass states these
  rather than inventing friendlier traps, because a trap
  on `1.0 / 0.0` would be Grass guessing where IEEE
  already decided.
- **It fits the value representation.** Every Grass value
  already travels as one i64 word with a shape tag for
  unproven values. A float is its f64 bit pattern in that
  word, tag scalar: RC, container layout, function ABI,
  and map/array shapes are unchanged, and codegen bitcasts
  only where the static type proves float. No new heap
  kind, no boxing, no per-float allocation.
- **Explicitness is preserved by refusing to mix.**
  Integers and floats never convert implicitly: `1 + 1.5`,
  `[1.5, 2]`, a float index, and strict JSON accessors are
  errors naming `to_float(...)` / `float_to_int(...)`.
  `to_float` rounds to nearest (integers above 2^53 may
  lose precision — stated, not hidden); `float_to_int`
  truncates toward zero and saturates (NaN → 0, overflow
  → i64 bound) via Cranelift's `fcvt_to_sint_sat`, never
  the trapping conversion. This is "asks before it
  assumes" applied to numbers: the conversion is a
  decision the programmer writes down.

Why not fixed-point helpers (rejected):

- Fixed-point needs a **scale**, and choosing one is
  choosing a range/precision trade-off for every program
  forever: too small a scale truncates money, too large
  overflows counters. There is no scale that is right for
  both prices and coordinates, and per-value scales are a
  second type system in helper clothing.
- It cannot represent the JSON wire format generally:
  exponents (`1e20`, `5e-324`) and arbitrary fractions
  have no fixed-point home; the parser would still need a
  float kind or a lossy conversion, which is the silent
  truncation Grass refuses.
- Helpers are not a type: no homogeneous float
  arrays/maps, no operators, no comparisons, no inference
  — every operation becomes a named call with its own
  overflow/rounding rules to document and test. The
  surface would be larger and the semantics less standard
  than f64, for less range.
- The one real fixed-point advantage, exact decimal
  arithmetic for money, is not served honestly by a
  generic helper set either; if Grass ever needs decimal
  money it should be a stated decimal type decision, not
  a scale smuggled into helpers.

Semantics shipped: literals `1.5`, `1e3`, `1.5e-3`
(fraction and/or exponent; `1.` and `.5` are clean errors
naming the fix; a literal overflowing f64, e.g. `1e999`,
is rejected rather than rounded to infinity; underflow
to subnormal/zero is accepted). Arithmetic `+ - * / %`,
comparisons, unary `-`; `%` is C `fmod`, truncated
remainder with the sign of the dividend, matching integer
`%`. Homogeneous float arrays/maps. Inference: an unpinned
numeric operation defaults to integer (existing programs
unchanged; `fn f(x) => x + x` rejects `f(1.5)` with the
mixing diagnostic — pin float with `x + 0.0` or a
conversion), and a polymorphic comparison instantiated at
float is refused because the polymorphic word compare is
not IEEE equality (NaN, `-0.0`). Printing is deterministic
shortest-round-trip (shortest decimal that parses back to
the identical f64; fixed notation for ordinary magnitudes,
scientific outside; `2.0`, `0.0001`, `1e+16`, `1e-05`,
`inf`, `-inf`, `nan`), shared by `print`, container
elements, and JSON stringify.

JSON: fraction/exponent numbers parse as a distinct float
kind, so `2` and `2.0` are different values and stringify
round-trips the kind (`1e3` → `1000.0`). `json_as_float` /
`json_from_float` added; accessors are strict by kind
(`json_as_int` on a float errors naming `json_as_float(v)`
then `float_to_int(...)`; `json_as_float` on an int names
`to_float(json_as_int(v))`), because silent conversion
would truncate or lose precision. `json_from_float`
refuses non-finite values (JSON has no inf/nan). Integer
overflow and float overflow in JSON are clean parse
errors, never silent conversions.

Implementation bounds, stated: float arithmetic,
comparisons, negation, and conversions are native
generated code with no runtime. Only float printing and
float `%` link a small embedded C runtime
(`float_runtime.c`, plus `-lm`): Cranelift has no variadic
call support, so `printf("%g", f64)` through a fixed
signature would be unsafe on x86_64 SysV (AL vector-count
register), and Cranelift has no `frem` libcall — the same
pay-only-for-what-you-use pattern as the JSON/HTTP/sys
runtimes. Alternatives rejected: implicit int/float
promotion (silent precision loss), always-`%.17g`
printing (deterministic but unreadable, and `2` would not
round-trip as a float kind), trunc-based approximate
`fmod` (wrong at large magnitudes), trapping
`fcvt_to_sint` (NaN/overflow would crash instead of
saturating).

Tests: +10 Rust (literals/arithmetic, IEEE edges, print
format table incl. max f64 and min subnormal,
containers/functions, conversions incl. 2^53 precision
and saturation, mixing compile errors, literal bounds,
JSON float round-trip, strict accessors, inference
defaults). Harness: +14 float enum shapes, +6 float
negatives, +2 corpus (`float_ops`, `json_float`), +3 leak
shapes; the old `json_err_float` shape became
`json_float_scalar` (`1.5` now parses), and the corpus
JSON parse-error shape moved to float overflow (`1e999`).
Oracle mirrors the float grammar, IEEE semantics, strict
JSON kinds, and the print format independently.

Counts: 318 tests (292 Rust + 26 Go), harness 614/614
(476 enum + 18 negative + 72 corpus + 48 leak) VA (63.6s)
and forced RSS (52.6s), leak-allowed 0; test.sh
green in 3m21s wall; clippy --all-targets -D warnings,
cargo fmt, go vet/gofmt, grass fmt --check on examples,
gcc -Wall -Wextra -Werror on the four C runtimes clean.
Phone v3.10.0 NOT VERIFIED: expect banner v3.10.0, Rust
292, Go 26, harness 614/614 rss.

## 68. v3.11.0 — CP6 testing/debugging + CP5 LOW fixes

CP5 audit PASS WITH WARNINGS, LOWs fixed first: ROADMAP
bench ratios corrected to the interleaved A/B ranges
(insert ~90x, lookup ~275x, push ~71x, concat ~1.0x
mechanism-only; the separate-run multipliers are declared
not reproducible in §66 and no longer implied uncaveated
in ROADMAP); CI C-lint now globs `compiler/src/*_runtime.c`
so float_runtime.c (and any future runtime) is gated, not
a hand-maintained list; literal diagnostics (A-DIAG-1) no
longer suggest `'<huge>e0'` as an exact substitute (a float
holds ~15-17 significant digits) and echo at most 24 chars
of a rejected literal; harness README counts current.

CP6 slice (smallest coherent): `assert(cond, msg)` keyword
builtin returning true, failure flushes stdout and exits 1
with `grass: assertion failed at <file>:<line>: <msg>` —
location injected by the typechecker as a hidden third
argument, so it names the file the assert was written in,
imports included, with no stack-trace machinery.
`grass test [file-or-dir]` in the Go CLI runs
`*_test.grass` (directory: non-recursive, sorted, cap 256
files; per test 30s timeout, 64 KiB captured output,
PASS/FAIL + summary, exit 1 on any failure, exit 2 on
usage/no tests). `float_to_string(x)` closes the CP5 INFO:
shortest-round-trip text byte-equal to print, interned in
float_runtime.c (own table, links without sys_runtime).
Rejected: stack traces (needs frame metadata in every
call; assert location covers the testing use), test
discovery recursion/watch mode (CP7 tooling), assert
without msg (failure must say what broke).

Tests: +3 Rust (assert/float_to_string success, failure
location+ordering, type errors + literal diagnostic),
+1 Go (grass test pass/fail/single/empty), +1 harness
corpus (assert_float_string), oracle mirrors both
builtins (assert failure location is Rust-test covered,
corpus uses success path). Counts: 322 tests (295 Rust +
27 Go), harness 615/615 (476 enum + 18 negative + 73
corpus + 48 leak) VA + forced RSS, leak-allowed 0.
Phone v3.11.0 NOT VERIFIED: expect banner v3.11.0, Rust
295, Go 27, harness 615/615 rss.

## 69. v3.12.0 — CP7 tooling + CP6 LOW fixes

CP6 audit PASS WITH WARNINGS, LOWs fixed first: harness
README arithmetic corrected — corpus is 73, not 72
(476 enum + 18 negative + 73 corpus + 48 leak = 615;
the breakdown now names the CP6 assert/float_to_string
shape it previously omitted, and the stated breakdown
sums to the stated total); `grass test` directory mode
no longer silently skips symlinked `*_test.grass` — a
symlink to a regular file is followed and run, a
broken/non-regular entry is a loud SKIP on stderr that
fails the run (exit 1) even when every runnable test
passes, documented in README and covered by
TestCmdTestSymlinkFollowedBrokenLoud.

CP7 slice (smallest coherent, per ROADMAP "formatter,
highlighting, LSP hanya kalau CP3 membuatnya layak"):
formatter completion + highlighting. `grass fmt` now
takes multiple files and directories (non-recursive
`*.grass`, sorted, deduped, cap 256 like `grass test`),
`--check` reports every unformatted file instead of
stopping at the first, all targets are processed even
when some fail, unchanged files are not rewritten
(mtime-stable, so watchers do not loop), unknown flags
are usage errors, and `grass fmt -` formats stdin to
stdout (bounded 32 MiB) as the editor format-on-save
hook. Symlink policy unchanged: in-place rewrite of a
symlink is refused per file, `--check` reads through.
Highlighting ships for vim (`editors/vim/`) and nano
(`editors/nano/`) — the editors that exist in Termux —
with install steps in `editors/README.md`; both files
carry all 78 lexer keywords, gated by
TestEditorHighlightingCoversLexerKeywords, which parses
`compiler/src/lexer.rs` and fails on any missing
keyword, so highlighting cannot drift silently.

Rejected alternatives: LSP-lite (CP3 modules do not
make it layak yet — grassc has no check-only mode, so
diagnostics on open/change would compile AND link a
binary per keystroke, and hover/completion/definition
need symbol/type internals grassc does not expose;
a diagnostics-only server would be protocol surface
without the value, and no LSP client is in the Termux
workflow); REPL (Grass is compiled with no interpreter;
a fake REPL recompiling accumulated source replays
side effects — print/file/HTTP — on every line, which
teaches wrong semantics); watch mode (polling loop +
signal/debounce machinery, battery cost on phone,
poorly testable; `grass test`/`fmt --check` already
compose with external watchers); `grass doc` (no doc
comment convention exists to extract — inventing one
is a language decision, not tooling); VSCode TextMate
grammar (no VSCode in the phone workflow; vim/nano
cover the actual editors, and each extra grammar is
another drift surface).

Tests: +3 Go (test symlink follow/loud skip, fmt
multi-target/dir/stdin/check-all, editor keyword gate),
+0 Rust, harness unchanged. Counts: 325 tests (295
Rust + 30 Go), harness 615/615 (476 enum + 18 negative
+ 73 corpus + 48 leak) VA + forced RSS, leak-allowed 0.
Phone v3.12.0 NOT VERIFIED: expect banner v3.12.0,
Rust 295, Go 30, harness 615/615 rss.

## 70. v3.13.0 — CP8 ecosystem + CP7 MEDIUM/LOW fixes

CP7 audit PASS WITH WARNINGS, one MEDIUM fixed first
by mechanism: `grass fmt` wrote in place, so under
RLIMIT_FSIZE (the auditor's proof) each file was
truncated to the limit and the batch marched on
destroying the next. Now every fmt write is atomic —
temp file in the same directory, write, fsync, chmod
to the original mode, rename, fsync the directory —
a failed write leaves the original byte-identical
with no temp litter, and the batch stops at the first
write failure naming how many files were not
processed. A file that changed between read and
rename is refused instead of clobbered; a read-only
file stays read-only (rename through a writable
directory must not become a way around it). Rename
swaps the inode: hard links keep the old content and
ownership/xattrs are not preserved, stated in README.
`grass lock` writes grass.lock through the same
atomic writer. LOWs fixed as a class: expansion
failures are per-target errors collected alongside
the files that did expand (v3.12 claimed all targets
were processed; an expansion error aborted with zero
processed — claim and behavior now agree, cap excess
reports and processes the first 256); dedup is by
canonical path with the non-symlink spelling winning;
symlink policy is uniform (a rewrite follows no
symlink, leaf or directory target; --check reads
through both and its advice names the real file,
where it used to name the symlink a rewrite refuses);
the editor keyword gate is bidirectional (editor lists
parsed and set-compared against lexer.rs both ways,
so a stale keyword fails too); the conditional
symlink Skipf calls are Fatalf (a platform where
symlinks cannot be created is a loud failure, not a
quiet skip; the grassc-not-found skip remains and
test.sh already fails loud on any SKIP).

CP8 slice (smallest coherent, per ROADMAP "package/
dependency + verifier read-only, masing-masing
keputusan sendiri"): a local dependency lockfile plus
read-only verifier, one decision covering both halves
without a registry. `grass lock <file.grass>` pins
the entry plus every transitive import by sha256
(and byte count) in grass.lock next to the entry,
paths relative to the lock directory so a checkout
moves as a tree; `grass verify <file.grass>`
recomputes and reports changed/added/removed drift,
exit 1, writing nothing, compiling nothing, running
nothing. The file list comes from a new read-only
`grassc deps` mode over the compiler's own loader
(entry first, diamond once, canonical paths), so the
lock can never disagree with what would be compiled;
the Go CLI owns hashing and the lockfile, keeping
language intelligence in Rust. Malformed lockfiles
(unknown fields, wrong version, wrong entry,
duplicate paths, malformed sha256) are clean errors,
never a pass. Verify is point-in-time: it proves the
bytes at verify time, not at a later run (TOCTOU
stated, not hidden).

Rejected alternatives: package registry / network
fetch (imports are local files by CP3 decision;
fetching code is a trust decision that needs signing,
mirrors and an offline story a phone workflow does
not have yet — the lockfile is the prerequisite that
makes any future fetch verifiable); semver resolution
+ manifest (nothing to resolve against without a
registry; a manifest inventing name/version metadata
no tool consumes is ceremony); vendoring copies (the
lock pins in place; copying sources creates a second
tree to drift); contract/tx verifier (a separate
decision from source integrity — it needs ABI/RPC
scope and stays behind preview + explicit yes for
anything that signs or sends; `grass verify` is
deliberately only about source bytes); verifying by
compiling or running (a verifier that executes the
code it checks proves nothing about safety and has
side effects).

Tests: +1 Rust (deps list entry/transitive/diamond
once + arg shape), +3 Go (fmt atomic failure under
RLIMIT_FSIZE byte-identical + batch stop + mode
preserved, expansion-continue/canonical-dedup/
symlink-dir/check-advice, lock/verify changed/added/
removed/malformed). Counts: 329 tests (296 Rust +
33 Go), harness 615/615 (476 enum + 18 negative + 73
corpus + 48 leak) VA + forced RSS, leak-allowed 0.
Phone v3.13.0 NOT VERIFIED: expect banner v3.13.0,
Rust 296, Go 33, harness 615/615 rss. CP0–CP8 done.

## 71. v3.13.1 — CP8 audit LOW fixes, roadmap closed

CP8 audit PASS WITH WARNINGS, no HIGH/MEDIUM, six
LOWs fixed as a class. Phone v3.13.0 GREEN recorded:
user screenshot 2026-12-25 12:12 WIB, banner v3.13.0,
Rust 296, Go 33, harness 615/615 `rss`, fallback
clean-exit asserted at 2/3 stack sizes, 32 KiB
OUT-OF-CLAIM — the first phone verification since
v3.3.0, covering CP1–CP8 in one run.

The LOWs: (1) `grass fmt link/` rewrote through a
symlinked directory — `Lstat("link/")` follows the
link on Linux, so the leaf check never saw a symlink;
paths are Cleaned before Lstat now. (2) A file named
through a symlinked parent (`link/file.grass`) was
followed; every named path component is checked now
(leaf, directory target, any parent), dedup prefers
the spelling with no symlink component, and `--check`
still reads through all of them. (3) The read-only
check read only the owner write bit, refusing files
writable through group/other and allowing files whose
owner bit belongs to someone else; it evaluates the
applicable permission class now (owner/group/other
for this process on linux/android, any-write-bit
fallback elsewhere), read from the class bits
directly so even a root process does not bypass a
read-only file — fail-closed, ACLs beyond the class
bits not consulted. (4) SIGKILL/power-loss temp litter was
undisclosed: a killed atomic write may leave a
`.grass-tmp-*` temp file (original byte-identical
until the rename lands) — stated in README and the
writer comment. (5) The README symlink claim now
matches the enforced policy exactly. (6) `grass
verify` accepted trailing garbage after the lockfile
JSON value (Decode stops at the first value); the
lockfile must be exactly one JSON value now, trailing
data is malformed. Plus the stale 325 test count in
README corrected.

Tests: +1 Go (permission-class writability unit), symlink
trailing-slash/parent/dedup and read-only 0400/0466
cases folded into the fmt symlink test, trailing
garbage + second JSON value folded into the lock
test. Counts: 330 tests (296 Rust + 34 Go), harness
615/615 (476 enum + 18 negative + 73 corpus + 48
leak) VA + forced RSS, leak-allowed 0. Phone
v3.13.1 NOT VERIFIED: expect banner v3.13.1, Rust
296, Go 34, harness 615/615 rss. CP0–CP8 done and
closed; what remains is listed in ROADMAP (shell
exec and contract verifier as separate decisions,
`clone()`/`json_del` undecided, retain/release
elision not yet needed).

## 72. v3.14.0 — final-audit LOW fix, exec, terminal style

Final audit of v3.13.1 PASS WITH WARNINGS, no
HIGH/MEDIUM, one LOW sibling of the CP8 symlink
class: `grass fmt sublink/../real/inner.grass`
formatted through the symlink (rc0), and the
directory form wrote outside the listed directory.
Root cause: `symlinkComponent` judged components of
the lexically Cleaned path, and Clean cancels
`sublink/..` before the check ever sees the link —
while the kernel resolves `..` AFTER following the
link, into the target's parent. Fix at the mechanism:
named components are judged exactly as written, no
lexical cleaning anywhere in the check (`isSymlink`
trims trailing separators only, never Cleans); the
prefix handed to Lstat keeps every named component,
`..` included. A `..` with no symlink component
(`sub/../real/inner.grass`) still formats — the
policy refuses named symlinks, not dotdot. Dedup
preference, `--check` read-through and advice, and
the uniform leaf/parent/dir policy are unchanged.
The hardlink/xattr trade-off of atomic rename, stated
in the write_file section, is now also stated in the
fmt section where it applies. Cases folded into the
existing fmt symlink test (file form, dir form,
--check, real-dotdot allowed).

`exec(cmd, args)` — the separate decision, taken:
argv array only, and the shell-string form is
rejected by the grammar itself, not at runtime.
`exec("ls -la")` is a parse error; `exec("ls",
"-la")` and non-string elements are compile errors
naming `an array of strings`. Runtime is fork +
execvp in sys_runtime.c, never a shell:
metacharacters are literal argv bytes (test:
`$(touch pwned)` creates nothing). cmd with a slash
is a path, without one execvp searches PATH — stated,
not hidden. Child inherits env/cwd (Grass cannot set
either), stdin is /dev/null, termination signals
reset to default, own process group. Spawn failure
is distinguished from exit 127 by a CLOEXEC errno
pipe. Result `{"ok": true, "code": n, "stdout": s,
"stderr": s}` (nonzero code is data; signal death is
128 + signal) or `{"error": ...}` — empty command,
spawn errno (command never echoed), timeout, output
over cap, non-UTF-8 output; failure is a value,
never an exit, and is_error/expect_ok apply. Bounds:
30s monotonic deadline for the whole capture, then
the process group is SIGKILLed and reaped (setsid
grandchildren escape the group — stated limit of
every process-group timeout; timeout verified by
hand: sleep 31 returned the error at 30.003s, no
survivor); stdout/stderr each capped at 4 MiB via a
poll loop draining both pipes (no deadlock, no
truncation — over cap kills and errors); at most
1024 arguments, 1 MiB argv bytes; output must be
valid UTF-8 without NUL. Captured strings live in
the JSON tree, not interned. No sandbox — child runs
with the user's permissions, the write_file rule —
but the power is explicit in source, one argv array
at a time. Rejected: shell string (injection by
construction), stdin feeding / env / cwd options
(not the smallest coherent slice), streaming output
(capture-then-value matches every other builtin),
timeout as a parameter (fixed bound, stated; a
parameter can come when a caller needs it).
`exec` is a keyword (79 lexer keywords; editor lists
updated, gate bidirectional). Host-dependent like
file/HTTP: outside the harness bound, stated in
harness/README; Rust tests cover argv literalness,
code/stderr capture, PATH lookup, empty/spawn/cap/
UTF-8 errors, and the shell-string rejections.
`examples/exec.grass` added.

Terminal style, tree + sprout (user-chosen spec
2026-12-26): report commands (test, fmt, lock,
verify, build, check) render a tree under a
one-per-invocation sprout header on a TTY;
help/version take the sprout header in styled mode;
`grass run` renders nothing of its own. Invariants
implemented and tested: piped output byte-identical
plain unless `--pretty` forces tree + sprout (ANSI
color still never enters a pipe); exit codes
unchanged; `--quiet` suppresses header and summary
and keeps failures (passing entries dropped);
styling writes only to stdout — every stderr line is
byte-identical in styled mode (fmt --check and
verify drift errors keep their channel, the tree is
the stdout report); 🌱 double-width handled by a
fixed literal header layout, tree glyphs
single-width. NO_COLOR keeps sprout/tree, drops
color; TERM=dumb drops header and color on a TTY.
Color is ANSI basics per spec (✓ 32, ✗ 31, warning
33, dim paths/glyphs, bold command). Flags are
global (before the command) or per report command.
Test durations render in styled mode only; summary
shapes follow the spec (`1/2 passed · 1 failed`,
omitted zero parts).

Tests: +2 Rust (exec argv/errors, exec shell-string
rejection), +2 Go (style render invariants, pretty/
quiet integration across test/fmt/lock/verify with
stderr byte-identity), dotdot cases folded into the
fmt symlink test. Counts: 334 tests (298 Rust + 36
Go), harness 615/615 (476 enum + 18 negative + 73
corpus + 48 leak) VA + forced RSS, leak-allowed 0.
Phone v3.14.0 GREEN (2026-12-26 screenshot: banner
v3.14.0, Rust 298, Go 36, harness 615/615 rss).

## 73. v3.14.1 — v3.14 audit LOW fixes

Audit of v3.14.0 PASS WITH WARNINGS (phone GREEN
scoped), no HIGH/MEDIUM, LOWs only. Fixed by class:
EXEC-EX1, the shipped `examples/exec.grass` did not
compile (`print(exit_code(1))`, then bare `eprint(...)`
— neither is a statement; both are values now, the
monitor idiom) — and the class is gated: a Go test
compiles every `examples/*.grass` plus
`examples/modules/main.grass` with `grass check`
(never run: http/monitor would touch network/files),
so a broken example cannot ship again. EXEC-EX2: when
both exec streams breached the 4 MiB cap in one poll
round, the second overwrote the first's failure
classification; the first breach now classifies and
later appends are skipped (fail-closed either way —
the error value was never in doubt, only its name).
Style: TERM=dumb wins over `--pretty` for the sprout
header (tree still renders; precedence was ambiguous
and the spec suppresses the header on dumb); fmt
expansion errors are tree rows, so an
all-expansion-failure batch no longer renders an
empty tree, and the --check summary counts file rows
only; the style usage paragraph is three lines, not
six. Counts: 336 tests (298 Rust + 38 Go), harness
615/615 VA + forced RSS, leak-allowed 0. Phone
v3.14.1 NOT VERIFIED: expect banner v3.14.1,
Rust 298, Go 38, harness 615/615 rss.

## 74. v3.15.0 — skip unchanged tests (Blood-inspired)

`grass test` no longer recompiles and reruns a test
whose pass cannot have changed. The idea is Blood's
(anomalyco/blood, pre-alpha): skip unchanged tests so
the agent loop stays fast. Grass's version is bounded
by what Grass can prove changed: the cache key is a
sha256 over the test file plus every transitive
import — the `grassc deps` closure, the same list
`grass lock` pins, so the cache can never disagree
with the compiler about what a test is made of — plus
the grass version, the grassc binary's own sha256,
the platform, and the working directory. A hit is
reported `CACHED` (tree: `✓ cached`, summary counts
it: `2/2 tests passed (2 cached)`), counts as passed,
and compiles and runs nothing.

The record is `.grass-test-cache.json` in the tested
directory (single-file mode: the file's directory):
`{"version":1,"grass":"3.15.0","tests":{<path relative
to that directory>: <closure hash>}}`, written
atomically through the fmt writer, mode preserved, a
symlinked cache path refused. Only passes are
recorded; a compile or run failure evicts the entry,
so restoring the old source reruns instead of
resurrecting the old pass. Entries for tests outside
the current run are kept (a single-file run must not
evict a directory run's passes), bounded at 4096.
A missing, unreadable, or corrupt cache — bad JSON,
trailing data, unknown fields, wrong version,
malformed hash — is an empty cache: everything
reruns and the next write replaces it. Corrupt means
rerun, never skip on a guess. A cache write failure
warns on stderr and changes no exit code; the cache
is an optimization, never a gate. `--no-cache`
neither reads nor writes it. `.gitignore` covers the
cache file.

The honest limit, stated in README and the code: the
hash covers source, not the world. A test that reads
files, env, the network, the clock, or `exec` output
can pass once and be skipped while that world
changes; such tests belong under `--no-cache`. Anyone
who can write the cache can forge a pass, exactly
like a Makefile timestamp; delete it in directories
that are not yours. Concurrent runs race the atomic
rename, last writer wins, lost entries simply rerun.
Rejected: mtime keys (clock skew and same-second
edits lie; content hash is the lockfile mechanism
already trusted), caching failures (a failure must
stay loud and current), a global cache directory
(the record belongs next to the tests it describes,
visible and deletable), caching compiled binaries
(skip means skip; a binary cache is a different
feature with its own staleness surface).

Tests: +1 Go (cache skip, import-change rerun of
exactly the dependent, failure eviction, corrupt
rerun, --no-cache read/write abstinence); the symlink
test now expects CACHED on its second run. Counts:
337 tests (298 Rust + 39 Go), harness 615/615 VA +
forced RSS, leak-allowed 0. Phone v3.15.0 NOT
VERIFIED: expect banner v3.15.0, Rust 298, Go 39,
harness 615/615 rss.

## 75. v3.15.1 — test-cache audit MEDIUMs fixed

The v3.15.0 audit confirmed three cache-correctness
MEDIUMs, all fixed by mechanism. (1)
`CACHE-UNHASHED-COMPILE-INPUTS`: the closure hash
covered source + grassc only, so an invalid
grass.policy or CC=/bin/false after a pass still
reported CACHED rc0, contradicting "everything that
decided the pass". The hash (domain bumped to
grass-test-cache-v2) now also covers the grass
binary itself, CC as named and as resolved (path +
binary sha256, so a swapped cc under the same name
misses too), GRASS_GRASSC, and the grass.policy
beside the test file — absent vs present-with-content
hash differently, present-but-unreadable refuses to
hash so the compile reports it. (2)
`CACHE-DEPS-BREAK-NO-EVICT`: a deps/closure failure
(parse error, missing import) left the recorded pass
in place, so restoring the source resurrected CACHED
without a rerun; any hash failure now evicts the
entry, like compile and run failures already did.
(3) `CACHE-CONCURRENT-NO-MERGE`: concurrent runs
wrote back the snapshot they loaded, losing each
other's entries and resurrecting evicted failing
entries. A run now records only its own deltas
(passes set; failures evict) and merges them into a
fresh re-read under an advisory flock on
.grass-test-cache.json.lock (left behind empty,
gitignored; off Linux/Android the merge still
re-reads, only serialization is missing). Cached
hits contribute no delta, so a concurrent eviction
is never undone by a hit. The 4096 bound applies to
the merged state. A run with no deltas writes
nothing.

Tests: +1 Go (CC change reruns and fails, invalid
policy reruns and fails, deps break evicts and
restore reruns, concurrent single-file runs merge
both entries). Counts: 338 tests (298 Rust + 40 Go),
harness 615/615 VA + forced RSS, leak-allowed 0.
Phone v3.15.1 NOT VERIFIED: expect banner v3.15.1,
Rust 298, Go 40, harness 615/615 rss.

## 76. v3.16.0 — clone() deep copy + json_del

Post-roadmap function pair on zyel's pick (2026-12-26,
"clone() + json_del"), closing the two "belum
diputuskan" items from the v3.13.1 remainder list.
Sharing stays the default semantics; these are the
explicit independence/removal tools.

`clone(x)` deep-copies an array, a map, or a JSON
value. No part of the copy aliases the original:
fresh blocks, fresh map entries and key copies,
fresh JSON nodes with duplicated string leaves and
keys. Sharing *inside* the value is preserved by a
memo table (original block -> copy, one table per
clone call, freed on return): a child shared twice
stays one shared child in the copy, a memo hit
retains, and a DAG built by repeated `json_set`
self-store clones in time linear in distinct
blocks. Tree expansion was rejected: `[x, x]`
nesting or self-store to depth 128 would clone
exponentially, a cost the programmer cannot see
from the call site. Array/map capacity is preserved
so the copy's push/insert cost profile matches the
original; a map's seeded hash index copies verbatim
(entry positions and key hashes stay valid in the
same process), a JSON object's index is rebuilt
(its slots pointer points inside its own
allocation). Statically known scalar/string/bool/
float arguments are a compile error naming why
(numbers, strings and bools already copy freely);
an unproven polymorphic argument dispatches on its
runtime shape tag, containers deep-copy and scalars
pass through, so `fn dup(x) => clone(x)` works for
both. The copy is materialised at the call site,
before any later subexpression can mutate the
original. Recursion depth is the value's nesting
depth, the same bound the release helper already
recurses to. Implementation is a new embedded C
runtime (`clone_runtime.c`, array/map layouts plus
memo) calling `grass_json_clone` in
`json_runtime.c` (its own memo for JSON-internal
sharing; the outer memo also records JSON blocks
so a JSON value shared by two parents stays
shared); both link only when a program clones.
Generating the memo walk in Cranelift IR was
rejected as too error-prone for the same semantics.

`json_del(obj, key)` is functional like `json_set`:
a shallow copy without the entry, children
retained, order of the rest preserved, base and
aliases unchanged. A missing key still returns a
copy, never an error (deleting what is not there
changes nothing, and the result must not alias the
base's top level). Depth is recomputed exactly
from the remaining children, so deleting the deep
child makes the result wrappable again. The hash
index rebuilds at the usual >=16 threshold;
deleting down across it drops the index. Wrong
kind is the same clean fatal shape as `json_set`;
the key cap is 16 MiB, mirroring `json_set` (the
read-only `json_get`/`json_has` have no cap).
Array-element deletion was not built; it stays
undecided.

`clone` and `json_del` are keywords (81 lexer
keywords; editor lists updated, gated both ways).
Tests: +3 Rust (clone/json_del semantics incl.
sharing preservation, >=16-entry map/JSON index
shapes, polymorphic scalar passthrough, DAG
self-store, depth-128 clone and delete-then-rewrap;
compile/runtime errors; RC leak loop under RSS
cap), harness +1 corpus (`clone_json_del.grass`)
and +2 leak shapes (`leak_clone`, `leak_json_del`),
oracle models both (deepcopy with memo, functional
delete). Counts: 341 tests (301 Rust + 40 Go),
harness 618/618 (476 enum + 18 negative + 74
corpus + 50 leak) VA + forced RSS, leak-allowed 0.
Phone v3.16.0 NOT VERIFIED: expect banner v3.16.0,
Rust 301, Go 40, harness 618/618 rss.

## 77. v3.17.0 — LSP-lite (grass lsp + grassc diagnose)

On zyel's order (2026-12-26, "Antriin lsp, terakhir
contact verifier" — LSP first, contract verifier
last; the verifier is not in this version). §69
rejected an LSP for one stated reason: grassc had no
check-only mode, so diagnostics per keystroke would
link a binary each time, and hover/completion would
need unexposed compiler internals. Both halves are
answered without exposing internals: a read-only
diagnose mode in the compiler, and hover/completion
from a gated keyword table plus declared symbols.

Design (Go shell, Rust brain, as everywhere):

- `grassc diagnose <input.grass>` (new): entry source
  on stdin, JSON diagnostics on stdout always, exit 0
  clean / 1 with diagnostics / 2 usage. It is exactly
  the front half of compile — lex, parse, merge
  imports, typecheck — on the same large-stack thread
  shape, with no codegen, no link, no execution and
  no file written. The input path names the document:
  the buffer is diagnosed instead of the file on disk
  (unsaved edits count, the saved file is never read
  for the entry), imports resolve relative to the
  document's directory through the existing bounded
  loader (depth 16, 64 files, 32 MiB/file, 64 MiB
  total), and diagnostics name the document or the
  imported file that owns them (per-function file
  tracking from CP3). Stdin is read bounded (32 MiB
  cap+1, UTF-8 checked). Stated limits: errors only
  codegen/link could find (missing `cc`, OpenSSL link
  failure) are out of scope — diagnose answers "does
  this source check", not "does it link here"; a
  not-yet-saved document has no canonical path, so an
  import cycle back to it fails as an unreadable
  import instead of a named cycle (an existing
  document's canonical path still seeds cycle
  detection). `diagnose` takes only the input path;
  `-o`/`--policy`/`--mode`/`--diagnostics-json` are
  usage errors (output is always JSON), and `deps`
  now rejects `--mode` too instead of ignoring it.
- `grass lsp` (new, cmd/grass/lsp.go): stdio JSON-RPC
  with Content-Length framing. Advertised exactly:
  full-sync open/change/close, publishDiagnostics,
  hover, completion, UTF-16 positions, serverInfo.
  Lifecycle per spec: requests before initialize get
  -32002, a second initialize and requests after
  shutdown get -32600, unknown requests -32601
  MethodNotFound, unknown notifications dropped,
  exit code 0 only when shutdown preceded exit (or a
  clean EOF after shutdown), else 1. Diagnostics are
  grassc's via `grassc diagnose` per open/change —
  no Go parser decides validity, no temp file (buffer
  on stdin), no network, no program execution, no
  user file written. Diagnostics in an imported file
  publish under that file's `file://` URI and are
  cleared when a later round is clean or the document
  closes; the document itself always publishes (empty
  clears), with its version. Hover/completion: the 81
  lexer keywords/builtins (signature + explanation;
  table gated against lexer.rs both ways like the
  editor lists) plus symbols declared in the open
  document (`fn name(params)`, `let [mut] name`,
  `name :=`, `for name in`, parameters) from a
  bounded lexical scan that skips strings/comments.
  Completion is prefix-filtered, label-sorted,
  deduplicated and capped; hover inside a string or
  comment is null.
- Positions: grassc columns are 1-based Unicode
  scalar (char) columns — verified in the lexer
  (one char per advance) and pinned by a Rust test
  with an astral character before the error — and
  LSP positions are UTF-16 code units, so ranges are
  converted through the actual line text in both
  directions (diagnostic range out, hover/completion
  position in; a position inside a surrogate pair
  clamps to that scalar). For an imported file the
  line text is a bounded read (2 MiB) used only for
  column conversion; past that, scalar columns are
  published as-is (exact for ASCII lines, stated).

Bounds (all clean errors/diagnostics, never a panic
or unbounded allocation): header block 8 KiB,
message body 4 MiB (an oversize body up to 64 MiB is
discarded in bounded chunks, answered -32600, and
the server keeps serving; past 64 MiB it answers and
exits rather than discarding an unbounded stream on
trust; malformed/missing/duplicate Content-Length
and truncated framing answer once and exit 1),
document 1 MiB and 32 open documents (refusals
publish a limit diagnostic on the document instead of
silence that looks like a clean file; the document
is not held, hover/completion answer null/empty),
100 diagnostics per round, message text 2000 runes,
512 declared symbols (names ≤128 bytes, ≤64 params
in a detail), 128 completion items (isIncomplete
when capped), diagnose deadline 15s (child killed,
diagnostic says so), diagnose output capture 1 MiB.
URIs are `file://` only (empty/localhost host,
absolute path, no query/fragment); other schemes are
ignored, not served. A ranged (incremental) change
is dropped whole — full sync was advertised, and
applying a ranged change as a full replace would
corrupt the buffer. Malformed JSON is -32700 and the
stream stays in sync; batch arrays, non-object
messages, bad ids and wrong jsonrpc versions are
-32600; invalid hover/completion params are -32602.

Rejected scope, stated: definition, references,
rename, formatting (grass fmt - already exists),
code actions, document/workspace symbols, semantic
tokens, incremental sync, save notifications,
untitled/non-file buffers, multi-root/workspace
features, completion resolve/snippets, and
scope-/type-aware completion (declared-symbol scan
is lexical, first declaration wins, imported symbols
not offered — hover on an imported function name is
null, its diagnostics still publish). No editor
extension is shipped; editors/README.md carries the
generic client shape and a Neovim snippet:

```lua
vim.api.nvim_create_autocmd("FileType", {
  pattern = "grass",
  callback = function(args)
    vim.lsp.start({
      name = "grass lsp",
      cmd = { "grass", "lsp" },
      root_dir = vim.fn.getcwd(),
    }, { bufnr = args.buf })
  end,
})
```

The protocol is tested by speaking framed JSON-RPC
to the real binary; no specific editor integration
is claimed as tested. The contract verifier remains
queued last, untouched by this version.

Tests: +2 Rust (diagnose checks the unsaved buffer
over a broken saved file and vice versa, imports
relative to the document, unsaved-new-document,
import error naming the import; diagnose/deps
argument rejection and the scalar-column pin) and
+5 Go (framed session against the real binary +
grassc: capabilities, diagnostic appear/clear on
change/close, hover declared+builtin, sorted
completion with exact count, shutdown/exit 0, saved
file byte-identical and no litter; malformed/
oversize/lifecycle incl. fatal framing; bounds and
document rules incl. import publish/clear, ranged
change dropped, completion cap, exact diagnose call
count; UTF-16 conversion both directions; keyword
table gated both ways). Counts: 348 tests (303 Rust
+ 45 Go), harness 618/618 VA + forced RSS,
leak-allowed 0. Phone v3.17.0 NOT VERIFIED: expect
banner v3.17.0, Rust 303, Go 45, harness 618/618 rss.

## 78. v3.18.0 — contract verifier (grass verify-contract)

On zyel's order (2026-12-26, "Antriin lsp, terakhir
contact verifier" — LSP first in §77, the contract
verifier last; this is that last item). The problem
it answers: a contract call drafted by an agent or
copied from a post is opaque bytes by the time it
reaches a wallet — wrong chain, one mistyped address
character, a selector that is not the function named,
calldata that does not encode the arguments shown, a
value with three extra zeros. `grass verify-contract
<preview.json> [--yes]` checks the call byte-for-byte
offline and shows exactly what would be signed
elsewhere, before a human takes it to a wallet.

Design (Go shell only; grassc untouched except the
version bump — no language surface changes):

- Preview-only, safety first. The command NEVER
  signs and NEVER sends. There is no wallet, no
  private-key/seed/password handling, no RPC and no
  network code path at all; a test scans the source
  for net/exec/write surface and asserts a run
  leaves no files behind, so preview-only is a
  property of the code, not a promise in the output.
  Input carrying secret-looking fields (private_key,
  seed_phrase, mnemonic, password, api_key, and kin,
  at any nesting level) is refused loudly with the
  reason, not a bare unknown-field error: their
  presence means the file was not meant for a preview
  tool. What cannot be known offline is said, not
  smoothed over: an expected_codehash without
  deployed_code is printed NOT checked, an unlisted
  chain_id's name is "not verified offline", a
  calldata-only selector is "unverified".
- Input: one strict JSON object in a bounded regular
  file (256 KiB, the existing bounded reader).
  Unknown fields, duplicate keys (a token pre-scan;
  the decoder alone would silently keep the last),
  trailing data, nesting past 32 and non-object top
  values are errors. Fields: chain_id (plain integer
  > 0; float/exponent forms refused), to (0x + 40
  hex; mixed-case must carry a valid EIP-55
  checksum, all-lower/all-upper accepted with a
  not-checksummed warning, the zero address refused
  fail-closed), value_wei (canonical decimal string
  below 2^256 — no sign, fraction, exponent, hex or
  leading zeros; rendered also as exact ether, no
  float ever touches it), function + args and/or
  calldata (0x hex; 1-3 byte calldata refused),
  gas_limit (optional), expected_codehash and
  deployed_code (optional).
- Agreement checks, the point of the tool: the
  selector is keccak256(signature)[0:4] over the
  exact signature text (spaces and non-canonical
  aliases like uint for uint256 refused, because
  they hash to a different function). function+args
  encodes canonically; if calldata is also supplied
  it must equal selector+encoding byte-for-byte.
  function+calldata without args decodes the
  arguments canonical-only — offsets exactly where
  the encoder puts them, tails contiguous, lengths
  bounded, address/bool/uint/int/bytesN padding and
  sign extension exact, no trailing bytes — then
  re-encodes and compares, so the previewed call is
  the supplied call. calldata alone previews with an
  unverified-selector warning; neither is a plain
  transfer, warned as such. gas_limit must clear the
  intrinsic minimum (21000 + 4/zero byte + 16/nonzero
  byte of calldata) and a 30,000,000 sanity cap.
  expected_codehash vs supplied deployed_code (cap
  24,576 bytes, the EIP-170 limit) compares locally;
  empty supplied code warns the target holds no
  contract. Warnings also cover non-zero value,
  zero-address arguments and missing gas_limit.
- ABI subset, stated: address, bool, uintN/intN
  (N = 8..256 step 8), bytesN (1..32), bytes,
  string, and one-dimensional arrays (dynamic or
  fixed) of static element types. Tuples, nested
  arrays and arrays of dynamic types are refused,
  never guessed. Arguments are JSON values with
  precision-safe shapes: uint/int as decimal strings
  (a JSON number is refused), address/bytes as 0x
  hex strings (address arguments checksum-validated
  too), bool as a JSON boolean, string as a string.
  Bounds: 64 parameters, 256 array elements, 4096
  string bytes, 8192 bytes-arg bytes, 32 KiB
  calldata, 512 signature characters.
- Keccak-256 is implemented in pure Go in the CLI
  (cmd/grass/contract.go): the CLI is standard-
  library only and golang.org/x/crypto is not
  vendored, so legacy-Keccak padding (0x01, not NIST
  SHA3's 0x06) is hand-rolled and pinned by known
  vectors (empty, "abc", the 135/136-byte padding
  edge, a 200-byte multi-block input cross-checked
  against an independent implementation, and the
  ERC-20 transfer/approve/balanceOf selectors).
- Acknowledgement gate: the preview always prints
  in full, plain and deterministic, piped or not —
  --pretty/--quiet are accepted for CLI consistency
  but never restyle or suppress a safety surface.
  The verdict ("PREVIEW ONLY — not signed, not
  sent") prints only after acknowledgement: typing
  the last 6 hex characters of the calldata hash on
  a terminal (stdin and stdout both TTYs), or an
  explicit --yes for scripts. A non-terminal without
  --yes is refused even if the token is piped in;
  a wrong token or EOF is refused; the preview is
  shown either way, the verdict is not. Exit codes:
  0 acknowledged, 1 verification failed or refused,
  2 usage. `examples/contract-preview.json` is the
  worked example, gated by a test that verifies it
  end to end.

Threat model, stated: the preview file is untrusted
(agent-drafted or copied), so parsing is strict and
bounded and every ambiguity fails closed. The tool
defends against drafting/copying errors and against
a described call differing from the encoded call. It
does not defend against a malicious contract (what
the call does on-chain is out of scope), a wrong
chain_id the user believes is right, code at the
target differing from supplied deployed_code (only
an RPC could check, and there is none), or a human
acknowledging without reading — the typed hash
fragment forces eyes onto the hash, it cannot force
comprehension. Rejected scope: signing, sending,
wallet/key handling of any kind, RPC or any network
check, source verification, simulation/eth_call,
gas estimation, ABI-file input, tuples and the
wider ABI, EIP-712 typed data, and non-EVM chains.
Each would either move the tool toward custody or
toward trusting a network answer; both are the
opposite of its job.

Tests: +6 Go (keccak vectors incl. selectors;
valid preview over every supported type family with
value/codehash/warnings, calldata-only and plain-
transfer shapes, shipped example gated; calldata
decode path plus encode/decode round-trip;
30-case rejection table — bad checksum, zero
address, value float/hex/leading-zero/overflow,
selector and calldata/args mismatch, non-canonical
padding, trailing calldata, secret fields top-level
and nested, unknown/duplicate/trailing, tuple/alias/
nested-array, uint-as-number, width overflows, gas
below intrinsic and absurd, codehash mismatch — and
oversize file; yes-gate terminal accept/wrong/EOF,
non-terminal refusal, --yes, usage exit 2; never-
signs source scan, no files left, --quiet cannot
suppress). Counts: 354 tests (303 Rust + 51 Go),
harness 618/618 VA + forced RSS, leak-allowed 0.
Phone v3.18.0 NOT VERIFIED: expect banner v3.18.0,
Rust 303, Go 51, harness 618/618 rss.

## 79. v3.18.1 — v3.18 audit fix (empty CC, driver env, lock bound)

The v3.18.0 audit (XU-20261226-005) was PASS WITH
WARNINGS, phone GREEN scoped (2026-12-27: banner
v3.18.0, Rust 303, Go 51, harness 618/618 `rss`),
with one MEDIUM and three LOWs, all in or around
the test cache. This release fixes them by class:

- MEDIUM `CACHE-CC-EMPTY-NORMALIZATION`:
  `collectCacheInputs` read CC with `os.Getenv` and
  normalized "" to the default `cc`, while grassc
  defaults only when CC is absent and runs a
  present-empty CC as "" — a linker failure. A pass
  recorded with CC absent therefore reported CACHED
  under `CC=''`, masking the failure (the audit's
  control run failed). Fix by class, not by special
  case: every hashed environment variable is now
  encoded by exact state — absent, or present with
  its value, empty included (`envState`) — and CC
  resolution mirrors grassc exactly (absent → `cc`,
  present → as given). Where a consumer treats
  empty as unset (GRASS_GRASSC), distinguishing
  them costs at most a needless rerun; the reverse
  direction is the one that masked failures. The
  closure-hash domain rises to `grass-test-cache-v3`.
- LOW driver-env unhashed: the variables the
  compile/link/run machinery consults beyond CC and
  GRASS_GRASSC are now hashed (`driverEnvNames`):
  PATH (driver subtool lookup: as/ld/collect2),
  TMPDIR and HOME (temp placement, clang user
  config), the gcc/clang include/library search
  variables (CPATH, C_INCLUDE_PATH,
  CPLUS_INCLUDE_PATH, OBJC_INCLUDE_PATH,
  OBJCPLUS_INCLUDE_PATH, LIBRARY_PATH),
  COMPILER_PATH and GCC_EXEC_PREFIX (subtool/specs
  lookup), CCC_OVERRIDE_OPTIONS and the clang
  config-directory variables, LDEMULATION and
  GNUTARGET (ld), the loader variables
  (LD_LIBRARY_PATH, LD_PRELOAD, LD_AUDIT, and the
  DYLD_ kin), SOURCE_DATE_EPOCH, and
  GRASS_NO_DEDICATED_STACK (read by every compiled
  Grass program). Make variables (CFLAGS and kin)
  are deliberately not hashed: the cc driver does
  not read them, so they cannot change the outcome.
  Arbitrary env a test reads itself remains the
  stated --no-cache limit; config files beside the
  driver binary (clang.cfg and kin) remain
  unhashed, bounded by the resolved-driver hash
  plus HOME/config-dir state.
- LOW cache lock no timeout: the advisory flock
  blocked forever behind a stuck or hostile
  holder, hanging a run whose tests had finished.
  The wait is now bounded (5s, LOCK_NB polling);
  on timeout the save warns and skips the cache
  update — always safe, since the cache is an
  optimization and the exit code never depended on
  it. Off Linux/Android the lock stays a no-op and
  the timeout has nothing to bound.
- LOW README stale 348: the two current-count
  claims still said 348 tests (303 Rust + 45 Go),
  the v3.17 numbers; corrected to the exact
  current counts. Historical per-version counts
  (including §77's 348) are unchanged.

Tests: +2 Go (empty-CC rerun-and-fail plus
LIBRARY_PATH/PATH driver-env rerun/hit/rerun
against the real binary and grassc; cache-lock
timeout unit test — named error after ~100ms
against a held lock, acquirable after release).
Counts: 356 tests (303 Rust + 53 Go), harness
618/618 VA + forced RSS, leak-allowed 0. Phone
v3.18.1 NOT VERIFIED: expect banner v3.18.1,
Rust 303, Go 53, harness 618/618 rss.

## 80. v3.18.2 — v3.18.1 audit fix (dependency-output env)

The v3.18.1 audit (XU-20261227-001) was PASS WITH
WARNINGS, MEDIUM closed, with one LOW residual
sibling in the test cache, fixed here by class:

- LOW `CACHE-DRIVER-ENV-DEPENDENCIES-OUTPUT`:
  `DEPENDENCIES_OUTPUT` and `SUNPRO_DEPENDENCIES`
  were not hashed. Under either, gcc writes a
  dependency file while compiling the embedded C
  runtimes and fails the link when that path is
  unwritable (verified against gcc 13.3: exit 1,
  "opening dependency file ... No such file or
  directory"; a link-only invocation with no C
  input is unaffected, which is why the regression
  test uses `args()` to pull in `sys_runtime.c`).
  A pass recorded without them therefore reported
  CACHED under an environment that would not
  reproduce it. Both names are now hashed with
  exact absent/present-empty/value state.
- Siblings, comprehensively: an exact-name list
  invites the next missed variable, so the
  namespaces the compile/link/run machinery owns
  are now hashed by prefix (`driverEnvPrefixes`):
  every present `LD_`/`DYLD_` loader variable,
  `GCC_`/`CLANG_`/`CCC_` driver variable,
  `COLLECT_` collect2 variable, `GLIBC_`/`MALLOC_`
  libc variable, `OPENSSL_`/`SSL_` trust variable,
  `LC_` locale variable, `GRASS_` variable, and
  `CCACHE_`/`SCCACHE_`/`DISTCC_` wrapper variable
  (for when CC is such a wrapper). A prefix
  variable appearing, disappearing, or changing
  value changes the hash; absent ones contribute
  nothing. Exact names also grew: `ZERO_AR_DATE`,
  `PREFIX` (read by the HTTP runtime for the
  Termux CA bundle) and the OpenSSL trust names
  (`SSL_CERT_FILE`, `SSL_CERT_DIR`,
  `SSLKEYLOGFILE`), `LANG`/`LANGUAGE`/`TZ`,
  `XDG_CONFIG_HOME` (clang user config),
  `SDKROOT`/`MACOSX_DEPLOYMENT_TARGET`/
  `IPHONEOS_DEPLOYMENT_TARGET`/`DEVELOPER_DIR`/
  `TOOLCHAINS` (Darwin driver/linker), and the Go
  runtime variables that steer the grass binary
  itself (`GODEBUG`, `GOTRACEBACK`, `GOMEMLIMIT`,
  `GOGC`, `GOMAXPROCS`). Make variables (CFLAGS
  and kin) remain deliberately unhashed: the cc
  driver does not read them. Arbitrary env a test
  reads itself remains the stated --no-cache
  limit; config files beside the driver binary
  (clang.cfg and kin) remain unhashed, bounded by
  the resolved-driver hash plus HOME/config-dir
  state. The closure-hash domain rises to
  `grass-test-cache-v4`.

Tests: +1 Go (dependency-output variables rerun
and, where the platform cc fails on them, FAIL
instead of CACHED — probed at runtime so a driver
that ignores them still must rerun; prefix
namespace appear/change/disappear rerun, same
value hits). The new test fails at base with
CACHED, as the audit reported. Counts: 357 tests
(303 Rust + 54 Go), harness 618/618 VA + forced
RSS, leak-allowed 0. Phone v3.18.2 NOT VERIFIED:
expect banner v3.18.2, Rust 303, Go 54, harness
618/618 rss.

## 81. v3.19.0 — package registry, local-first and lock-pinned

Item 1 of the post-v3.18 queue. The §70 decision
(no registry, no network fetch, no semver
resolution) is narrowed, not reversed: what lands
is a registry that cannot fetch.

Design, bounded:

- A registry is a local directory holding a
  `registry.json` index plus the `.grass` files it
  names: `{"version":1,"packages":[{"name",
  "version","path","sha256"}]}`. The index is read
  strictly (one JSON value, no unknown fields,
  ≤1 MiB, ≤1024 packages, no duplicate
  name@version, paths relative, `.grass`, and
  inside the registry — the canonical file must
  stay inside the canonical registry directory, so
  a symlinked entry cannot point a pin outside).
- `grass list [--registry <dir|index.json>]` lists
  the index sorted (default `./registry`, else
  `$GRASS_REGISTRY`). `grass add [--registry <dir>]
  name@version [entry.grass]` resolves that exact
  name@version, verifies the file's sha256 against
  the index before pinning anything, and pins
  name, version, path (relative to the lock
  directory) and sha256+bytes in `grass.lock`
  lockfile version 2 — beside the entry when one
  is named, else in the current directory. An
  existing lock keeps its entry, file pins and
  other packages; re-adding a name replaces its
  one pinned version. `grass lock` refreshes file
  pins and preserves package pins (a malformed
  existing lock is refused, not overwritten, so
  pins are never silently dropped); `grass verify`
  checks package pins even before anything imports
  them. Lockfile v1 (files only) still parses;
  packages require v2.
- Source imports by name: `import "math"` or
  `import "math@1.0.0"`. `grassc` resolves only
  through the nearest `grass.lock` at or above the
  importing file's directory — the first lock found
  decides (malformed lock, missing pin, or version
  mismatch errors there; no upward search into a
  parent project) — and verifies sha256+bytes
  against the pin before merging, diamond imports
  through a different pin included. A changed
  package file is a compile error naming the pin,
  never a silent substitution. The pinned file is
  in the `grassc deps` closure, so the lockfile
  file pins and the test-cache hash cover it.
  Transitive imports inside a package keep CP3
  rules (relative `.grass` paths, or bare names
  resolved the same way from the package's
  directory).
- Versions are exact `x.y.z` (optional `-pre` /
  `+build`): no ranges, no `latest`, nothing to
  drift between review and run. Package names are
  lowercase `[a-z][a-z0-9_-]*`, the same shape on
  both sides, so a name that can be added can
  always be imported.
- No network, by construction: a URL registry is
  rejected by name, and `--fetch` is parsed only
  to be rejected clearly (exit 2), so no
  invocation can fetch by accident or by flag.
  The compiler never reads a registry index at
  compile time; `grass add` is the one place a
  registry is consulted. Rejected scope, stated:
  network fetch/registries, semver ranges,
  transitive registry dependencies declared by a
  package (a package's own bare imports resolve
  through the project's lock like any other),
  multi-file packages (one `.grass` file per
  package; it may import sibling files by relative
  path, which the deps closure then pins),
  publishing/signing.
- Implementation notes: Go owns the registry and
  lock writing (`cmd/grass/registry.go`); Rust owns
  pin resolution at compile time, with a bounded
  strict JSON reader for `grass.lock` (duplicate
  keys and trailing data rejected, mirroring the
  Go side) and a hand-rolled SHA-256 pinned by
  FIPS 180-4 known-answer tests — no new
  dependency on either side. Example:
  `examples/packages/` (registry + app + pinned
  lock, verified and run). One bug was caught by
  that example before the tests were written: a
  relative `--registry` path produced a pin path
  relative to the wrong directory; the registry
  path is absolutised before canonicalising, and a
  regression test adds through a relative registry.

Tests: +3 Rust (SHA-256 known answers; package
import resolves through the pin, deps lists it,
compiles and runs; unpinned / malformed lock /
version mismatch / tampered bytes all reject) and
+3 Go (list/add/import-by-name/lock-preserves/
verify/tamper end to end; `--fetch`, URL registry,
range/latest, missing package, escaping index
path, index hash mismatch and duplicate index
entries all reject and pin nothing; add without an
entry pins `./grass.lock`, subdirectory program
resolves through the ancestor lock, re-add
replaces the one pinned version, old-version
import fails). Counts: 363 tests (306 Rust + 57
Go), harness 618/618 VA + forced RSS, leak-allowed
0. Phone v3.19.0 NOT VERIFIED: expect banner
v3.19.0, Rust 306, Go 57, harness 618/618 rss.

## 82. v3.20.0 — WebAssembly target, core subset

Item 2 of the post-v3.18 queue. `grass build --target
wasm32 <file.grass>` produces a `.wasm` module (default
name: stem + `.wasm`; `-o` overrides; `--target native`
is the existing default; `run`/`check` reject
`--target` by name instead of silently running native).
Cranelift compiles WebAssembly to native code; it does
not emit modules, and adding a wasm-encoder dependency
for this would cost the phone a new crate for a bounded
job, so the backend is a hand-rolled encoder
(`compiler/src/wasm.rs`, no new dependency) over the
same typed HIR the native pipeline consumes. Load,
imports (local + pinned packages) and typechecking are
shared, so type errors are identical on both targets;
the subset gate runs after typechecking.

Subset, stated and enforced whole-program (unused
functions included, every function is emitted):
int/bool/float/string values, each riding in one i64
word exactly like the native scalar representation
(floats as bits, strings as a linear-memory pointer),
which is what lets a polymorphic `fn id(x) => x` work
at int, string and bool with one wasm function;
declarations, assignment, if/else, while,
break/continue, return, print of int/bool/float/
string; arithmetic and comparisons int and float,
short-circuit &&/||, string ==/!=, if-as-value, calls
and recursion; builtins len (string only), concat,
contains, starts_with, to_string, to_float,
float_to_int (saturating, i64.trunc_sat_f64_s),
eprint, assert, exit_code. Everything else — arrays,
maps, JSON, HTTP, for, indexing/index-assignment,
push/has/del/clone, len of an array, print of a
container or unpinned value, and every other builtin
by name (env, substring, float_to_string, exec, ...) —
is a compile error. The gate walks the AST first so
the diagnostic carries the construct's file/line/
column (imports included); the HIR walk repeats the
checks as a backstop for shapes the AST cannot judge
(len of an array variable, print of an unpinned type),
where the message is the same but unpositioned.

Host contract: exports `memory` and `main` only;
imports from `env` only what the program uses —
print_int(i64), print_bool(i32), print_float(f64),
print_string(ptr, len), eprint_string(ptr, len),
assert_fail(msg, loc), exit_code(i64) pre-clamped to
0..=255 with the host required not to return, and
fmod(f64, f64) only when float % is used (wasm has no
fmod instruction). Print imports add the newline;
float formatting is the host's job. No WASI: no files,
env, args, clock, network. `examples/wasm-host.mjs`
is a Node host for the whole contract, reproducing
the native shortest-round-trip float format;
`examples/wasm.grass` is the proof program (fib,
concat, float, bool). Strings are length-prefixed
(i32 byte length + UTF-8 bytes) in a data segment
from offset 1024, literals deduplicated;
concat/to_string results come from a bump allocator
over the exported memory, grown on demand, never
freed (instance lifetime bounds them, the interning
trade-off). Helpers (alloc, str_eq, contains,
starts_with, concat, to_string, emit/eprint, assert,
exit) are hand-encoded and included only when used,
like the imports. Differences from native, stated in
README: concat over the 16 MiB cap traps instead of
message + exit 1; int div/rem by zero traps as native
and i64::MIN / -1 traps where ARM64 wraps; recursion
overflow traps on the host stack instead of the clean
recursion-too-deep message; the module needs
WebAssembly 2.0 (trunc_sat, memory.copy). A rejected
or unwritable build leaves an existing output
byte-identical: encoded in memory, temp file + rename
(rename replaces a symlink itself, never its target).
Parameter/local counts past engine caps (1000/50000)
are named diagnostics, not modules every host rejects.

Tests: +3 Rust (core program executed under Node via
the shipped host — fib recursion, polymorphic id at
three types, block-fn returns, while break/continue,
concat/len/contains/starts_with/string equality/
to_string incl. i64::MIN, float arithmetic/%/print
formats incl. inf/nan/-0.0/1e+16, short-circuit
non-evaluation, eprint return + stderr, assert true,
wrapping overflow; exit_code clamps and stops the
program; assert failure reaches the host with message
+ file:line; where node is absent the same test falls
back to structural checks — magic, section order,
imports, exports — stated, never a skip; unsupported
constructs reject by name with the array literal's
exact line/column, unused functions included;
imports-only-what-is-used for int/string/float/quiet
programs) and +2 Go (build --target wasm32 default
stem.wasm + explicit -o with --target= spelling, wasm
magic, no temp litter; unknown/duplicate target and
run/check --target are usage errors, array program
rejects naming the construct at its line and leaves a
pre-existing output byte-identical). Counts: 368 tests
(309 Rust + 59 Go), harness 618/618 VA + forced RSS,
leak-allowed 0. Phone v3.20.0 NOT VERIFIED: expect
banner v3.20.0, Rust 309, Go 59, harness 618/618 rss.

## 83. v3.21.0 — REPL, session chunks over the existing pipeline

First item of the post-v3.20 queue (watch, VSCode grammar,
namespace modules, doc generator remain, in that order).
`grass repl` lives entirely in the Go CLI
(`cmd/grass/repl.go`): no new dependency, no parser or
interpreter in Go, no grassc change beyond the version bump.
The session is source chunks — imports and fn definitions at
top level, statements inside a generated `fn main()` — and
every chunk recompiles the whole session through the same
grassc pipeline `grass run` uses, in one temp dir removed on
exit. A statement chunk also runs the compiled program in the
user's cwd with empty stdin (stdin belongs to the REPL;
`read_stdin` sees EOF, `args()` is empty); an import/fn chunk
is compile-only, so defining a function never re-runs earlier
statements. Bare expressions echo via a generated
`print(...)` wrapper; classification (top level vs main,
statement vs expression) is a bounded lexical scan in the LSP
shell's shape, and grassc decides validity of everything
submitted. Multi-line input continues while braces/parens/
brackets are unbalanced outside strings/comments (`} else {`
stays on one line). Commands: `:help`, `:show` (the generated
program), `:clear`, `:quit`/`:exit`. Banner and prompts go to
stderr and only on a TTY; piped stdin is a script with program
output only on stdout and exit 1 if any chunk failed.

The design cost, stated in :help, README, and the banner:
running a statement REPLAYS every earlier statement. Their
stdout/stderr is suppressed by a random marker printed
between the committed statements and the new chunk (only
post-marker output is shown; the marker writer is streaming
and bounded, so replay output cannot exhaust memory), but
side effects repeat — write_file/append_file, HTTP, exec,
and sleep in an earlier chunk happen again on every later
statement chunk. Avoiding replay needs an interpreter or a
persistent process with serializable state; neither exists,
and hiding the repetition would be worse than stating it.
Measured, not theorized: an append_file chunk followed by
four statement chunks (one assert-failing) appended five
lines. A chunk commits to the session only after compiling
and (for statements) exiting 0, so a failed chunk never
poisons the session; side effects a failing chunk already
made are not undone, also stated. Redefining a session fn
replaces it (a redefinition that breaks an earlier statement
is rejected and the old definition stays); redeclaring a
variable is the compiler's error, assign with `=`. Direct
`return`/`exit_code` in a statement chunk is refused by name
— it would end every later replay; reaching exit_code
through a function is caught as a replay that ends before
the marker, reported with the replay's stderr tail and a
:clear hint, chunk not added. File imports absolutize
against the cwd and dedupe; pinned-package imports are
refused by name (the session compiles in a temp dir, away
from grass.lock). Diagnostics map back to chunk-relative
lines with the typed source line and caret; errors in
earlier session input name the generated line (:show prints
the session), and runtime messages name `session.grass`,
not the temp path.

Bounds: 64 KiB per line (discarded whole through its
newline, never truncated into a different program) and per
chunk (the rest of an over-cap chunk is discarded until its
bracket balance closes, not reinterpreted as new input),
256 KiB and 4096 chunks per session, 1 MiB of shown output
per stream per chunk, 60s compile and 60s run timeouts.
Ctrl-C during a chunk cancels that chunk (signal handler
exists only for the phase); at the prompt it exits. Known
limits beyond replay: a bare if-expression is treated as an
if statement and not echoed; eprint/assert echo their return
value like any bare expression; a chunk holding several fn
definitions is append-only (redefinition by name needs the
single-fn shape); `grass.policy` is not consulted (inert
since v2.0.0).

Tests: +6 Go (piped session echo/state/:show/:quit with no
prompt and no replayed output, usage rejection; failed
chunks — compile error with chunk-relative diagnostic,
redeclaration, refused return/exit_code — never poison the
session and exit 1; multi-line fn/if blocks, :help stating
the replay cost, unknown command, :clear forgetting,
:exit; classification/balance/marker-writer units incl.
strings/comments never triggering keywords or brackets and
marker straddling writes; line/chunk/session bounds,
incomplete EOF, timeout not committing; relative file
import, re-import no-op, fn redefinition replacing,
pinned-package import refused). Counts: 374 tests
(309 Rust + 65 Go), harness 618/618 VA + forced RSS,
leak-allowed 0. Phone v3.21.0 NOT VERIFIED: expect
banner v3.21.0, Rust 309, Go 65, harness 618/618 rss.

## 84. v3.22.0 — watch mode, poll + hash over the deps closure

Second item of the post-v3.20 queue (VSCode grammar, namespace
modules, doc generator remain, in that order). `grass watch
[--interval <ms>] <file.grass>` lives entirely in the Go CLI
(`cmd/grass/watch.go` plus the process-group helpers in
`watch_proc_linux.go` / `watch_proc_other.go`): no new
dependency, no grassc change beyond the version bump, no
filesystem-notification API — polling is the same code path on
Linux and Termux and needs no daemon. The watched set is the
entry plus its transitive imports from `grassc deps` (the
closure `grass lock` pins; loader cap 64 files) plus
`grass.policy` and `grass.lock` beside the entry, absent or
not. Every poll (default 500ms, `--interval` bounded
50..60000ms) sha256-hashes the set's contents: touch does not
rerun, a same-size same-mtime edit does. A change must stay
stable for a 300ms debounce before it reruns, so multi-step
editor writes produce one rerun; reverting inside the window
cancels. The loop is a state machine over an injected source,
processes, tick-carried time, and signals, so debounce/error/
delete-restore behaviour is unit-tested with a fake clock and
no sleeping.

Each attempt recompiles through the same grassc pipeline as
`grass run`, into a temp dir removed on exit; the attempt's
pre-compile snapshot is the new baseline, so an edit during
the compile reruns at the next poll instead of being absorbed.
Compile errors print diagnostics and watch keeps polling.
Deleting the entry or an import is a compile error and
restoring it reruns: while deps cannot list the closure, the
last known set is retained (bounded, reset past 256 paths)
and deps is retried at most once a second — the only grassc
spawn between attempts, and only while the program is broken
— so creating a missing import, or fixing a newly added one
that was never in the closure, is noticed without touching
the entry. `depsFilesDiag` is the diagnostics-returning form
of the existing deps call; `runGrasscContext` adds group-kill
cancellation for watch only, plain run/build/check keep their
exact previous process shape.

A still-running program is killed on change, before
recompiling: SIGTERM to its process group (exec() children
included on Linux/Android; the non-Linux fallback signals
only the program, stated in code), 2s grace, SIGKILL to the
group, bounded 5s final wait, after which an unkillable
program is abandoned to be reaped whenever it dies rather
than hanging watch. What runs therefore always matches the
last successful compile of the current source; a broken edit
leaves nothing running with the error shown. The program's
stdin is /dev/null (terminal belongs to watch; read_stdin
sees EOF), stdout/stderr pass through undecorated, watch
status goes to stderr (`--quiet` suppresses status, never
diagnostics), args() is empty matching `grass run`, and
`--interactive`/`--strict` are accepted inert with the usual
one-line note. Ctrl-C stops the program and exits 0,
including cancelling an in-flight deps/compile; SIGTERM
cleans up the same way and exits 143. Stated limits:
environment changes (CC, GRASS_GRASSC) are not watched; a
grass.lock in a parent directory is not itself watched
(pinned files are, via the closure); polling hashes the
whole set each interval (32 MiB per-file hash cap, the
loader's own source cap); continuous edits starve the
debounce until the source is stable for 300ms.

Tests: +6 Go (parse bounds/forms/usage; snapshot hash vs
touch/same-size edit/delete/restore/lock creation; fake-clock
loop debounce extension, revert cancel, old program stopped,
compile error continues, child exit does not rerun, Ctrl-C
exit 0; missing-at-start, create/delete/restore, SIGTERM
143; end-to-end real grassc import edit, compile error while
alive, fix, delete, restore, Ctrl-C 0, stdout clean;
process-group kill reaching a grandchild plus a sleeping
Grass program replaced on edit and stopped on Ctrl-C).
Counts: 380 tests (309 Rust + 71 Go), harness 618/618 VA +
forced RSS, leak-allowed 0. Phone v3.22.0 NOT VERIFIED:
expect banner v3.22.0, Rust 309, Go 71, harness 618/618 rss.

## 85. v3.23.0 — VS Code grammar/extension, declarative only

Third item of the post-v3.20 queue (namespace modules and
the doc generator remain, in that order). `editors/vscode/`
is a VS Code extension made only of contributions:
`package.json` registers the `grass` language for
`.grass` files, a TextMate grammar
(`syntaxes/grass.tmLanguage.json`, scope `source.grass`),
a language configuration (`#` line comments — Grass has
no block comments, and the gate refuses a declared one —
the three bracket pairs, auto-closing/surrounding pairs,
brace indentation rules, word pattern, region folding),
and snippets (main/fn/fnx/if/ife/while/for/let/mut/print/
import/map/assert). There is no `main`, no TypeScript, no
dependency and no activation event: nothing runs when the
extension is installed, and the manifest gate fails if
any of those fields appears, so the declarative-only
property cannot quietly rot. The extension version is
gated equal to the CLI version constant.

The grammar colours the same categories as the vim/nano
files — control, declaration, boolean, builtins — with
keyword groups that must equal the 81 lexer keywords
exactly, gated both ways by
`TestVSCodeGrammarCoversLexerKeywords` (the vim/nano
discipline; a stale keyword fails just like a missing
one), plus presence checks for the non-keyword scopes:
`#` comments, double-quoted strings where only the four
escapes the lexer accepts (`\"`, `\\`, `\n`, `\t`) are
valid and any other escape is marked illegal, integer and
float literals in the lexer's shapes (`1`, `1.5`, `1e3`,
`1.5e-3`; no hex, no underscores, no leading-dot float,
because the lexer has none), function definitions and
calls, operators (`:=`, `=>`, comparisons, `&&`/`||`,
arithmetic, `=`, map `:`; a bare `!` is not coloured
because the lexer rejects it), and block/array/parameter
punctuation. `TestVSCodeExtensionManifest` additionally
checks that all four JSON files parse, every contributed
path exists, the language/grammar/snippet contributions
name `grass`/`source.grass`/`.grass`, and snippet
prefixes are unique with non-empty bodies.

Stated limits: the extension is NOT published to the
Marketplace — install is local, by packaging a `.vsix`
with `vsce` or copying the folder to
`~/.vscode/extensions/zyel.grass-3.23.0` (steps in
`editors/vscode/README.md`). It does not wire up LSP-lite:
VS Code needs client code (`vscode-languageclient`) to
start a server, which this extension deliberately does
not ship; the stated route is a generic LSP client
extension pointed at `grass lsp`. A TextMate grammar
colours by pattern, not by parsing — map literals and
blocks share `{}` scopes and nothing type-checks. No
VS Code integration is claimed as tested beyond the
JSON/keyword/path/version gates in the Go suite; the
grammar was not run inside a real VS Code instance.

Tests: +2 Go (grammar keyword equality both ways plus
scope presence; manifest declarative-only/version-sync/
paths/language-configuration/snippets). Counts: 382
tests (309 Rust + 73 Go), harness 618/618 VA + forced
RSS, leak-allowed 0. Phone v3.23.0 NOT VERIFIED: expect
banner v3.23.0, Rust 309, Go 73, harness 618/618 rss.

## 86. v3.24.0 — Namespace modules

Fourth item of the post-v3.20 queue (the doc generator
remains). `import "lib.grass" as lib` binds a namespace
in the importing file only and its functions are called
as `lib.fn(...)`; the same form works for pinned
packages (`import "math" as m`, `import "math@1.0.0" as
m`), resolving through the same `grass.lock` pin with
the hash verified before use. Flat imports are
unchanged, and the two forms coexist — including for
the same file, and under two aliases: one canonical
file is one instance however it is reached (diamond
dedupe as before), so `deps`, `lock`, `verify` and the
watch closure list it once and aliased edges count
against the same depth/file/byte bounds, cycle-check
the same way, and re-verify a package pin on a diamond
exactly like flat edges.

Scope rules, stated once. The flat closure — the entry
file plus everything reached from it through flat
imports only — keeps the pre-v3.24 semantics exactly:
one namespace, duplicate function names are errors
naming both files, and a file in the closure can call
any function in the closure unqualified (transitive
flat imports and the entry file's own functions
included, as the flat merge always allowed). A file
reached only through an alias is private: its
functions enter no flat namespace, so the same
function name in two namespaced modules and the entry
file coexists; inside it, an unqualified call resolves
to its own functions or its direct flat imports', and
a qualified call to its own aliases — never to the
entry file or a sibling module. An alias exports only
the target file's own functions; what the target
flat-imported is not re-exported (the diagnostic names
the file it came from). A file reached both flat and
aliased is one instance, and because it sits in the
flat closure its own body keeps flat-closure
resolution — stated, not hidden.

Implementation: the lexer gains a `.` token (the only
use is the qualified-call separator; there is no member
access on values, maps keep `m["k"]`) and `as` is
contextual — an ordinary identifier recognised only
after an import string — so existing programs using
`as` as a name keep working, the keyword count stays
81, and no editor/LSP keyword list moves (the VS Code
grammar gains a dot-accessor pattern and an `importas`
snippet; LSP hover/completion offer the alias as a
declared module symbol; the REPL accepts aliased file
imports, keyed path+alias so flat and aliased forms of
one file are distinct session imports). The loader
loads the file graph once, builds each file's scope,
and rewrites bodies to resolved names before
typechecking: module functions mangle to
`grass.mod.<file-index>.<name>`, a shape no user
identifier can spell (identifiers contain no `.`), so
mangling cannot collide with a user function or the
compiler's own `grass.*` helpers; entry functions keep
their source names. Diagnostics never show the
mangling: function definitions carry their display
name and qualified calls their `lib.fn` label. An
unqualified call that resolves nowhere in the file's
scope fails in the loader — defined behind an alias,
defined in a file this file does not flat-import, or
defined nowhere, each with the fix named — because
left alone the typechecker's global signature table
would bind it across the namespace boundary (caught
by a probe before shipping; regression-tested). The
wasm subset gate treats a qualified call exactly like
a call, on the resolved program and on a raw AST.
`diagnose` (the LSP path) resolves aliases over an
unsaved buffer like any other import.

Stated limits: an alias is not a value (`lib` alone,
`lib.fn` without `()`, `lib = ...`, `lib(...)` and a
qualified call as a statement are clean diagnostics);
unknown alias, unknown member (listing what the
module defines, capped), and alias collisions with a
local function, a flat-imported function, a variable
or a parameter — anywhere in the file, since Grass
variables are function-scoped — name the rename.
There are no nested modules (`a.b.c(...)` is refused;
import the inner module under its own alias), no
re-export, and no visibility control beyond the
flat/namespaced choice itself. Example:
`examples/modules-namespaced/`.

Tests: +11 Rust (coexistence/internal calls/flat+alias
same instance/deps-once; private deps per import form
+ not-re-exported + no-leak-to-entry; package alias
through the pin + tamper; unknown alias/member/flat
hint/variable member/qualified arity with no mangling
leaked; six alias collisions; alias-not-a-value
shapes + `as` as an identifier; aliased cycle/depth;
diagnose buffer + wasm gate; lexer dot/contextual
`as`; parser shapes; wasm raw-AST gate) and +2 Go
(REPL namespaced import end-to-end + classification;
LSP alias symbol). Counts: 395 tests (320 Rust + 75
Go), harness 618/618 VA + forced RSS, leak-allowed 0.
Phone v3.24.0 NOT VERIFIED: expect banner v3.24.0,
Rust 320, Go 75, harness 618/618 rss.

## 87. v3.25.0 — Doc generator

Last item of the post-v3.18 queue (registry §81, wasm
§82, REPL §83, watch §84, VSCode §85, namespace
modules §86, doc here). `grass doc <file.grass>
[-o out.md]` renders Markdown API documentation for
the entry file plus its transitive imports. The file
list comes from `grassc deps`, the compiler's own
loader, so the documented set is exactly the set that
would compile and syntax/import errors surface as
ordinary diagnostics before anything is written.
Nothing is compiled to a binary and nothing runs.

Extraction is lexical, stated plainly: imports (flat
and `as alias`, pinned packages included via the
closure), function signatures as written (untyped —
Grass has no annotations to print), `main` marked as
the entry point, a file header from a leading `#`
block, and the contiguous `#` comment block directly
above a function as its documentation. Grass has no
doc-comment syntax; that block is the convention, and
a blank line detaches it. Comment text is
Markdown-escaped so it renders as text, never markup.
Output order is deps order (entry first, diamond once)
and source order within a file, so output is
deterministic. Sources are read through the bounded
regular-file reader (32 MiB cap, matching the loader).
`-o` writes through the same atomic writer as
fmt/lock: symlink leaves refused, non-regular targets
refused, existing mode preserved, failed writes leave
the original byte-identical.

Tests: +3 Go (stdout end to end over an aliased
import — entry first, alias named, doc comments
attached, markdown in comments escaped, main marked;
`-o` byte-equal to stdout, mode preserved, symlink
refused; usage/missing/syntax errors clean with no
partial doc, detached comment not attached). Counts:
398 tests (320 Rust + 78 Go), harness 618/618 VA +
forced RSS, leak-allowed 0. Phone v3.25.0 NOT
VERIFIED: expect banner v3.25.0, Rust 320, Go 78,
harness 618/618 rss.

## 88. v3.25.1 — Audit fixes (4 MEDIUM + LOW)

Fixes by mechanism class, each regression-tested; the
new tests were run red against the v3.25.0 base first.

MEDIUM 1, exec children escaped watch/REPL kills: the
exec runtime put its child in its own process group, so
the group kill watch claimed ("children it spawned with
exec() included") never reached it and it orphaned to
init; the REPL's CommandContext default kill reached
only the direct child. Now the exec child stays in the
Grass program's process group and, on Linux/Android,
gets PR_SET_PDEATHSIG so even a targeted kill of the
program takes it down. The exec timeout/cap kill is a
/proc parent-scan tree kill (descendants first), never
kill(-pid) — that group is the program's own. Every
context-bound spawn in the CLI (watch compile/deps,
REPL compile+run, grass test, LSP diagnose) goes
through one setProcessGroupKill helper. Stated limits
unchanged in kind: a grandchild that setsid/setpgid
away escapes a group kill, one that double-forks to
init escapes the timeout scan too.

MEDIUM 2, watch missed an import-symlink repoint:
deps reported canonical paths only, so the old target
stayed watched, unchanged, and the stale program kept
running. deps now also reports "watch": the unresolved
spelling of the entry and every import edge (additive
JSON key; lock/verify/doc keep the canonical list).
Watch snapshots those spellings, and each path's state
is resolved identity plus content hash, so a repoint
is a change even to identical bytes (a symlinked
directory repoint can change nested imports that way).

MEDIUM 3, doc overwrote its source: `grass doc
main.grass -o main.grass` exited 0 and replaced the
source with Markdown. The output must not be a source
in the documented closure (entry, any import, or a
hardlink to one, SameFile). Same class at the compiler
boundary: grassc refuses an output that is a source in
its own input closure (canonical or device+inode),
both targets, before anything is written — so `grass
build main.grass -o main.grass` refuses too.

MEDIUM 4, doc test umask: TestDocOutputFile created
its fixture with WriteFile 0640 and never chmodded, so
umask 077 (Termux) made it 0600 and the suite failed
on the phone with "mode -rw------- want 0640" while
the product preserved the mode correctly. The fixture
now chmods to the mode under test. No other fixture
asserts a WriteFile mode (checked).

LOWs: doc paths/import strings render in code spans
whose fence outgrows any backtick run inside them, and
comment lines cannot become headings, lists, fences or
rules (line-start markup escaped); a fn signature split
across lines is documented whole instead of omitted;
the VSCode manifest gate is an allowlist (top-level and
contributes), so "browser"/"scripts"/commands and any
future entrypoint fail until deliberately listed, and
duplicate JSON keys in the extension files are refused;
duplicate JSON keys are refused at every trust
boundary the CLI reads — grass.lock, registry index,
test cache, LSP messages — matching grassc's strict
lock reader instead of Go's silent last-wins (Grass
programs' json_parse keeps its documented last-wins
language semantics); a REPL line of exactly 65536
bytes is inside both stated bounds and is submitted
(chunk accounting counted a trailing newline and
discarded it).

Tests: +1 Rust (deps watch spelling names the symlink
while files names the target; compile onto entry/
import/symlink/hardlink refused, source intact) and
+6 Go (watch symlink repoint incl. identical-bytes
state; watch kill reaches a blocked exec child; REPL
timeout kills its exec child; doc/build overwrite
refusal; doc injection + multiline signature;
duplicate JSON keys across lock/registry/cache/LSP),
plus boundary/gate assertions inside existing tests
(REPL exact-cap line, VSCode allowlist, doc fixture
chmod). Counts: 405 tests (321 Rust + 84 Go), harness
618/618 VA + forced RSS, leak-allowed 0. Phone
v3.25.1 NOT VERIFIED: expect banner v3.25.1, Rust 321,
Go 84, harness 618/618 rss.

## 89. v3.25.2 — Audit fixes (1 MEDIUM + LOW)

Base v3.25.1 (PASS WITH WARNINGS, phone NOT
VERIFIED). Three of four MEDIUMs closed; the
exec-orphan fix was incomplete for watch, plus three
LOW siblings. All fixed by mechanism class, with
regression tests red at base first.

MEDIUM, watch exec orphan depth-2: Stop sent SIGTERM
to the process group and waited on the leader's exit
channel. A depth-2 grandchild trapping SIGTERM
outlived leader and exec child, the wait returned
inside the grace, the group SIGKILL was never sent,
and the grandchild was orphaned to init — on rerun
and on watch SIGTERM alike. The kill now escalates
against the group itself: SIGTERM, bounded grace,
SIGKILL, each stage waiting bounded for the group to
be empty (signal-0 probe on the negative pid), never
merely for the leader to exit. An already-empty
group is never signalled. Same class, same helper:
a program that exits on its own leaving a trapping
grandchild in the group has the remainder reaped by
the loop instead of orphaned, and every managed
command that takes its own group (test runner, REPL
compile/run, LSP diagnose, cancellable grassc/deps)
reaps its group remainder after the leader exits.
The non-cancellable grassc form keeps its previous
shape and is never group-terminated (its pid sits in
our own group). Stated limits unchanged: a child
that setsid/setpgid itself away escapes a group
kill, an unkillable member is abandoned after the
bounded final wait, and the probe-to-signal pgid
reuse race is the usual one.

LOWs: the doc H1 title is the entry base name, and a
newline is legal in a filename — it broke out into a
second heading; escapeDocText now collapses
newlines like the code-span renderer already did. A
# comment inside a multiline parameter list dropped
every parameter after it (the strip ran to the end
of the accumulated text, not the comment's line);
comments are now stripped per line while
accumulating, so a ')' or ',' inside the comment
neither ends nor splits the list. Duplicate JSON
keys differing only by case ("Version" vs
"version") passed the duplicate scan while Go's
struct decoder read them as one field, last-wins;
the scan now folds keys (case, plus Go's long-s and
Kelvin equivalences) at every trust boundary it
already guarded — lock, registry, cache, LSP — and
in the contract preview scan. Stated cost: map keys
differing only by case are refused too; for the
test cache that fails safe to a rerun.

Tests: +1 Go (TERM-trapping depth-2 grandchild dies
on watch rerun and after natural program exit),
plus assertions inside existing tests (doc title
newline, multiline param comments incl. ')'/',' in
the comment, case-variant duplicates across
lock/contract/scan). Counts: 406 tests (321 Rust +
85 Go), harness 618/618 VA + forced RSS,
leak-allowed 0. Phone v3.25.2 NOT VERIFIED: expect
banner v3.25.2, Rust 321, Go 85, harness 618/618
rss.

## 90. v3.26.0 — C runtime object cache

The embedded C runtimes (json/http/sys/float/clone) no
longer recompile on every build. `emit_object` now
returns the runtimes a program needs and `link` compiles
each through `compiler/src/runtime_cache.rs`, reusing a
cached object only when everything that decides it is
provably unchanged. The final link always runs; programs
using no runtime never touch the cache or probe `cc`.

Key: SHA-256 over length-prefixed fields — cache format,
grassc version, runtime name and exact embedded source,
host OS/arch, the logical compile argv (`cc -c <name>.c
-o <object> -MD -MF <depfile>`, no optimisation/std flag,
the same defaults the old compile-and-link used),
compiler identity, and driver environment. Compiler
identity is `CC` exactly as set (absent is not
present-empty), the resolved and canonical paths, a hash
of the resolved file's contents, bounded `--version` /
`-dumpmachine` / `-print-search-dirs` probe output, and
the `cc1`/`as` subtools' contents when
`-print-prog-name` names a hashable file; probed once
per link, shared by every runtime in it. The driver
environment is the same exact-name list and
machinery-owned prefixes the Go test cache hashes
(v3.18.1/v3.18.2), present-empty distinct from absent,
plus the working directory when a path-bearing variable
is relative. Headers are proven by manifest instead of
key: the compile's `-MD` depfile lists every file read,
and the manifest beside the object records each
dependency's byte count and SHA-256 (the runtime source
excluded; it is in the key), re-hashed on every hit
along with the object's own hash, byte count, and ELF
relocatable shape. Any corruption, truncation,
mismatch, or missing file is a miss and a fresh compile
— never a wrong link. The verified bytes are copied
beside the program object before linking, so eviction
or a racing writer cannot swap the object between check
and link. The source compiles from a unique subdir
under its fixed logical name, so the object's FILE
symbol reads `json_runtime.c`, never a per-build temp
name.

Writes are atomic: unique `create_new` temp in the
cache directory, fsync, rename, fsync the directory,
object before manifest — a crash or racing writer can
only leave a pair whose hashes disagree (a miss). No
cross-process compile lock: two cold compiles may both
do the work and both store; correctness does not need
the lock. Bounded: 64 entries / 128 MiB enforced by an
oldest-first sweep after each store (a hit refreshes
the manifest mtime), objects over 32 MiB / manifests
over 1 MiB / over 512 deps / a dep over 64 MiB are not
cached, and foreign files are never deleted (the bound
covers entry-pattern files). Location:
`$GRASS_RUNTIME_CACHE_DIR` (empty disables), else
`$XDG_CACHE_HOME/grass/runtime-objects-v1` (relative
XDG ignored), else `~/.cache/grass/runtime-objects-v1`;
the leaf is made 0700 and a symlinked leaf (or one that
cannot be made private) is refused.
`GRASS_RUNTIME_CACHE=0|off|no|false` disables, as does
a set `DEPENDENCIES_OUTPUT`/`SUNPRO_DEPENDENCIES` —
the explicit `-MF` would otherwise silently override
gcc's depfile steering, including its failure on an
unwritable path (the existing Go test caught exactly
this; with either variable set the runtime compiles
plain, as v3.25.2 behaved). Every cache failure —
unwritable directory, unresolvable compiler, failed
probe, failed store — degrades to compiling fresh; a
`cc` without `-MD` support retries plain and stays
uncached; a real compile failure reports the compiler's
own output and stores nothing.

Honest limits, stated in the module header and README:
the cache directory is trusted like `$HOME` (a writer
who can already write it can plant a consistent
object+manifest pair; the manifest hash is integrity,
not a MAC); a compiler wrapper dispatching on state
outside the hashed environment and probe output can
defeat the key; subtools other than `cc1`/`as` and
files the depfile does not list (specs/config) are
covered only as far as identity/search-dirs/env capture
them; non-ELF objects and non-Unix hosts are not
cached. The identity hash reads the whole `cc` file
each build — cheap for gcc, a real cost for a large
clang binary, still far below a runtime C compile.

Measured on the VM, `examples/json.grass` (json+float
runtimes): cold cache 0.99s, warm 0.37s, same output.
Tests: +8 Rust (SHA-256 known answers/streaming/field
boundaries; key sensitivity to source/compiler/env/
name; depfile + manifest roundtrip and corruption;
second build hits via a counting cc wrapper, corrupt
object/manifest and manifest-less object recompile;
header change and compiler-file change recompile;
disabled and symlinked cache compile fresh; eviction
bounds entries and spares foreign files; compile
failure reported and never cached, missing cc named),
plus the existing Go DEPENDENCIES_OUTPUT test pinning
the depfile-env disable. The hand-rolled SHA-256 moved
to runtime_cache.rs (incremental) and main.rs's
package-pin check shares it. Counts: 414 tests (329
Rust + 85 Go), harness 618/618 VA + forced RSS,
leak-allowed 0. Lints: cargo fmt/clippy -D warnings
(all targets), go vet/gofmt, gcc -Wall -Wextra -Werror
on all five runtimes. Note: the first gate run failed
one Rust test on a 96%-full /tmp tmpfs (ld could not
write a 17 MiB test binary; the same compile outside
/tmp succeeded) — rerun with TMPDIR under the workspace
was green; not a product failure. Phone v3.26.0 NOT
VERIFIED: expect banner v3.26.0, Rust 329, Go 85,
harness 618/618 rss.

## 91. Security CI — CodeQL + cargo audit (no version bump)

CI/docs only; version stays 3.26.0 and no shipped code
changed. New `.github/workflows/security.yml`, separate
from ci.yml so the test gate is untouched, running on
push to main, pull requests, and weekly (Mondays 03:17
UTC) — the schedule is the point: a newly published
advisory or query must fail against unchanged code, not
only on the next push. Every action is SHA-pinned with
a version comment, as in ci.yml; the CodeQL pin
(v4.39.7) and the install-action pin (v2) were resolved
from the GitHub API at writing time, not copied from a
blog. Top-level permissions are contents: read; the
only write in the repo is the CodeQL job's
security-events: write, needed to upload SARIF.

cargo audit job: pinned Rust 1.100.1 (same step as
ci.yml, no components — nothing compiles) plus
prebuilt cargo-audit 0.23.0 via taiki-e/install-action,
then `cargo audit --file compiler/Cargo.lock --deny
warnings`. --deny warnings makes unmaintained/unsound/
notice advisories fail too, not only vulnerabilities;
ignoring one later requires an explicit reviewed
`.cargo/audit.toml` entry with a reason (none exists).
The Go CLI gets no audit step: go.mod declares zero
dependencies, so there is no lockfile to audit; CodeQL
covers the Go source. Run locally before committing
(cargo-audit 0.23.0 built into the workspace, RustSec
DB 1,695 advisories): 49 locked crate dependencies, 0
vulnerabilities, 0 warnings, exit 0 with and without
--deny warnings, JSON count confirmed. Honest caveat:
the local run warned it could not update the crates.io
index (`registry: No such file or directory`), so the
yanked-crate check may not have run locally; the
advisory scan itself completed. CI installs the
toolchain first, but if the same warning appears there
it should be read the same way — advisory verdict
valid, yanked verdict absent — not as a clean bill on
both.

CodeQL job: matrix over rust, c-cpp, and actions in
build-mode none (source extraction; the c-cpp target
is the five embedded runtimes in
compiler/src/*_runtime.c, there is no C build system)
and go in build-mode manual (`go build ./...` + `go
vet ./...` in cmd/grass, because the module is not at
the repo root and Go has no none mode; vet also
type-checks the _test.go files so they are extracted).
fail-fast is off so one language's extraction failure
cannot hide the other verdicts.
`.github/codeql/codeql-config.yml` keeps the default
query suite — widening to security-and-quality would
bury the first real alert under style findings in a
codebase already gating clippy/go vet/gofmt/gcc
-Werror; revisit after a triaged baseline — and
paths-ignores compiler/target for none-mode reuse
outside a fresh checkout. Alerts land in the Security
tab and do not fail the job; a red X means extraction
or upload failed, i.e. no verdict, never "clean" and
never "vulnerabilities found". README gained the
Security badge with that distinction stated. If the
repo's code-scanning default setup is enabled in
Settings, it must be turned off for this advanced
setup to be the one that runs; that setting cannot be
seen or changed from here.

Not verified: the workflow has never run on GitHub.
YAML parses locally and every pin was resolved
against the API, but the first push is the real test —
in particular whether c-cpp none-mode extraction is
happy with standalone runtime files and whether the
Go manual build extracts as expected. Counts
unchanged: 414 tests (329 Rust + 85 Go), harness
618/618 VA + forced RSS, leak-allowed 0. Lints: cargo
fmt/clippy -D warnings (all targets), go vet/gofmt,
gcc -Wall -Wextra -Werror on all five runtimes.

## 92. v3.27.0 — Visibility modules

`pub fn` exports a function from its file. The rule is
opt-in per file, chosen so no existing module changes
meaning: a file with any `pub fn` exports only those;
a file with no `pub` at all is legacy and exports
everything, exactly as before. `pub` is contextual,
like `as` in v3.24 — recognised only before a top-level
`fn`, an ordinary identifier everywhere else (`fn pub()`
and a variable named `pub` still work), so the keyword
count stays 81 and no editor/LSP keyword list moves.
`pub fn main` is rejected: main is the entry point, not
an export. A stray `pub` not followed by `fn` names the
fix at parse time.

Enforcement is the loader's, across both import forms.
Only exported functions enter the flat namespace or an
alias's member set. A private function is callable
inside its own file, never collides with another file's
functions (private `helper` in a library and `helper`
in the entry file coexist, flat or aliased), and
shadows a same-named exported flat import inside its
own file only — other files still see the exported
one. Exported-vs-exported duplicates keep the exact
pre-v3.27 error. The entry file follows the same rule:
a flat-imported module can call the entry's `pub`
functions, not its private ones. Diagnostics say
"private" with the fix (`mark it 'pub fn helper' in
<file>`) for qualified, flat, and alias-shadowed calls,
and the unknown-member listing names exported members
only, never private ones. Packages follow the same
rule through the same loader; `deps`/`lock`/`watch`
closures, bounds, cycle detection, diagnose (LSP), and
the wasm subset gate are unchanged, because visibility
only decides which names a file's scope contains.

Surfaces that read source lexically learned the form:
`grass doc` lists only the exported surface of a `pub`
file (main always shows; legacy files document
everything) and renders `pub fn` signatures; the REPL
classifies a `pub fn` chunk as a function definition;
LSP symbol detail shows `pub fn`. The formatter needed
no change (brace depth only). Example:
`examples/modules-namespaced/` — `math.grass` now uses
`pub` with a private `twice`, `text.grass` stays
legacy, output unchanged.

Rejected: making non-`pub` private unconditionally
(breaks every existing module for a purity nobody
asked for), `pub` as a real keyword (breaks `fn pub()`
and moves every keyword list), visibility on imports
or re-export syntax (no demand; flat imports already
state their form), and private-by-default with an
`export *` escape (same breakage, more syntax).

Counts: 418 tests (332 Rust + 86 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.27.0 NOT
VERIFIED: expect banner v3.27.0, Rust 332, Go 86,
harness 618/618 rss.

## 93. v3.27.1 — Phone RED fixes (HTTP leak gate + hardlink)

Phone v3.27.0 was RED scoped: Rust 330/332, Go and
harness not reached. Two failures, both phone-only,
neither a product regression:

1. `http_repeated_fetch_does_not_leak`: empty stdout,
   exit 1. The program fataled because one of 1000
   rapid loopback TLS fetches returned a transport
   error object and `json_as_int` on it is a clean
   fatal — a transient connection failure under load,
   not the leak the gate measures. Two fixture flaws
   made it fatal and undiagnosable: the test server
   exited on any `accept()` error (EINTR/ECONNABORTED
   under load kills every remaining fetch), and the
   RSS-capped runner discarded the child's stderr, so
   the screenshot carried no fatal message. Fixes, no
   weakening: the server retries transient accept
   errors (bounded at 64 consecutive, a failed accept
   consumes no count, a dead listener still exits);
   the program retries a transport error object at
   most 20 times per fetch with `sleep_ms(50)`, so
   exactly 1000 successful 64 KiB bodies are still
   fetched and dropped by reassignment and a
   persistent failure still fatals; the server count
   carries retry headroom and is killed once the
   program exits; the RSS runner captures stderr to a
   file and surfaces its tail on nonzero exit. The
   RSS allowance and leak signal are unchanged.

2. `v3251_watch_list_unresolved_and_output_refuses_source`:
   `hard_link` panicked with PermissionDenied.
   Android/Termux app storage denies `link()` (SELinux
   EPERM), so a hardlink alias cannot be created there
   at all. The hardlink sub-case is now OUT-OF-CLAIM
   (loud line, not a skip — the skip gate still fails
   the suite) only when link creation itself is denied
   (PermissionDenied/Unsupported/CrossesDevices; any
   other error still panics), in both the Rust test
   and the Go `TestDocRefusesToOverwriteSource`, which
   had the same latent phone failure behind the Rust
   stage. Entry/import/symlink refusals still assert
   everywhere, and the same-inode refusal check itself
   is platform-independent and unchanged. A classifier
   test pins the error kinds, including raw EPERM.

Rejected: raising the RSS allowance or shrinking the
fetch count (weakens the leak gate to hide a transport
flake), marking either test ignored/skipped on
Android (the skip gate exists to forbid exactly that),
and retrying the whole test (a rerun-until-green gate
proves nothing).

Counts: 419 tests (333 Rust + 86 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.27.1 NOT
VERIFIED: expect banner v3.27.1, Rust 333, Go 86,
harness 618/618 rss, with OUT-OF-CLAIM lines for the
hardlink sub-cases.

## 94. v3.27.2 — Audit MEDIUM fixes (flat-import pub + Go OUT-OF-CLAIM)

Audit XU-20261228-001 (PASS WITH WARNINGS, phone
GREEN scoped v3.27.1) confirmed two MEDIUMs:

1. `C-VIS-FLAT-IMPORT-PUB`: `import "lib.grass"`
   directly followed by `pub fn` was rejected rc1 by
   parse_import's trailing-identifier check, with a
   misleading alias suggestion, in entry and module
   files alike. `pub` after an import now starts the
   next top-level item; a stray `pub` not followed by
   `fn` keeps the pub diagnostic that names the fix,
   and the trailing-identifier error now lists
   `'pub fn'` among the legal continuations.
   Regression test covers entry + module forms and
   the stray-pub diagnostic.
2. `C-GO-OOC-INVISIBLE`: the Go hardlink
   OUT-OF-CLAIM line (t.Logf, file:line prefixed in
   the captured -v stream) was dropped by test.sh's
   quiet filter, so a sub-case that could not be
   asserted on the phone read as a plain green. The
   quiet Go stage now surfaces OUT-OF-CLAIM lines
   (prefix stripped), same rule as the Rust stage
   since v2.2.2. The quiet-gate stub test feeds a
   Go-style prefixed line and asserts it shows.

LOWs: README stale test counts corrected to exact
(420 = 334 Rust + 86 Go, both places); TERMUX/README/
ROADMAP phone wording records v3.27.1 GREEN scoped
instead of NOT VERIFIED; the security workflow header
no longer claims CodeQL findings fail the run —
cargo audit fails on a new advisory, CodeQL is
advisory-only with alerts in the Security tab (the
README already said this; the header now agrees).
Note the workflow file changed, so pushing it needs
the PAT route, not the App token.

Counts: 420 tests (334 Rust + 86 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.27.2 NOT
VERIFIED: expect banner v3.27.2, Rust 334, Go 86,
harness 618/618 rss.

## 95. Positioning — fast for AI agents (secondary, honest)

Docs-only, no version bump (stays v3.27.2). The README
now states the secondary positioning explicitly: Grass
is fast for AI agents in the sense of a short, checkable
draft-to-verdict loop — no type annotations to invent,
diagnostics naming file/line/column and the fix, error
values instead of exits, `grass test` skipping unchanged
passes by content hash (v3.15, §74), cached C runtime
objects (v3.26, §90), and read-only `grassc diagnose`
behind LSP-lite (v3.17, §77). It is deliberately not a
speed crown: no claim to be the fastest language for
agents, no comparative benchmark against other
agent-first languages, and the trust rule (compiler
trustworthy before an agent runs what it generates)
stays primary. The Blood comparison that prompted this
(2026-12-26) already shipped its concrete mechanism as
cached tests; this section records the positioning
sentence that mechanism earned, nothing more.

Counts: 420 tests (334 Rust + 86 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.27.2 NOT
VERIFIED: expect banner v3.27.2, Rust 334, Go 86,
harness 618/618 rss.

## 96. v3.28.0 — VSCode LSP client wiring

The VS Code extension stops being declarative-only.
`editors/vscode/extension.js` is a dependency-free
plain-CommonJS LSP client (hand-rolled Content-Length
JSON-RPC, no vscode-languageclient npm tree, no
TypeScript, no build step) that activates on
`onLanguage:grass`, starts `grass lsp`, and forwards
exactly the server's advertised surface: full-sync
didOpen/didChange/didClose, publishDiagnostics into a
diagnostic collection, hover, completion. Settings
`grass.lsp.enabled` (default true),
`grass.lsp.command` (default "grass") and
`grass.lsp.args` (default ["lsp"]); a
`grass.restartLsp` command and config changes restart
the server. Trust boundary: because the command comes
from settings, the client only spawns it when
`vscode.workspace.isTrusted`, package.json declares
`grass.lsp.command`/`grass.lsp.args` as
restrictedConfigurations under a limited
untrustedWorkspaces capability, and the child is
spawned with `shell: false`. Framing is bounded
(8 KiB header, 16 MiB message), requests time out at
30 s, a crashed server is reported once and never
auto-restarted in a loop, and shutdown is best-effort
bounded so deactivation cannot hang. Server
notifications beyond publishDiagnostics are ignored,
never acted on. Not published to the Marketplace;
install stays local (.vsix or copy), as before.

Gates: new Go test `TestVSCodeLspClientWiring` pins
main/activation/trust/commands/configuration and the
client's method surface; `TestVSCodeExtensionManifest`
allowlist updated deliberately (main, activationEvents,
capabilities, commands, configuration — dependencies
still refused). The framing helpers were exercised
under node (split chunk + coalesced messages +
oversize refusal) and `node --check` passes; live
VS Code behaviour is NOT claimed as tested — no editor
was launched.

Counts: 421 tests (334 Rust + 87 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.28.0 NOT
VERIFIED: expect banner v3.28.0, Rust 334, Go 87,
harness 618/618 rss.

## 97. v3.29.0 — WASM full parity

The wasm32 target stops being a core subset: every Grass
construct and builtin compiles and runs with native
semantics given a conforming host. Arrays/maps (literal,
index, index-assign, functional push, has/del in place,
insertion-order live for-walk, one-level print), nested
containers, clone deep copy preserving sharing through a
memo, JSON whole (parse/stringify/kind/get/at/len/has/
as_*/is_null, constructors, functional set/push/del,
is_error/error_message/with_context/expect_ok; depth cap
128, int vs float kinds distinct, duplicate keys
last-wins at first position, \u + surrogate pairs,
\u0000 rejected, malformed/beyond-i64/wrong-kind clean
fatals with byte position or op name), string/sys
builtins (trim/substring/replace/split/join/path_join/
to_int/float_to_string/format_ms with native caps and
fatals), and the host-dependent builtins (args/env/file
I/O/read_stdin/now_ms/sleep_ms/exec/HTTP) through the
expanded env contract. The shared typechecker runs
first, so wasm accepts nothing native rejects (unpinned
or nested-container print stays a type error); the AST
gate (`check_program`, was `check_subset`) now rejects
only a function over 500 parameters, named with line and
column, and the HIR scan backstop stays total.

Design: values are `(word, tag)` pairs mirroring the
native shape tag (-1 scalar/string, 0/2 array, 1/3 map,
>= 4 JSON), through parameters, returns, elements and
map values, so polymorphic dispatch reads the tag, never
the word — `clone(1048576)` returns the int, not a
misread container. The runtime is freestanding C
(`compiler/src/wasm_runtime.c`, ~2.6k lines) compiled
once offline to `compiler/src/wasm_runtime.wasm`
(85,151 bytes, sha256
5fc7d530cf940565df9249b23cb2fd97085958961256cc02fb5be393416a1623
with the VM's clang 23.1.8; regeneration is
`scripts/build-wasm-runtime.sh` and reproduced the
embedded bytes exactly). At program-build time the
encoder (`compiler/src/wasm.rs`) parses the blob,
tree-shakes it from the entry points the program uses
through the call graph, remaps function/type/global
indices, and merges it with the user functions — so
building a `.wasm` on the phone needs no clang/cc/new
dependency, imports stay only-what-used in a fixed
order, and output is deterministic (pinned by test).
A core-only program keeps the small layout (literals at
1024, one page, no runtime); a runtime program puts the
1 MiB shadow stack first, then runtime data, literals,
and the bump heap, with an exported `main` wrapper that
initialises the heap. The blob is auditable through its
source + regeneration script; the encoder rejects any
runtime shape it does not understand (tables,
call_indirect, passive data, unknown imports) with an
internal diagnostic instead of guessing.

Host contract: exports `memory` + `main`, plus
`grass_alloc` only when a host import that allocates is
present. Imports only what is used: the v3.20 set plus
`fatal(ptr, len)` (clean fatal, must not return),
`format_float`/`parse_float` (native float text
conversion), and `host_call(op, request_json) ->
length-prefixed response_json` parsed by the module's
own JSON parser with the native ok/error/status shapes.
Native pre-host validation (empty paths, caps, exec
argv bounds, HTTP URL/header rules) runs in the module,
so error values match even with a minimal host; a
malformed host response is a clean fatal naming the
contract violation. `examples/wasm-host.mjs` implements
the whole contract for real: fs with native caps and
atomic-ish write (temp + fsync + rename, permission
preservation, symlink rules), exec argv-only via
spawnSync with timeout/caps/UTF-8 checks, HTTPS via
curl with manual redirects (downgrade refused, auth
stripped cross-origin, method rules, 30 s/4 MiB/64 KiB
bounds), args from argv after the wasm path, env,
stdin, clock, synchronous sleep. Its stated limits are
in the file header: Node-decoded argv/env and list_dir
names (invalid UTF-8 becomes U+FFFD where native reads
"" or errors), exec timeout kills the direct child only
(native kills the tree), curl error texts mapped where
they correspond (unmapped reports the curl exit), the
header cap enforced after receipt, errno texts from a
table (unmapped reports the code name).

Bounds, stated: bump allocator never frees (instance
lifetime); shadow stack 1 MiB; clone nesting cap 8192
with the native message past it; user recursion is the
host stack (overflow traps, not the native clean
message); div/rem by zero traps as native, `i64::MIN /
-1` traps where ARM64 wraps; fixed hash seed
(deterministic output; crafted keys can degrade lookups
toward quadratic, correctness/order unaffected);
>500 parameters or >50000 locals is a named compile
error; WebAssembly 2.0 host required. No parity gap is
known beyond these bounds and the Node-host limits
above; JSON parse keeps native's exact caps (the 16 MiB
string/key cap binds construction, as native).

Tests: wasm.rs grows from 4 to 7 tests — gate accepts
the full surface (501-parameter rejection, unpinned
print still a type error), core execution output
byte-identical to v3.28, containers (live map walk
a/c/d, clone sharing), JSON (round-trip, constructors,
error ergonomics, fatal messages), strings + host ops
in a temp dir (args/env/files/list/mkdir/remove/exec/
non-https HTTP error shape/stdin), clone dispatch never
confusing scalars, imports-only-what-used incl.
tree-shaking (`print([1, 2])` imports exactly
print_string + fatal, no grass_alloc) and determinism.
Node absence (phone) keeps the stated structural
fallback. The v3.24 namespace test now expects the
array-in-namespaced-module program to compile.
`examples/wasm.grass` exercises the new surface and was
run under the Node host (610 / grass-wasm / 3.75 / true
/ [3, 1, 2, 4] / ana=10 / budi=7 / JSON / clone / split
/ args).

Gates: cargo fmt --check, clippy --all-targets
-D warnings, go vet + gofmt, gcc -Wall -Wextra -Werror
-fsyntax-only over every `compiler/src/*_runtime.c`
(the wasm runtime guards its wasm-only attributes/
builtins for the native syntax check), git diff
--check, node --check on the host, ./scripts/test.sh
green, forced-RSS harness 618/618.

Counts: 424 tests (337 Rust + 87 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.29.0 NOT
VERIFIED: expect banner v3.29.0, Rust 337, Go 87,
harness 618/618 rss.

## 98. Runtime blob as text — no binary tracked files

The v3.29.0 snapshot push failed: the push path is UTF-8
text only and `compiler/src/wasm_runtime.wasm` (85,151
bytes) is binary. Fix, no version bump (still v3.29.0):
the compiled runtime is stored as base64 text in
`compiler/src/wasm_runtime_blob.rs` (a generated `.rs`
const, fixed 76-column lines, header pins the decoded
length and sha256
5fc7d530cf940565df9249b23cb2fd97085958961256cc02fb5be393416a1623),
`compiler/src/wasm.rs` decodes it back to the exact bytes
in a const fn at Rust compile time (wrong length or
alphabet fails the compiler build, never a program
build), and the binary file is deleted.
`scripts/build-wasm-runtime.sh` now compiles to a temp
module and encodes deterministically via python3;
rerunning it reproduced the embedded bytes exactly
before the binary was removed. Every tracked file in
the repo is UTF-8 text again (188 files checked).

Determinism verified end to end: `examples/wasm.grass`
compiled with `--target wasm32` before and after the
change is byte-identical (30,087 bytes, sha256
c664b267923c352c17527cf08162581d3976ed0c49def6be51483a337e6848a9).
The existing wasm test now also pins the decoded blob
length and wasm magic. No semantics, counts, or phone
expectation change: 424 tests (337 Rust + 87 Go),
harness 618/618 VA + forced RSS, leak-allowed 0. Phone
v3.29.0 NOT VERIFIED: expect banner v3.29.0, Rust 337,
Go 87, harness 618/618 rss.

## 99. v3.29.1 — CI flake: process-global env race

CI run 52441542558 (HEAD 051e8ad, v3.29.0) failed one
Rust test, Security green: 336 passed, 1 failed,
`runtime_cache::tests::header_change_and_compiler_change_recompile`
asserted compile count 1 after the second build and got
2. Diagnosis from the job log via the GitHub API: the
second build recompiled instead of hitting the cache.

Root cause is a test-process race, not a cache bug. The
runtime-cache key hashes the driver environment, GRASS_*
variables included (§90), so an environment change
between builds legitimately changes the key and misses.
`usable_rc_loop_does_not_leak` set GRASS_TEST_DIR on the
shared test process and removed it afterwards; when that
toggle landed between the cache test's two builds, the
key changed and the count went to 2. Local and phone
runs passed by timing; the CI runner's scheduling hit
the window. The same class was already known from the
v3.2.0 HTTP gate flake, which is why
`compile_and_run_capped_env` exists.

Fix by mechanism class, no weakening: GRASS_TEST_DIR now
goes to the child only through
`compile_and_run_capped_env`, and a new gate test
(`no_process_global_env_mutation_in_compiler_sources`)
scans `compiler/src/*.rs` and fails on any env set/remove
call, so the class cannot return. The gate was red at
base, naming both calls in main.rs, and green after.
No production code changed; the cache key still hashes
the full driver environment.

Counts: 425 tests (338 Rust + 87 Go), harness 618/618
VA + forced RSS, leak-allowed 0. Phone v3.29.1 NOT
VERIFIED: expect banner v3.29.1, Rust 338, Go 87,
harness 618/618 rss.

## 100. v3.29.2 — v3.29.1 audit fix: env gate, LSP, wasm host

The v3.29.1 audit (XU-20261229-002, PASS WITH WARNINGS)
left one MEDIUM and three LOWs. All fixed by mechanism
class, no weakening:

- MEDIUM `ENV-GATE-SPELLING-BYPASS`: the §99 gate banned
  one qualified spelling, so a glob or aliased import
  reintroduced the process-global env race past it. The
  gate now bans the mutation names themselves however
  reached: exact identifier tokens catch qualified,
  glob, aliased, renamed and spaced paths plus the C
  library spellings an extern block would declare, and
  a punctuation-stripped scan catches a name assembled
  from string pieces for a dynamic lookup. The scan is
  recursive over compiler/src and deliberately strict
  (a longer identifier containing a banned name also
  fails). The gate test pins every bypass spelling as a
  sample and confirms ordinary env reads stay clean.
- LOW LSP SIGPIPE death: a dead client could kill
  `grass lsp` by SIGPIPE on the next stdout write
  instead of the lifecycle exit code. The server now
  ignores SIGPIPE (Linux/Android), records the first
  write failure, and exits 1 cleanly; the VS Code
  client handles stdin EPIPE through its failure path
  instead of letting an unhandled 'error' event take
  the extension host down.
- LOW LSP lenient initialize: params and the
  capabilities object are now required, known fields
  must carry their declared types, and a null request
  id is rejected. A rejected initialize leaves the
  server uninitialized, so a corrected one still works.
- LOW Node host trap stacktrace: a wasm trap (integer
  division by zero, stack overflow) or an unreadable /
  uninstantiable module now reports one clean
  `grass: wasm trap:` / `grass: wasm host:` line and
  exits 1, never a Node stacktrace. Grass-level fatals
  and assert failures still exit through their imports.

Counts unchanged: 425 tests (338 Rust + 87 Go), harness
618/618 VA + forced RSS, leak-allowed 0. Phone v3.29.2
NOT VERIFIED: expect banner v3.29.2, Rust 338, Go 87,
harness 618/618 rss.

## 101. v3.29.3 — v3.29.2 residual fix: env gate primitives, LSP, wasm labels

The v3.29.2 fix-round audit (PASS WITH WARNINGS) left
one residual MEDIUM and three LOWs plus an INFO. All
fixed by mechanism class, no weakening:

- MEDIUM residual `ENV-GATE-SPELLING-BYPASS`
  (deliberate obfuscation): a hex-escaped symbol name
  in the renaming attribute and code included from a
  non-.rs file both mutated process env past the gate,
  which scanned only compiler/src/**/*.rs without
  decoding escapes. The gate now decodes string
  escapes (hex, unicode, octal, line continuation)
  before scanning, scans every file under compiler/
  at any extension (build script included; C sources
  exact-token only, since their prose would trip the
  stripped scan and a C file cannot be pulled into
  the test process), and bans the obfuscation
  primitives themselves however the name is encoded:
  the inclusion macro (one exact allowlisted embedded
  blob), module-path / symbol-renaming / library-link
  attributes including through a conditional wrapper,
  dynamic symbol lookup, function-pointer
  reinterpretation and inline assembly macros. None
  has a legitimate use in this compiler. The gate
  test pins every audit spelling plus the primitives
  as samples and keeps ordinary env reads, a C
  preprocessor line and the allowlisted inclusion
  clean.
- LOW LSP usage stderr SIGPIPE: `grass lsp` with an
  argument wrote usage to stderr before ignoring
  SIGPIPE, so a closed stderr killed it by signal
  instead of exit 2. The ignore now runs first.
- LOW invalid UTF-8 echoed: Go's json decoder
  substituted U+FFFD for invalid bytes and the server
  answered about a string the client never sent.
  Header and body must now be valid UTF-8; invalid
  input is a parse error, never echoed.
- LOW strict-initialize residual leniency: known
  InitializeParams fields are now fully validated in
  deterministic order (positive integer processId,
  URI rootUri, workspaceFolders entries with uri and
  name, clientInfo, locale, workDoneToken, trace,
  object capability groups), request ids must be
  integers or strings, and the jsonrpc field must be
  present and "2.0". A rejected initialize still
  leaves the server uninitialized.
- INFO wasm prefix label: the Node host now labels
  failures by owner — `grass: wasm trap:` (program),
  `grass: wasm module:` (compile/link), `grass: wasm
  host:` (unreadable file / host) — one flattened,
  capped line, never a stacktrace.

Counts unchanged: 425 tests (338 Rust + 87 Go),
harness 618/618 VA + forced RSS, leak-allowed 0.
Phone v3.29.3 NOT VERIFIED: expect banner v3.29.3,
Rust 338, Go 87, harness 618/618 rss.

## 102. v3.29.4 — v3.29.3 fix-round: env-gate siblings, LSP cap-depth, wasm label

The v3.29.3 fix-round audit (PASS WITH WARNINGS,
phone GREEN scoped: Rust 338, Go 87, harness
618/618 rss) left four MEDIUM env-gate siblings,
two LOWs and an INFO. All fixed by mechanism
class, no weakening:

- MEDIUM `ENV-GATE-TARGET-DIR-SKIP`: the scan
  skipped any directory named target, so a module
  under compiler/src/target/ was never read. Only
  the top-level build directory is skipped now; a
  nested namesake is scanned (verified red with a
  planted module, then removed). Symlinked
  directories are scanned once, so a symlink loop
  cannot hang the gate.
- MEDIUM `ENV-GATE-COMMENT-AND-DELIMITER`: a
  comment wedged between a macro name and its bang
  or an attribute name and its value, and the
  brace/bracket macro delimiters, slipped the
  compact patterns. Comments are now stripped
  string-aware (Rust block comments nest, C char
  literals respected) before scanning, and the
  assembly macros are matched with every delimiter.
- MEDIUM `ENV-GATE-PRIMITIVE-SIBLINGS`: versioned
  and namespace dynamic lookup, the Windows loader
  spellings, copy reinterpretation, the raw
  environment pointer and changing the process
  directory were not banned. They are now, as
  exact tokens however reached.
- MEDIUM `ENV-GATE-C-STRIPPED-EXEMPTION`: C
  sources were exempt from the stripped scan, so a
  token-pasting macro could assemble a banned name
  there. With comments stripped first, prose can
  no longer trip the stripped scan in any
  language, so C is stripped-scanned like
  everything else; comment prose about the
  environment stays clean in both languages.
- LOW LSP cap-depth: known capability subfields
  now carry their declared shapes one level down
  (object/bool/string-array per group, unknown
  subfields still pass as extensions), and nesting
  past the JSON scan depth cap is pinned as a
  parse error with the server still serving.
- LOW wasm stack-overflow label: unbounded
  recursion surfaces as a RangeError, which the
  Node host labelled a host failure; it is the
  program's trap and is labelled so, one line.
- INFO non-LSP CLI SIGPIPE: report/usage commands
  now ignore SIGPIPE and exit with their normal
  code on a closed pipe. Commands running a user
  program on the inherited stdout keep the default
  disposition the child inherits.

Counts unchanged: 425 tests (338 Rust + 87 Go),
harness 618/618 VA + forced RSS, leak-allowed 0.
Phone v3.29.3 GREEN scoped (audit screenshot).
Phone v3.29.4 NOT VERIFIED: expect banner v3.29.4,
Rust 338, Go 87, harness 618/618 rss.

## 103. Docs site — structured guide on GitHub Pages (no bump)

Docs-only, no version bump (still v3.29.4): the README had
grown into the front page, the tour, the reference, and the
record in one 2,000-line file. The material is now also
organised as a structured guide under `docs/`, rendered as a
website by Docsify with no build step:

- `docs/README.md` — index, reading paths, the idea in one
  page, how to preview and publish the site.
- `docs/getting-started.md` — Termux and Linux install, first
  program, first real script, REPL/watch, verifying a build.
- `docs/language-guide.md` — functions, bindings, values,
  arrays, maps, sharing/clone, floats, strings, JSON, error
  values, modules/visibility.
- `docs/automation-guide.md` — args/env, files, HTTPS, exec,
  time, the monitor pattern, scheduling.
- `docs/examples.md` — every program in `examples/`, what it
  shows, how to run it, what it needs.
- `docs/reference/cli.md`, `docs/reference/builtins.md`,
  `docs/reference/grammar.md` — commands and exit codes, every
  builtin with shape and bounds, exact syntax.
- `docs/tooling.md` — formatter, cached tests, lockfile,
  local-first registry, doc generator, editors/LSP, watch,
  REPL replay, WASM host contract, contract verifier.
- `docs/limits.md` — refusals, language/runtime/outside-world/
  tooling/evidence limits, collected in one place.
- `docs/architecture.md` — Go shell / Rust brain, backends,
  embedded C runtimes and their cache, types and exact
  reference counting, safety discipline, evidence, layout.

Site mechanics: `docs/index.html` is the Docsify shell
(pinned major `docsify@4` from jsDelivr, core + search plugin
only, no `package.json`, no bundler), `docs/_sidebar.md` and
`docs/_navbar.md` are the navigation, and `docs/.nojekyll`
keeps GitHub Pages from running Jekyll over the Markdown.
Publishing is Pages source "Deploy from a branch", `main`,
folder `/docs` — a repository setting, stated in
`docs/README.md`; the tree alone cannot switch it on, and no
workflow file is added for it. Links that leave `docs/` point
at the GitHub blob/tree URLs so they resolve both on the site
and in the repo; docs-internal links stay relative. The
README links the guide near the top and lists `docs/` in the
layout; the README remains the front page and long-form
record, and where a doc and the code disagree the code and
its tests win.

Verification for this section: every complete-program
`grass` code block in `docs/` compiles with the release
`grassc` (the two module snippets compile against stub
modules with the shapes the text describes); internal links
and anchors resolve; the site serves locally
(`python3 -m http.server --directory docs`) with the shell,
sidebar, navbar, and pages returning 200; the three CDN
assets return 200. Example outputs in `docs/examples.md`
were taken from compiling and running the examples, not
copied from older docs; network/key examples are labelled
as not run. Live GitHub Pages behaviour is NOT claimed: it
starts when the repository setting is enabled.

Counts unchanged: 425 tests (338 Rust + 87 Go), harness
618/618 VA + forced RSS, leak-allowed 0. Phone v3.29.4 NOT
VERIFIED: expect banner v3.29.4, Rust 338, Go 87, harness
618/618 rss.

## 104. v3.29.5 — env gate as a class property, LSP notebook cap

The v3.29.4 fix-round audit (PASS WITH WARNINGS, phone
NOT VERIFIED) named the pattern plainly: enumeration was
not converging. Five new MEDIUM siblings slipped the
name list — an underscore separator inside a unicode
escape spelling a banned name, a byte/C raw string whose
contents opened a comment that swallowed the mutation
after it, a macro alias for inline assembly and the
naked-asm macro, more sibling primitives, and code
pulled in by manifest location (path dependency, build
script, relocated bin) that no source scan reads. Two
LOWs: the LSP notebookDocument capability group was
unchecked, and primitives were token-only where the
mutation names also got the stripped scan.

The gate is now a class property instead of a longer
list:

- Macro invocations are allowlisted to what this
  compiler actually uses (assert family, vec, format,
  matches, panic, unreachable, print family, env,
  include_str, concat, the one allowlisted inclusion,
  the local advance definition). An aliased asm, a
  naked-asm macro or an inclusion alias is an unknown
  name and fails by construction. Keywords cannot name
  a macro, so `if !(...)` negation is not an invocation.
- Attributes are allowlisted (test, derive, cfg, allow,
  should_panic), so a conditional attribute wrapper
  carrying a module path fails by construction.
- The unsafe and foreign-function keywords are banned
  outright: this compiler has neither, so every FFI or
  dynamic-lookup primitive is unreachable whatever it
  is called, sibling or not. These checks run on a
  code-only view (string/char contents blanked) so
  samples inside literals cannot trip them.
- Primitives get the stripped scan like the mutation
  names, so an assembled primitive name fails too.
- Escape decoding accepts underscore separators inside
  unicode escapes, and comment stripping recognises
  every raw-string prefix (plain, byte, C).
- The manifest is validated against an allowlist:
  known sections and keys only, dependencies are plain
  registry version strings (a table value can carry
  path/git), the one bin is exactly src/main.rs, and
  no build script, cargo config or toolchain pin may
  sit in the crate or the repository root.

Every audit spelling is pinned as a sample in the gate
test, manifest samples included; ordinary env reads, a
C preprocessor line, comment prose and the allowlisted
inclusion stay clean. The LSP notebookDocument group
and its synchronization subfield are shape-checked
like every other capability group, pinned in the
strict-initialize test.

Counts unchanged: 425 tests (338 Rust + 87 Go),
harness 618/618 VA + forced RSS, leak-allowed 0.
Phone v3.29.4 NOT VERIFIED. Phone v3.29.5 NOT
VERIFIED: expect banner v3.29.5, Rust 338, Go 87,
harness 618/618 rss.

## 105. v1.0.0 — public release line, npm wrapper, release archives

The development line reached v3.29.5 without a public release.
For the first release the version restarts at v1.0.0 in every pin
(Go CLI, Rust compiler + Cargo.lock, VS Code extension, npm
package): same grammar, builtin signatures, and semantics as
v3.29.5, renumbered. Historical sections keep their v3.x numbers;
current-version claims now say v1.0.0, and the stability promise
is restated over the 1.x line.

Install route: `npx grass-lang` / `npm install -g grass-lang`.
The package in `npm/` is a dependency-free Node wrapper (name
`grass-lang` was unregistered on npm when checked during prep;
nothing is published yet, and the name is not reserved until it
is). It is not a second implementation: on first use it downloads
`grass-v<version>-<target>.zip` and `SHA256SUMS` from the GitHub
release of the same version, verifies the archive SHA256, and
only then extracts and caches the matched `grass` + `grassc` pair
under `~/.cache/grass-lang/<version>/<target>`
(`$XDG_CACHE_HOME` / `GRASS_NPM_CACHE_DIR` honoured). Later runs
use the cache offline. The wrapper sets `GRASS_GRASSC` to the
cached sibling so the pair cannot mismatch, forwards args without
a shell, and forwards SIGINT/SIGTERM/SIGHUP to the child.

Wrapper bounds, stated: targets are exactly linux-x64,
linux-arm64, android-arm64 (Termux); anything else errors with the
source-build route. Downloads are HTTPS-only with bounded
redirects, a 30s timeout, and size caps (archive 64 MiB,
checksums 64 KiB). The zip reader is hand-rolled and strict:
exactly the two regular-file entries `grass` and `grassc`, no
paths, duplicates, symlinks, encryption, data descriptors, or
zip64; CRC and sizes verified; expansion capped. Install is
temp-dir + rename, so a partial download never becomes the cache.
Checksum honesty: `SHA256SUMS` comes from the same release as the
archive, so verification proves the bytes match what the release
published (corruption/truncation/wrong-asset detection over
HTTPS), not that the release itself is trustworthy. Compiling
programs still links through the system `cc`; the wrapper does
not bundle a C compiler or OpenSSL.

Release route: `.github/workflows/release.yml` runs on a
`vX.Y.Z` tag, refuses to build unless the tag matches the CLI,
compiler, VS Code, and npm pins, builds the three target pairs
(Linux arm64 cross via `gcc-aarch64-linux-gnu`, Android arm64 via
the runner NDK clang, API 24), packages each with
`scripts/package-release.py` (deterministic zip: fixed timestamp,
exactly the pair, mode 755), writes `SHA256SUMS`, smoke-tests the
linux-x64 pair (`version` + hello), and creates/updates the
GitHub release. Maintainer order is deliberate: push, tag
`v1.0.0`, wait for the release assets, verify them, then
`npm publish` from `npm/` — so `npx grass-lang` never resolves to
a wrapper whose release does not exist yet.

Verification for this section: Node wrapper tests 5/5 (target
contract, checksum parsing, zip pair-only extraction incl. a
path-entry rejection, verified install + offline cache, checksum
mismatch refusal). End-to-end locally: the real linux-x64 pair
packaged by `package-release.py` (3.9 MB zip, byte-identical hash
across two packaging runs), served over a local HTTP server, and
installed through the wrapper — `version` reports grass/grassc
1.0.0, `run examples/hello.grass` prints Hello, Grass, and a
second run with the server unreachable uses the cache.
`npm pack --dry-run` ships exactly 5 files (bin, lib, README,
LICENSE, package.json; 6.3 kB). `cargo check` for
aarch64-linux-android passes; the Android pair is NOT linked or
run here (no NDK in this VM), and linux-arm64 is not built here —
both are first proven by the release workflow run itself, which
has not happened yet. No tag, GitHub release, or npm publish was
done in this section.

Counts unchanged: 425 tests (338 Rust + 87 Go), harness
618/618 VA + forced RSS, leak-allowed 0. The existing version
test now also pins the npm package name/version/bin and the
wrapper/workflow/packager target contract. Phone v1.0.0 NOT
VERIFIED: expect banner v1.0.0, Rust 338, Go 87, harness
618/618 rss.

## 106. v1.1.0 — P0.1 memory runtime: WASM free-list allocator + arena

The RealmCraft spike measured the WASM bump allocator growing
without bound in a long-running instance (about 42 MiB per
game-hour). v1.1.0 replaces it with a boundary-tag free-list
allocator in `wasm_runtime.c`: 16-byte header + 8-byte footer,
minimum block 32 bytes, 16-byte alignment, first-fit with
splitting, coalescing on free, and double-free / foreign-pointer
detection that refuses the free instead of corrupting the heap.
Runtime temporaries that used to leak by construction are now
freed and reused: builder buffers (growth and conversion to a
string), hash indexes (growth and map-delete rebuild), map entry
buffers on growth, clone memo tables, and JSON parse child lists.

The host contract gains memory controls, exported whenever the
runtime is merged: `grass_alloc`, `grass_free` (1 = freed,
0 = refused), `grass_arena_mark` / `grass_arena_reset(mark)`
(watermark reset between frames or calls; repeated resets to the
same mark are allowed, unknown marks refused, coalescing never
crosses a watermark so truncation is always exact), and
`grass_memory_heap_bytes` / `live_bytes` / `free_bytes` /
`high_water_bytes` / `allocations` / `frees` / `resets` for
profiling. Ownership contract, stated: Grass values are
arena-owned and stay valid until an arena reset that reclaims
them; a host copies out anything it keeps across a reset.
Native reference counting is unchanged.

Stress gate `wasm_memory_allocator_arena_stress`: 200,000
alloc/free cycles with double-free refused every cycle, foreign
free refused, then 20,000 arena frames of 32 allocations each
reset to one watermark; linear memory after warm-up grows by at
most one page and the reset counter is exact. Counts: 426 tests
(339 Rust + 87 Go), harness 618/618 VA + forced RSS. Phone
v1.1.0 NOT VERIFIED: expect banner v1.1.0, Rust 339, Go 87,
harness 618/618 rss.

## 107. v1.2.0 — P0.2 math standard library

New keyword builtins (lexer keywords 81 -> 97, editors and the
LSP table gated along): `pow`, `sqrt`, `log` (natural), `exp`,
`floor`, `ceil`, `round` (half away from zero), `abs`, `min`,
`max`, `sin`, `cos`, `tan`, `atan2`, and the float constants
`PI` and `E` (no parentheses). Float functions take floats only
(no silent int mixing, the usual conversion hint applies);
`abs`/`min`/`max` are same-type numeric, int or float, and
mixing is a compile error. `abs` of i64::MIN wraps like Grass
integer overflow.

Native lowers float math to `float_runtime.c` wrappers over
libm (linked `-lm` only when used; int abs/min/max and PI/E are
inline and drag in nothing). WASM uses f64 instructions for
sqrt/floor/ceil/abs/min/max and host imports `math_pow`,
`math_log`, `math_exp`, `math_round`, `math_sin`, `math_cos`,
`math_tan`, `math_atan2` (Node host: `Math.*`, with round
corrected to half-away-from-zero). Precision contract:
sqrt/floor/ceil/round/abs/min/max exact on both targets;
transcendentals within a few ulp, not guaranteed bit-identical
across targets. NaN/Infinity follow IEEE/libm (`sqrt(-1.0)` is
nan, `log(0.0)` is -inf, exp overflow is inf); float min/max
propagate NaN on both targets.

Parity gate: the same program (`examples/math.grass` surface)
asserts byte-identical output native and in Node WASM, edges
included. Counts: 428 tests (341 Rust + 87 Go), harness 618/618
VA + forced RSS. Phone v1.2.0 NOT VERIFIED: expect banner
v1.2.0, Rust 341, Go 87, harness 618/618 rss.

## 108. v1.3.0 — P0.3 WASM FFI: exported functions, ABI versioning

Entry-file `pub fn`s are exported from the wasm module under
their bare names (imported functions stay loader-mangled and
are not re-exported), so Grass is callable as a library from
JavaScript, not only through `main()`. Every module exports
`grass_abi_version() -> i32` (1; bumped only on a breaking
contract change) and `grass_abi_manifest_ptr/len`: a JSON
manifest `{"abi":1,"exports":[{"name":...,"params":[...],
"returns":...}]}` in a data segment, so hosts discover
signatures and new exports/types can be added without
breaking older hosts. With any export present the module also
exports `grass_init()` (heap initialisation before the first
call, so hosts can grass_alloc argument buffers; exported
calls initialise too, so a call may precede main) and
`grass_last_error_ptr/len`.

Crossing types: int (i64), float (f64), bool (i32), string
and json as (ptr, len) byte buffers (UTF-8 / JSON text).
Arrays, maps and unpinned polymorphic types are a named
compile error (pass structured data as json; pin types by
using the function in main); reserved names (`memory`,
`grass_*`) are refused. Ownership: inbound buffers are copied
into arena-owned Grass values, so the host may reuse its
buffer after the call; outbound (ptr, len) points into the
arena and stays valid until an arena reset reclaims it —
copy out anything kept longer. Mark/reset around each call
bounds repeated-call memory (the §106 contract).

Errors: invalid UTF-8/NUL/over-16-MiB string bytes and
invalid/over-cap JSON never reach Grass code — the runtime
records the reason, the wrapper traps, and the host reads
grass_last_error_ptr/len after catching. Grass fatals inside
an exported call keep the env.fatal contract (host must not
return). Runtime helpers gr_ffi_string/gr_ffi_json/
gr_ffi_json_text/gr_last_error_* added to wasm_runtime.c;
blob regenerated.

Gate: wasm_ffi_exports_abi_and_errors — manifest shape,
int/float/string/json round-trips, invalid UTF-8 and JSON
trap with readable last error, 20k repeated calls bounded
within one page past warm-up, array/reserved diagnostics.
Example: examples/wasm-ffi.grass + wasm-ffi-host.mjs
(calculate_damage/greet/scale/is_adult/bump, 10k calls).
Counts: 429 tests (342 Rust + 87 Go), harness 618/618 VA +
forced RSS. Phone v1.3.0 NOT VERIFIED: expect banner v1.3.0,
Rust 342, Go 87, harness 618/618 rss.

## 109. v1.3.1 — audit fix round: release trust, FFI bounds, env gate

Closes every MEDIUM+LOW from the v1.3.0-span audit
(release+WASM FFI) and the v3.29.5 span audit (env-gate
carry-over, notebook depth-2, docs contradictions),
comprehensive by mechanism class.

Release/npm (A-M1/A-M2/B1/B2/B3/B5): the npm wrapper now
requires the archive SHA256 pinned inside the package
(`npm/pinned-hashes.json`, filled from the published release
SHA256SUMS after the tag workflow and before `npm publish`;
no pin means no download is trusted, so the same-origin
checksum file is only a cross-check). The cache marker is a
JSON record binding version/target/asset/pinned archive hash
and both binary hashes; directory, binaries, and marker must
be regular non-symlink files and both binaries must still
hash to the record, so a planted, swapped, or symlinked cache
entry is reinstalled from the pinned archive, never executed,
and removal never follows a symlink. The release workflow is
three jobs: a test gate (lints, npm tests, test.sh), a
read-only build job, and a publish job with the only write
token that checks out no repository code, verifies
SHA256SUMS, and refuses to clobber an existing release
(`--verify-tag`, no `--clobber`). CI also runs the npm tests.
The packager refuses any-executable inputs: regular
non-symlink ELF64-LE for the target machine, Go build-info
magic in grass, the target PT_INTERP in grassc, distinct
files, exact version string in both, no overwriting an
existing asset, atomic rename.

WASM FFI (D2 + bool LOW): inbound string/json (ptr, len) is
validated against current module memory in 64-bit before any
read; out-of-range, wrapping, or huge-length pairs record
"grass ffi: ... argument is outside module memory" in the
last-error buffer and trap. Bool arguments are normalised
(any nonzero i32 is canonical true inside Grass) and bool
returns are canonical 0/1. Runtime blob regenerated.

Env gate carry-over: macro invocations and attributes are
exact bare names — path-qualified `evil::format!` and
`#[cfg::evil]` fail, unicode macro/attribute names are
scanned and never allowlisted, alias declarations of
asm-family/inclusion/allowlisted macros (`use std::arch::asm
as a;`, `use std::format as f;`) fail at the declaration,
and the manifest validator rejects dotted keys
(`evil.path = "../evil"` inside [dependencies] was a path
dependency with a string value), escaped values, duplicate
sections/keys, non-crate dependency names, and version
strings that are not version requirements. Ordinary imports,
non-macro renames, and the real manifest stay clean; every
new spelling is a gate sample.

LSP notebook depth-2: known subfields of known capability
objects carry their declared shapes one level deeper
(notebook synchronization dynamicRegistration/
executionSummarySupport, text synchronization, hover,
completion, publishDiagnostics, rename, workspaceEdit,
window, general markdown/regularExpressions/
staleRequestSupport); unknown subfields remain extensions.

Docs contradictions: automated-test counts corrected to
429 (342 Rust + 87 Go) in README/docs (were 425/338),
getting-started no longer pins the v1.0.0 asset/cache path,
and the pin/cache/workflow/FFI contracts above are stated in
README, docs, ROADMAP, TERMUX, and npm/README.

Counts: 429 tests (342 Rust + 87 Go), harness 618/618 VA +
forced RSS; npm tests 8/8. Phone v1.3.1 NOT VERIFIED: expect
banner v1.3.1, Rust 342, Go 87, harness 618/618 rss. Live
release/npm publish still unproven: maintainer order is tag
v1.3.1, fill npm/pinned-hashes.json from the release
SHA256SUMS, commit, then npm publish.

## 110. v1.3.2 — audit fix round: informed cache plant, empty pins, env gate

Closes the remaining MEDIUMs from the v1.3.1 audit
(A-M1-R, A-M2-R, env-gate attribute `::` residual +
alias/glob/raw-ident siblings), comprehensive by
mechanism class. Phone v1.3.1 GREEN scoped (screenshot
2027-01-02: Rust 342, Go 87, harness 618/618 rss,
fallback 2/3, 32 KiB and hardlink OUT-OF-CLAIM visible).

Informed cache plant (A-M1-R): the v1.3.1 cache check
compared both binaries against hashes recorded in a
marker inside the cache directory itself, so a plant
that knew the public archive pin could forge a
self-consistent marker and execute. The pin set now
carries, per target, the archive hash and both binary
hashes; a cached pair runs only when both binaries hash
to the pinned values (the marker is consistency
metadata, never the authority), and a freshly extracted
pair is refused when its binaries do not hash to the
pins. The archive-only pin shape is no longer a pin.

Empty pins ungated (A-M2-R): nothing stopped publishing
the wrapper with `pins: {}`, a package that refuses
every download at runtime. `prepublishOnly` now runs
`npm/scripts/check-pins.js`, which refuses unless the
current version pins exactly the three targets, each
with exactly archive/grass/grassc hashes, no hash
repeated. The gate is publish-time only: before the tag
workflow runs, empty pins are the honest repository
state and the wrapper already refuses without a pin.
The release workflow generates `pinned-hashes.json`
(archive + both binary hashes per target, via
`scripts/make-pinned-hashes.py`) and publishes it as a
release asset; maintainer order is tag, copy that file
over `npm/pinned-hashes.json`, commit, then npm publish.

Env gate residual: the attribute check read one segment,
so a leading-`::` path read as an empty name and
passed; the alias check read a 16-token window after
`use`, so long use trees, glob imports, imports binding
an allowlisted name, and renames *to* an allowlisted
name slipped; raw identifiers spelled the same names
past every check. The gate now normalises raw
identifiers, parses the whole attribute path (only one
bare allowlisted segment passes) and the derive list
(a proc-macro invocation: only the built-in derives
actually used, each one bare segment), parses each
whole `use` statement (any segment or alias target that
is an allowlisted macro/attribute or asm/inclusion name
fails; globs other than `super::*` and a local-enum
variant glob fail; the one exact exception is
`use std::env;`), and refuses local macro definitions
other than the lexer's `advance`, so an allowlisted
name cannot be shadowed locally either. Ordinary
imports, non-macro renames, the two real globs, the
built-in derive list, and a raw-identifier spelling of
a genuine attribute stay clean; every new spelling is
a gate sample.

Counts: 429 tests (342 Rust + 87 Go), harness 618/618 VA +
forced RSS; npm tests 10/10. Phone v1.3.2 NOT VERIFIED:
expect banner v1.3.2, Rust 342, Go 87, harness 618/618
rss. Live release/npm publish still unproven: maintainer
order is tag v1.3.2, copy the release pinned-hashes.json
over npm/pinned-hashes.json, commit, then npm publish
(prepublish gate verifies the pins are complete).

## 111. v1.3.3 — audit fix round: decoy-enum glob, publish/sparse/TOCTOU LOWs

The v1.3.2 audit (PASS WITH WARNINGS, phone NOT
VERIFIED) left one MEDIUM and three LOWs.

Decoy-enum glob (ENV-GATE-DECOY-ENUM-GLOB): the env
gate allowed `use Name::*;` when any `enum Name`
token pair appeared in the file, but a token pair
cannot prove the globbed name is that enum in that
scope. A decoy enum inside a function or nested
module laundered `use evil as Evil; use Evil::*;`,
glob-importing a module under an enum's name. The
exception is deleted, not refined: the only glob
the gate allows is `super::*`, and the compiler's
one variant glob is written as an explicit variant
import. Decoy shapes are gate samples.

Publish-gate bypass (LOW): `prepublishOnly` does
not run when publishing a prebuilt tarball, so
tarball creation is gated too (`prepack` runs the
same pin check). `--ignore-scripts` remains a
maintainer-only bypass, stated rather than solved.

Sparse cache DoS (LOW): cache binaries were hashed
with an unbounded whole-file read, so a planted
sparse file could force an unbounded read. Hashing
and marker reads now go through an open descriptor
(O_NOFOLLOW where available) with a size cap checked
on the descriptor before and during the read.

TOCTOU (LOW): the pair is re-verified against the
pinned binary hashes immediately before spawning; a
swap between install-check and exec is caught and
reinstalled rather than run. The residual window
between that check and execve is same-user only.

Counts: 429 tests (342 Rust + 87 Go), harness
618/618 VA + forced RSS; npm tests 10/10. Phone
v1.3.3 NOT VERIFIED: expect banner v1.3.3, Rust 342,
Go 87, harness 618/618 rss.

## 112. v1.4.0 — deterministic RNG, replay contract

Grass gains a standard RNG with an explicit seed:
`rng_seed(seed)`, `rng_next()`, `rng_range(bound)`,
`rng_float()`. The generator is splitmix64 over
defined 64-bit unsigned arithmetic, implemented
identically in the native sys runtime and the WASM
runtime (blob regenerated), so the same seed and the
same sequence of draws produce the same values on
both targets, bit for bit. `rng_range` uses
rejection sampling (equiprobable in `[0, bound)`;
non-positive bound is a clean fatal naming the
builtin), and `rng_float` is the top 53 bits scaled
by 2^-53, exact on both targets.

Deterministic execution contract: the state starts
at 0 — deterministic, never clock-seeded — and
`rng_seed` returns the previous state, so a caller
can save, replay, and restore. Replay is initial
state plus a sequence of actions: the golden test
runs a 10,000-tick economy/combat simulation (gold,
hp, kills; actions `[0, 1, 1, 2, 0, 1]` repeated)
twice from seed 1234 and pins the identical result
`[10257, 529, 11, ...]` on native and in Node WASM,
alongside the seed-42 golden sequence. Host-dependent
builtins (`now_ms`, `env`, files, HTTP, `exec`) are
outside the contract. This is a simulation RNG, not
a cryptographic one: predictable from the seed by
design. Keywords 97 -> 101, gated in editors/LSP.
`examples/rng.grass` shows seed, draws, save/restore,
and the replay.

Counts: 431 tests (344 Rust + 87 Go), harness
618/618 VA + forced RSS; npm tests 10/10. Phone
v1.4.0 NOT VERIFIED: expect banner v1.4.0, Rust 344,
Go 87, harness 618/618 rss.
