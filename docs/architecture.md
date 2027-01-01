# Architecture and evidence

Implementation choices, in service of the identity — not the
identity itself. Grass is a compiled scripting language for
automation on Android; this page is how it is built, why the
pieces are shaped the way they are, and what evidence backs the
claims. The long records are [ROADMAP.md](https://github.com/ZyeL13/grass/blob/main/ROADMAP.md),
[BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md), and
[OWNERSHIP-FOUNDATION.md](https://github.com/ZyeL13/grass/blob/main/OWNERSHIP-FOUNDATION.md).

## Go is the shell, Rust is the brain

- The **CLI** (`grass run/repl/watch/build/check/fmt/test/lock/
  verify/add/list/doc/lsp/verify-contract/version`, diagnostics
  rendering, build orchestration) is a small Go program
  (`cmd/grass/`), standard library only. It never parses Grass
  code to decide validity; the LSP shell's only language-shaped
  data is a gated keyword table and a bounded declaration scan
  for hover/completion hints.
- The **compiler** (`grassc`: lexer → parser → AST → type
  inference/HIR → reference-count placement → Grass IR →
  codegen) is a Rust program (`compiler/`). The CLI invokes it
  as a plain subprocess once per compile, communicating by exit
  code and JSON diagnostics — no daemon, no HTTP service, no
  gRPC, nothing to keep alive on a phone.

The guiding constraint, from the start: do not build two more
programming languages before Grass has one Hello World that
actually runs. Go owns the ecosystem surface because it is good
at CLIs and boring in the right ways; Rust owns the compiler
because the compiler is the trust boundary.

## Backends

The native backend is **Cranelift**: no system library to
install, supports AArch64 and x86_64, compiles fast. Its
generated code is slower than LLVM `-O2` but compiles much
faster — the right trade for a first version on a phone, and
`opt_level = none` is deliberate. LLVM is a later opt-in
backend, not a dependency. Linking goes through the system `cc`
with a bounded linker wait, and build output is written so a
rejected or unwritable build leaves any existing output
byte-identical.

The wasm32 target is a second backend: a hand-rolled module
encoder (`compiler/src/wasm.rs`) over the same typed HIR,
merging a tree-shaken embedded runtime
(`compiler/src/wasm_runtime.c`, compiled offline and embedded
as base64 text so every tracked file stays UTF-8), because
Cranelift compiles WebAssembly to native rather than emitting
it. Building a `.wasm` therefore needs no clang or `cc`. Values
ride as `(word, tag)` pairs mirroring the native shape tag, so
polymorphic dispatch reads the tag, never the word: an int
whose bits look like a heap pointer clones as an int. The host
contract and bounds are in [Tooling](tooling.md#webassembly-target).

## Embedded C runtimes

JSON, HTTP, the usable pack, clone, and float printing/`%` each
embed a small C runtime (`compiler/src/json_runtime.c`,
`http_runtime.c`, `sys_runtime.c`, `float_runtime.c`,
`clone_runtime.c`), compiled by the system `cc` **only for
programs that use them**. HTTP additionally links the system
OpenSSL (`-lssl -lcrypto`), with the TLS context and CA bundle
built once per process; the float runtime links `-lm`. Programs
that use none of them have no new dependency, and plain float
arithmetic needs no runtime at all.

Compiled runtime objects are cached under
`$XDG_CACHE_HOME/grass/runtime-objects-v1` (else
`~/.cache/grass/runtime-objects-v1`;
`GRASS_RUNTIME_CACHE_DIR` overrides, empty disables;
`GRASS_RUNTIME_CACHE=off` disables). The key covers the runtime
source, the grassc version, the platform, the compile argv, the
resolved `cc` and its probes/subtools, and the driver
environment; a manifest beside each object records every header
the compiler read, re-verified on every hit. Any corruption or
mismatch recompiles — never a wrong link — writes are atomic,
the cache is bounded (64 entries, 128 MiB), and every cache
failure degrades to compiling fresh. The honest limit: the cache
directory is trusted like `$HOME`, and a compiler wrapper
dispatching on state outside the hashed environment/probes can
defeat the key; disable the cache if either matters.

## Types and memory

Functions are untyped; a Hindley-Milner-style inference with
SCC/generalization, an occurs check, and equality constraints
pins what bodies and call sites force, and leaves the rest
polymorphic. The occurs check is load-bearing beyond typing:
infinite types are rejected, so reference cycles cannot be
constructed, so reference counting needs no cycle collector.

Ownership is **exact reference counting**: refcount equals live
references (variable slots, container elements/values,
temporaries, in-flight arguments/returns), freed exactly at
zero, nested containers and map key copies included. Sharing is
the semantics — aliases are truthful, there are no moves — and
`clone` is the explicit independence operation. Grass did not
start here: earlier versions tracked ownership provenance and
asked the programmer about ambiguous cases, seven consecutive
independent audits rejected that model, and the foundation audit
concluded the invariant could not be maintained through local
annotations. v2.0.0 replaced the ownership model — not the
grammar — with counting. The dialog retired with the ambiguity
it asked about; `--interactive`, `--strict`, and `grass.policy`
are accepted and validated but inert. That loss is stated
plainly in the README; what it bought is an invariant that fits
in one sentence and can be checked exhaustively to a bound.

## Safety discipline

- Every compiler/CLI file read uses a bounded regular-file
  reader: non-blocking open, `fstat` on the open handle
  rejecting non-regular files, cap-plus-one read. A FIFO,
  `/dev/zero`, socket, or directory input is a clean diagnostic,
  never a hang or an unbounded read.
- Duplicate JSON keys, including case variants, are rejected at
  CLI trust boundaries (lock, registry, cache, LSP, contract
  preview). A malformed trust-boundary file is a clean error,
  never a pass.
- Diagnostics name file, line, column, and the fix, with the
  source line and a caret. Fatal runtime messages go to stderr;
  `print` flushes, so merged output keeps its order.
- Bounds are everywhere and stated next to their features:
  parser nesting, module count/size, JSON depth, HTTP
  deadline/body/headers, `exec` deadline/output/argv, LSP
  message/document counts, REPL chunk sizes, cache sizes. A
  bound exceeded is a diagnostic or an error value, never a
  crash and never a truncation.

## Evidence

Grass grew by audit, and the records are part of the project:

- **Test suite**: 429 automated tests (342 Rust + 87 Go) via
  `./scripts/test.sh`, which fails the gate on any SKIP line or
  ignored test, bounds every stage, and refuses a second
  concurrent run. Lint gates run in CI before the suite: cargo
  fmt/clippy with warnings denied, go vet/gofmt, and
  `gcc -Wall -Wextra -Werror` over every embedded C runtime.
- **Proof harness**: 618 programs (476 enumerated + 18 negative
  + 74 corpus + 50 leak) checked against an independent oracle,
  leak-allowed 0, under both virtual-address and forced-RSS
  measurement. The claim is exhaustive-to-a-bound; known gaps
  are stated in [harness/README.md](https://github.com/ZyeL13/grass/blob/main/harness/README.md).
- **CI and security workflows**: every push to `main` runs the
  full suite on GitHub Actions in a clean environment; a
  separate workflow runs CodeQL (advisory, alerts in the
  Security tab) plus `cargo audit` (failing) on every push and
  weekly, so a newly published advisory fails even against
  unchanged code. Actions are full-SHA pinned and the runner is
  pinned.
- **Independent audits**: each version was attacked by reviewers
  who did not write it; findings were fixed at the mechanism
  level, not patched per-trigger, and the follow-ups are
  recorded section by section in
  [BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md). A fix that only closes
  the reported trigger is not accepted as a fix.
- **Release archives**: a `vX.Y.Z` tag runs the release
  workflow — test gate, then a read-only build job, then a
  publish job that checks out no repository code and never
  clobbers an existing release. It refuses to build unless the
  tag matches the CLI, compiler, VS Code, and npm version pins,
  then packages the matched `grass` + `grassc` pair (ELF
  architecture, loader, and version validated by the packager)
  for Linux x64, Linux arm64, and Android arm64, and emits
  `pinned-hashes.json` (archive + both binary hashes per
  target). The npm wrapper verifies downloads and the
  cached pair against those hashes pinned inside the npm
  package, copied from the release before the manual npm
  publish, which is gated on a complete pin set; the
  same-origin checksum file alone is never trusted, and a
  forged cache marker cannot authenticate planted
  binaries.
- **Phone verification**: claimed only from the phone's own
  output, scoped per version. CI green proves the pushed tree;
  it does not prove the phone build, and the docs never merge
  the two claims.

## Layout

```text
grass/
├── README.md            front page, tour, status, evidence
├── docs/                this guide: start, language, automation,
│                        examples, reference, tooling, limits
├── TERMUX.md            exact phone steps
├── ROADMAP.md           principles, pipeline, version plan
├── BUILD-REPORT.md      what was actually verified, and how
├── OWNERSHIP-FOUNDATION.md  foundation audit + RC design record
├── examples/            proof programs (hello … monitor, wasm)
├── cmd/grass/           Go CLI (module `grass`)
├── compiler/            Rust compiler core (crate `grassc`)
│   └── src/             lexer, parser, types, rc, ir, codegen,
│                        json/http/sys/float/clone runtimes,
│                        wasm, diag
├── editors/             vim + nano + VS Code + LSP-lite wiring
├── harness/             proof harness: oracle + enumeration +
│                        corpus + leak
├── npm/                 grass-lang wrapper (download + verify)
└── scripts/
    ├── build-termux.sh  build + install + run on the phone
    ├── build-wasm-runtime.sh  regenerate the embedded runtime
    ├── package-release.py  deterministic release archive
    ├── make-pinned-hashes.py  archive+binary pin set
    └── test.sh          cargo test + go test + proof harness
```

## Contributing discipline

There is no contribution process to learn beyond the discipline
the project already runs on: a change is not done when it works,
it is done when a gate would fail without it. New behaviour
lands with tests that are red at the base, counts in the docs
are exact, costs and limits are stated next to the feature, and
a claim that cannot be checked is written as a limit instead.
If a doc and the code ever disagree, the code and its tests win,
and the doc is the bug.
