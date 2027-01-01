# Honest limits

Stated here so nobody has to discover them in production. Each
is a clean diagnostic or a documented behavior, never a silent
miscompile. This page collects what the other pages state next
to their features; the README's long-form version is
[Honest limits](https://github.com/ZyeL13/grass/blob/main/README.md#honest-limits), and the evidence
behind each bound is in [BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md).

Grass is young and says so. What exists is tested; what is
claimed is bounded by the evidence. The foundation claim is
**exhaustive-to-a-bound** — a proof harness over enumerated
programs, corpus, negative cases, and leak checks — never
dressed up as formal proof. ASan/Valgrind/fuzz/harness are
dynamic detection, not proof.

## What Grass refuses

A language's character shows in what it will not do:

- **No insecure TLS.** There is no flag, environment variable,
  or API in Grass that turns certificate verification off. If a
  server cannot prove who it is, you get an error value.
- **No silent truncation.** A JSON integer beyond i64 or a float
  beyond f64 is a parse error, not a rounded value; integers and
  floats never convert implicitly. An oversized response or file
  is an error, not a partial body. A too-deep program is a
  diagnostic, not a compiler crash. Running other programs
  exists only as `exec(cmd, args)`: an argv array, never a shell
  string.
- **No hidden cost.** Repeated `a = push(a, v)` is amortized
  O(1) per append and the docs say when it is not (aliased base:
  O(n) copy). Repeated `concat` in a loop is O(n²) and the docs
  say so. Map lookup is average O(1) past 16 entries, delete is
  O(n), JSON construction by repeated `json_push`/`json_set` is
  O(n²), and the docs say so. The compiler may make complex
  decisions on your behalf; it may not hide what they cost.
- **No guessing at ownership.** Sharing aliases truthfully, the
  last reference frees, and the invariant is checkable. Grass
  would rather refuse a program (infinite type, mixed map
  values, JSON mixed with numbers) than compile a guess.
- **No confirmation as proof.** Asking the user is for decisions
  that are theirs. It is never a way to launder an unsound
  program into a shipped one.
- **No signing or sending.** `grass verify-contract` previews a
  proposed contract call offline and read-only. There is no
  wallet, RPC, or network code path behind it.

## Language limits

- Values are 64-bit integers, f64 floats, strings, booleans,
  arrays, maps (string keys, one homogeneous value type), and
  JSON values. No custom types, no type annotations. Nested
  containers work; printing them does not — print the
  elements/values (JSON prints in stringify form, one level for
  arrays/maps).
- No string indexing, no chained comparisons, no unary `!`, no
  NUL bytes in string literals. String `==`/`!=` is exact byte
  equality; ordering on strings and array/map/JSON equality are
  compile errors, as is a string comparison whose operand type
  is only known at a call site.
- Integer overflow wraps silently (two's-complement i64).
  Division or remainder by zero traps at runtime with no
  Grass-level message — check the divisor if that matters.
- Float inference has edges, stated: an unpinned numeric
  operation defaults to integer (`fn f(x) => x + x` rejects
  `f(1.5)`; write `x + 0.0` to pin float), and a polymorphic
  comparison instantiated at float is refused.
- Inference has edges, stated: `m["a"]`, `has`, and `del` pin an
  unproven value as a map, but `len(x)`, `for k in x`, and
  `c[k]` with neither side proven pin it as an array (no union
  types) — write `has(m, "a")` once to pin a parameter as a map
  before walking it. An unpinned `[]`/`{}` is a compile error
  to print.
- Mutating a map during `for` iteration is defined (live index
  walk: inserts are visited, deleting the current key skips the
  next) but don't.
- Nesting is limited to 256 levels, counted together across
  expressions, blocks, `else if` chains, and flat operator/index
  chains. Type depth built across statements is not capped;
  inference shares types by reference, so deep chains stay
  linear within a stated occurs-cache bound.
- There are no exceptions, no result type, and no error codes.
  Failure from the outside world is an error value; programmer
  errors are clean runtime exits. That is the whole model.

## Runtime limits

- Recursion is bounded by a stack budget, not a call count:
  `main` runs on a dedicated 64 MiB-stack thread and every
  function entry checks its frame against a 56 MiB budget,
  stopping with `grass: recursion too deep ...` and exit 1
  instead of segfaulting. If the thread cannot be created, the
  program runs inline under a budget derived from the actual
  host stack limit and trips cleanly at every stack size
  comfortably above the platform startup floor. Near the floor
  the outcome is nondeterministic, and below it the process may
  not start at all, which no in-program guard can report. That
  region is outside the claim, and the test suite reports it
  OUT-OF-CLAIM loudly instead of skipping silently.
- Memory is reclaimed exactly when the last reference goes away.
  The only ways it is not: process exit, a runtime trap,
  out-of-memory itself, and the intern tables (one copy per
  distinct string of the kinds the docs name, bounded by
  distinct strings the program produces). File content and HTTP
  bodies live in their JSON tree and are freed with it, never
  interned.
- Codegen is Cranelift at `opt_level = none` on purpose:
  generated code is slower than LLVM `-O2` and compiles much
  faster — the right trade for a phone. LLVM is a later opt-in
  backend, not a dependency. There are no codegen
  optimisations to wait for.
- A C compiler must exist at compile time, and HTTP programs
  link the system OpenSSL. Programs that use no embedded C
  runtime have no new dependency; plain float arithmetic needs
  no runtime at all.

## Outside-world limits

- HTTP is GET and POST-JSON only, HTTPS only, no gzip bodies,
  body must be UTF-8 text without NUL. Bounds: 30s deadline
  (DNS bounded by the resolver's own timeouts, checked after),
  4 MiB body, 64 KiB headers, 5 redirects. Credential headers
  other than `Authorization`/`Proxy-Authorization` are not
  stripped cross-origin — that part is caller responsibility.
- `exec` children that call `setsid`/`setpgid` escape a group
  kill, and one that double-forks to init escapes the timeout
  scan. Output must be UTF-8 without NUL; binary output is an
  error value.
- There is no path sandbox and no process sandbox. `write_file`
  and `exec` run with your own permissions. Atomic rename
  breaks hardlinks and drops xattrs; `append_file` is not
  atomic; directory fsync is best-effort.
- The test cache hashes source and machinery inputs, not the
  world: tests that read files/env/network/clock or use `exec`
  belong under `--no-cache`, and anyone who can write the cache
  can forge a pass. The runtime-object cache directory is
  trusted like `$HOME`; disable it if that matters.
- The package registry is local-first with no network path: no
  ranges, no `latest`, exact pins only. Copy packages into a
  local registry instead of fetching them.

## Tooling limits

- The REPL replays the session: side effects in earlier
  statement chunks repeat on later ones. It is an exploration
  tool, not a persistent process; removing the limit needs an
  interpreter or persistent process, which does not exist.
- Watch polls and hashes; it reruns on content change, not on
  touch. The program's stdin is `/dev/null`, `args()` is empty,
  and environment changes are not watched.
- LSP-lite is diagnostics, hover, and completion only.
  Definition, references, rename, formatting, code actions,
  workspace symbols, incremental sync, and untitled buffers are
  rejected scope. The VS Code extension is not published to the
  Marketplace, and live VS Code behaviour is not claimed as
  tested beyond the manifest/wiring gates.
- The WASM target compiles the whole language, with stated
  bounds: arena-owned values (copy out before an arena reset
  that reclaims them), clone nesting
  capped at 8192, user recursion bounded by the host stack
  (overflow traps), `i64::MIN / -1` traps where ARM64 native
  wraps, a fixed hash seed (crafted keys degrade toward
  quadratic), over-500-parameter and over-50000-local functions
  refused by name, and a WebAssembly 2.0 host required.
- `grass doc` extraction is lexical: signatures as written and
  the `#` comment block above a function. It does not evaluate,
  typecheck beyond loading, or run anything.

## Evidence limits

- Phone verification is scoped per version and claimed only from
  the phone's own output. A green CI run is execution proof for
  the pushed tree; it does not prove the phone build.
- The harness bound is stated in
  [harness/README.md](https://github.com/ZyeL13/grass/blob/main/harness/README.md): known gaps include
  no poison oracle, thin string-lifetime coverage, and no
  HTTP/file/env/module multi-file shapes in the harness itself
  (multi-file behaviour is covered by compiler integration
  tests). `exec` is host-dependent and outside the harness
  bound.
- CodeQL is advisory: alerts land in the Security tab for
  triage, and the badge says the scan ran, not that it found
  nothing. `cargo audit` failing is what fails the security
  workflow.
- Bench numbers are machine-dependent and were corrected once
  already when they did not reproduce under interleaved
  measurement. Treat any single multiplier in the records as
  history, not a promise.

If a limit here blocks something you need, that is useful
information about Grass, not a documentation bug. The roadmap
records what was rejected and why, so the same argument does not
have to be re-run from scratch.
