# Grass

[![CI](https://github.com/ZyeL13/grass/actions/workflows/ci.yml/badge.svg)](https://github.com/ZyeL13/grass/actions/workflows/ci.yml)
[![Security](https://github.com/ZyeL13/grass/actions/workflows/security.yml/badge.svg)](https://github.com/ZyeL13/grass/actions/workflows/security.yml)

> **Memory safe. Developer sane. Touch grass.**

Every push to `main` runs the full suite (`./scripts/test.sh`:
Rust tests, Go tests, proof harness) on GitHub Actions, in a
clean environment that is neither the author's VM nor phone.
The badge above is the current verdict; the run logs are the
execution proof an auditor can check without re-running
anything locally. A separate security workflow
(`.github/workflows/security.yml`) runs CodeQL over the Rust,
Go, embedded C runtimes, and workflow files, plus
`cargo audit` over the locked Rust dependencies, on every
push and weekly — so a newly published advisory fails even
against unchanged code. CodeQL alerts themselves land in the
Security tab for triage; the badge says the scan ran, not
that it found nothing.

Grass is a compiled scripting language for automation that runs
where you actually are: on your phone. It is built, tested, and
debugged first-class in Termux on Android — no root, no Docker, no
laptop required — and it compiles to a native executable, not a
script handed to an interpreter you have to keep alive.

It is also built for a second author: an AI agent. When an agent
writes the code, the compiler is the last thing standing between a
plausible-looking program and a memory bug nobody reviewed. So
Grass's first rule is that **the compiler must be trustworthy
before an agent is given the ability to run what it generates.**
Everything else — the syntax, the ownership model, the refusals
below — follows from that.

That makes Grass **fast for AI agents** in the specific sense
that matters here: a short, checkable loop between drafting a
program and knowing whether it is safe to run. No type
annotations to invent, diagnostics that name the file, line,
column, and fix, error values instead of exits for the outside
world, `grass test` skipping unchanged passes by content hash
(v3.15), cached C runtime objects so recompiles do not repay
the same `cc` work (v3.26), and read-only `grassc diagnose`
behind LSP-lite for editor feedback without codegen or
execution (v3.17). This is a secondary positioning, not a
speed crown: Grass does not claim to be the fastest language
for agents, ships no comparative benchmark against other
agent-first languages, and will not trade the trust rule above
for a shorter loop. Fast means fewer unverified steps, not
fewer checks.

```grass
fn main() {
    r := http_get("https://example.com/")
    if is_error(r) {
        print(error_message(r))
    } else {
        print(json_as_int(json_get(r, "status")))
    }
}
```

That is a whole program. No annotations, no build
file; split across local files with `import "lib.grass"`
when it grows (v3.8, see `examples/modules/`), or namespace
them with `import "lib.grass" as lib` and `lib.fn(...)`
(v3.24, see `examples/modules-namespaced/`). Fetching is https-only with certificate verification that
cannot be switched off, a network failure comes back as a value
your program can retry on instead of an exit, and the result is a
JSON value you take apart explicitly. (Needs the system OpenSSL at
link time; on Termux: `pkg install openssl ca-certificates`. See
`examples/http.grass`.)

Current version: **v1.4.0**. The public release line restarted at
v1.0.0 (§105); v1.1.0 replaced the WASM bump allocator with a
free-list allocator + arena watermarks (§106), v1.2.0 added
the math builtins (§107), v1.3.0 added the WASM FFI (§108),
v1.3.1 closes the release/FFI/env-gate audit findings
(§109), and v1.3.2 closes the remaining cache-plant,
empty-pin, and env-gate attribute/alias/glob/raw-ident
findings (§110), and v1.3.3 closes the decoy-enum glob
MEDIUM plus the publish-gate/sparse-cache/TOCTOU LOWs
(§111), and v1.4.0 adds the explicit-seed deterministic
RNG with a native/WASM golden replay contract (§112).
Repo:
https://github.com/ZyeL13/grass — run it with `npx grass-lang`,
clone it and `./scripts/build-termux.sh` (phone), or
`./scripts/test.sh` (tests).

**Documentation:** the structured guide lives in
[`docs/`](docs/README.md) — [getting started](docs/getting-started.md),
[language guide](docs/language-guide.md),
[automation guide](docs/automation-guide.md),
[examples](docs/examples.md),
[CLI](docs/reference/cli.md) / [builtin](docs/reference/builtins.md) /
[grammar](docs/reference/grammar.md) reference,
[tooling](docs/tooling.md), [honest limits](docs/limits.md), and
[architecture and evidence](docs/architecture.md). This README
stays the front page and the long-form record; `docs/` organises
the same material by what a reader is trying to do.

**v1.0.0 declares the current surface stable and usable.** It is
the v3.29.5 development surface renumbered for the first public
release line: grammar, builtin signatures, and semantics are
unchanged by the renumbering. Programs written against v1.0.0 keep
compiling and meaning the same thing across the 1.x line, and any
breaking change ships only as a new major version. Additions (new
builtins, new syntax) may land in minor versions. The honest
limits below are unchanged by this declaration — stable means
the surface stops moving under you, not that the limits vanished.

## Why Grass exists

Automation usually assumes a desk: a laptop, a package manager, a
runtime, a network you control. Grass assumes a phone in a pocket,
a terminal, and work that still needs doing — checking an endpoint,
transforming some JSON, running a small job on a schedule, letting
an agent draft a script you can actually trust enough to run.

Three commitments shape the language:

- **A language that asks before it assumes.** Where a decision
  genuinely belongs to the programmer, Grass surfaces it instead of
  guessing. Where it can decide safely on your behalf, it may —
  but it may not hide the cost of the decision. And a human
  confirmation is never a substitute for a memory-safety proof:
  clicking "yes" does not make an unsound program sound.
- **The foundation is proven, not promised.** Grass grew by audit:
  independent reviewers attacked each version, findings were fixed
  at the mechanism level rather than patched per-trigger, and the
  claims in this README are bounded by what the test suite and the
  proof harness actually check. Exhaustive-to-a-bound, stated as
  such — never dressed up as formal proof.
- **The phone is not a port.** Android/Termux (AArch64, Bionic
  libc) is a first-class target, not an afterthought. If Grass
  cannot be built, used, and debugged from a mobile terminal, that
  is a bug in Grass.

The feel, in one line: the simplicity of a scripting language,
explicit and predictable semantics, safety guarantees in the spirit
of — not equivalent to — Rust's, and lightweight native execution.
Braces, not indentation. No type annotations; the compiler infers.
No garbage collector; ownership is exact reference counting.

## A tour

### Functions infer their types

```grass
fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }

fn main() {
    print(fib(10))   # 55
}
```

Functions carry no type annotations. A parameter's type is pinned
by the body and by the call sites — `x * x` forces `x` to be a
number, `f(42)` forces `f`'s parameter to be a number. A parameter
nothing constrains stays flexible: `fn id(x) => x` works with a
number, a string, or true/false, and each call's type comes from
its own argument. What the body pins down, every call must respect
— `square("a")` is a compile error pointing at the call, not a
crash at runtime. Block-bodied functions (`fn name(params) { ...
return expr }`) sit alongside the one-line `=>` form; every path
must return (checked), parameters are mutable, and recursion,
mutual recursion, and forward references all work.

### Immutable by default

```grass
fn main() {
    let c = 42
    c = 43   # error: cannot assign to 'c': it is immutable
}
```

`let x = ...` cannot be assigned to afterwards; `let mut x = ...`
can; `x := ...` is the shorthand for `let mut`. The error points at
the exact assignment, with the source line and a caret under the
column. Diagnostics always name the variable or operator involved.

### Arrays and maps

```grass
fn sum_from(a, i) => if i >= len(a) { 0 } else { a[i] + sum_from(a, i + 1) }

fn main() {
    a := [5, 2, 8, 1]
    print(a)              # [5, 2, 8, 1]
    print(sum_from(a, 0)) # 16
    a[0] = 99
    print(a)              # [99, 2, 8, 1]
}
```

Arrays are homogeneous and heap-allocated, nested arrays included.
Indexing is bounds-checked: an out-of-range index prints
`grass: index 5 out of bounds (array length 3)` to stderr and exits 1 (fatal runtime messages never pollute stdout, v3.3.1; `print` flushes after each line and fatal paths flush stdout before stderr, so a merged `2>&1` pipe keeps earlier output ahead of the fatal, v3.4.0) — it
never reads arbitrary memory. `push(a, v)` returns a grown array
(write `a = push(a, v)`; the original is untouched, elements are
shared). Arrays carry a capacity word: a copy allocates double
the new length, and when the refcount proves the block has no
other observer (`a = push(a, v)` with no alias, or pushing onto
a fresh owned value) the append happens in place in the spare
capacity. Building by repeated `a = push(a, v)` is therefore
amortized O(1) per append (v3.9.0, CP4, measured in
BUILD-REPORT §66); pushing onto a shared/aliased array still
copies O(n) words per push, because the alias must not see the
append — stated here rather than hidden. Capacity is at most
about twice the length. `for x in a`
walks an array, `break`/`continue` work in both loops, and
`&&`/`||` short-circuit.

Maps have string keys and one homogeneous value type per map,
inferred like arrays:

```grass
fn main() {
    scores := {"ana": 10, "budi": 7}
    scores["citra"] = 12
    print(scores)              # {"ana": 10, "budi": 7, "citra": 12}
    print(has(scores, "citra")) # true
    for name in scores {
        print(name)            # ana, budi, citra — insertion order
    }
}
```

Mixed value types are a compile error that says so — heterogeneous
data is the JSON value type below. The empty map `{}` takes its
value type from context, like `[]`. Keys are any string expression,
not only literals. A missing key prints
`grass: key not found: "ana"` and exits 1, like an out-of-bounds
index. `len(m)` counts entries; `has(m, "ana")` tests a key and
`del(m, "ana")` removes one, returning whether it existed. Entries
keep **insertion order**: updating keeps position,
delete-then-reinsert appends, a duplicate literal key updates in
place. Lookup, insert, update, and `has` are a linear scan below
16 entries and use a **seeded-hash index** over the entry
positions at or above 16 (v3.9.0, CP4, the JSON runtime's
design: per-process seed from `/dev/urandom`, open addressing,
grown before load passes 0.7) — average O(1), worst case still
O(n) under collisions, and the seed keeps externally supplied
keys from being precomputed into one bucket. `del` shifts later
entries left and rebuilds the index, so delete stays O(n),
stated plainly. Iteration order never changes: the index stores
positions, the entries stay insertion-ordered. Keys are copied into
map-owned storage on insert, so a key built from a variable or a
loop never dangles. See `examples/maps.grass`.

### Sharing is the semantics

```grass
fn main() {
    a := [1, 2, 3]
    b := a
    b[0] = 9
    print(a)   # [9, 2, 3] — b shares a; the write is visible
}
```

`b := a` *shares* the array or map. Both names stay usable, a write
through one is visible through the other, and there are no moves
and no use-after-move errors. Passing a container to a function,
storing a call result, taking an element out of a container —
all share, all alias truthfully. When the last reference goes
away, the block is freed, recursively for nested containers.
Numbers, strings, and booleans copy freely.

This is **reference counting**, and it is exact: the invariant is
**refcount equals live references** (variable slots + container
elements/values + temporaries + in-flight arguments/returns),
freed exactly at zero. Reference cycles cannot be constructed —
the type checker's occurs check rejects infinite types (`a[0] = a`
is a type error) — so counting needs no cycle collector. Costs,
stated not hidden: a 4-word header per array block
(refcount, length, shape, capacity; spare capacity up to about
the length again), a hash index allocation on maps with at
least 16 entries,
retain/release instructions at stores, and one extra tag word in
flight for polymorphic values only.

Grass did not start here. Earlier versions tracked ownership
provenance and *asked* the programmer about ambiguous cases (the
v0.7 Interactive Compiler dialog). Seven consecutive independent
audits rejected that model: every fix closed its headline shapes
and a HIGH remained one boundary deeper. The foundation audit
(`OWNERSHIP-FOUNDATION.md`) concluded the invariant could not be
maintained through local annotations, so v2.0.0 replaced the
ownership model — not the grammar — with counting. The dialog
retired with the ambiguity it asked about: `--interactive`,
`--strict`, and `grass.policy` are accepted and validated but
inert. That is a real loss of a signature feature, stated plainly;
what it bought is an invariant that fits in one sentence and can
be checked exhaustively to a bound. "Asks before it assumes" now
belongs to decisions that genuinely belong to the user, not to
ownership guesses the compiler should never have needed.

Immutability is binding-level, not value-level: an alias can still
mutate a shared array or map, and the write is visible through the
immutable name. Sharing is the semantics, stated plainly. See
`examples/ownership.grass` and `examples/dialog.grass`.

When independence is what you want, `clone(x)` (v3.16) deep-copies
an array, a map, or a JSON value: no part of the copy aliases the
original, so mutating the copy never touches the original. Sharing
*inside* the value is preserved — a child shared twice in the
original is one shared child in the copy, not two — so a value
built by repeated self-store (a DAG, never a cycle) clones in time
linear in its distinct blocks, never expanded into a tree. The
copy keeps the original's capacity, so its `push`/insert cost
profile matches. Numbers, strings, and bools already copy freely,
so cloning one is a compile error naming why; a polymorphic helper
(`fn dup(x) => clone(x)`) clones containers and passes scalars
through. The cost is stated: one fresh block per distinct block in
the value, plus a temporary memo table freed when the clone
returns. See `examples/clone.grass`.

### Floats, explicitly (v3.10, CP5)

```grass
fn average(xs) {
    total := 0.0
    for x in xs { total = total + x }
    return total / to_float(len(xs))
}

fn main() {
    prices := [1.5, 2.25, 0.75]
    print(prices)              # [1.5, 2.25, 0.75]
    print(average(prices))     # 1.5
    print(0.1 + 0.2)           # 0.30000000000000004
    print(1.0 / 0.0)           # inf
}
```

Grass has two numeric types: 64-bit **integers** (`42`) and
IEEE-754 **floats** (`1.5`, `1e3`, `1.5e-3` — a fraction
and/or an exponent; `1.` and `.5` are clean errors naming
the fix, and a literal that overflows f64, like `1e999`, is
rejected rather than rounded to infinity; underflow to a
subnormal or zero is accepted). Arithmetic (`+ - * / %`),
comparisons, and unary `-` work on two floats, with IEEE
semantics stated plainly: division by zero is `inf`/`-inf`/
`nan`, never a trap; every NaN comparison is false except
`!=`; `-0.0 == 0.0`; `%` is the truncated remainder with
the sign of the dividend (`-5.5 % 2.0` is `-1.5`), matching
integer `%`. Arrays and maps hold floats homogeneously,
like any other element type.

**Integers and floats never mix implicitly.** `1 + 1.5`,
`[1.5, 2]`, and a float array index are compile errors that
name the explicit conversions: `to_float(n)` (round to
nearest; integers above 2^53 may lose precision) and
`float_to_int(x)` (truncate toward zero, saturating: NaN
becomes 0, overflow becomes the i64 bound). No silent
precision loss, no silent truncation — the conversion is
the programmer's decision, written down. Inference follows
the same rule: an unpinned numeric function (`fn f(x) =>
x + x`) stays an integer function, so `f(1.5)` is the mixing
error; pin a float with a float literal (`x * 2.0`,
`x + 0.0`) or a conversion. A polymorphic comparison
instantiated at float (`fn eq(a, b) => a == b` called with
floats) is refused, because the polymorphic word compare
is not IEEE equality — compare where both sides are known
floats.

Printing is **deterministic shortest round-trip**: the
shortest decimal that parses back to the identical f64,
in fixed notation for ordinary magnitudes and scientific
outside them — `2.0`, `100.0`, `0.0001`, `1e+16`, `1e-05`,
`inf`, `-inf`, `nan`. The same format is used for array/map
elements and JSON stringify, so a float always reads as a
float. Float arithmetic, comparisons, and conversions are
native generated code; only printing a float and float `%`
link a small embedded C runtime (`float_runtime.c`, plus
`-lm` for `fmod`), the same pay-only-for-what-you-use rule
as the JSON/HTTP/sys runtimes. See `examples/floats.grass`.
Since v1.2.0 the math builtins live here too: `pow`, `sqrt`,
`log` (natural), `exp`, `floor`, `ceil`, `round` (half away
from zero), `abs`, `min`, `max` (same-type int or float;
mixing is a compile error), `sin`, `cos`, `tan`, `atan2`, and
the float constants `PI`/`E`. Native is libm, WASM is f64
instructions plus host `Math.*`; sqrt/floor/ceil/round/abs/
min/max are exact on both targets, transcendentals are within
a few ulp and not guaranteed bit-identical across targets.
NaN/Infinity follow IEEE/libm, never a clean exit. See
`examples/math.grass` and BUILD-REPORT §107.

### JSON is a value, not a string trick

```grass
fn main() {
    v := json_parse("{\"name\": \"zyel\", \"age\": 30}")
    print(json_as_string(json_get(v, "name")))  # zyel
    print(json_as_int(json_get(v, "age")) + 1)  # 31
    print(v)  # {"name":"zyel","age":30}
}
```

JSON is one dynamic type, created by `json_parse(string)`, by the
constructors below, or by the host builtins (HTTP, file, stdin,
`to_int`), and consumed through keyword accessors: `json_stringify(v)`,
`json_kind(v)` (`"null"`/`"bool"`/`"int"`/`"float"`/`"string"`/
`"array"`/`"object"`), `json_get(v, "key")`, `json_at(v, i)`,
`json_len(v)`, `json_has(v, "key")`, `json_as_int` /
`json_as_float` / `json_as_string` / `json_as_bool`, and
`json_is_null(v)`. `print(v)` prints the
compact stringify form. Mixing a JSON value with numbers, strings,
arrays, or maps is a compile error naming the fix; extraction is
always explicit.

Numbers keep their kind: no fraction/exponent is a **64-bit
integer**, a fraction or exponent is a distinct **float**
kind (v3.10, CP5), so `2` and `2.0` are different values and
`json_stringify` round-trips each kind (`2` stays `2`, `2.0`
stays `2.0`, `1e3` stringifies as `1000.0`). The accessors
are strict by kind: `json_as_int` on a float and
`json_as_float` on an int are clean runtime errors naming
the explicit fix (`json_as_float(v)` then `float_to_int(...)`,
or `to_float(json_as_int(v))`) — converting silently would
truncate or lose precision. An integer beyond i64 and a
float overflowing f64 (`1e999`) are clean parse errors,
never a silent conversion or infinity. Parse errors carry the byte position; nesting is limited to
128 (clean error, no stack overflow on adversarial input);
duplicate object keys are last-wins keeping the first position;
`\u` escapes including surrogate pairs decode to UTF-8; `\u0000`
is rejected (Grass strings cannot hold NUL); invalid UTF-8 is a
clean parse error, so external input cannot smuggle invalid bytes
through. Object parse and lookup are hash-indexed (~linear average
case, per-process randomized seed). Wrong-kind access, a missing
key, and an out-of-range index are clean runtime errors with exit
1, never a crash. JSON values are reference-counted trees — cycles
impossible — and a child taken with `json_get`/`json_at` stays
valid after its parent is reassigned. See `examples/json.grass`.

Construction (v3.7, CP2; `json_from_float` v3.10, CP5;
`json_del` v3.16) is ten keyword builtins:
`json_obj()` / `json_arr()` / `json_null()` for the empty and
null values, `json_from_string(s)` / `json_from_int(n)` /
`json_from_float(x)` / `json_from_bool(b)` for leaves
(`json_from_float` refuses a non-finite float — JSON has no
inf/nan — with a clean error; the explicit inverse of
`json_as_*`), `json_set(obj, "key", val)` /
`json_push(arr, val)` to build up objects and arrays, and
`json_del(obj, "key")` to remove an object entry:

```grass
fn main() {
    o := json_set(json_obj(), "name", json_from_string("zyel"))
    o = json_set(o, "tags", json_push(json_arr(), json_null()))
    print(o)  # {"name":"zyel","tags":[null]}
}
```

`json_set`/`json_push`/`json_del` are **functional, like
`push`**: each returns a shallow copy of the base, so the base
and every alias of it are unchanged — reassign the result to
keep it (`o = json_set(o, ...)`). Setting an existing key
replaces its value and keeps its position; a new key is
appended. `json_del` removes the entry and keeps the order of
the rest; deleting a missing key is still a copy, never an
error. There is no in-place mutation and no array-element
deletion builtin: alias-visible writes would let a value store
itself and form exactly the cycle reference counting cannot
reclaim, while the copy makes that a DAG (the old value as a
child of the copy).
Nested updates rebuild the path explicitly:
`json_set(o, "inner", json_set(json_get(o, "inner"), "n", v))`.
Bounds match the existing JSON limits: the result depth (edges
to the deepest leaf; a leaf or empty branch is 0) is capped at
128, the same limit `json_parse` enforces, and a constructed
string leaf or `json_set`/`json_del` key is capped at 16 MiB
like other string results (exactly the cap succeeds). Over
either bound, or `json_set`/`json_del` on a non-object /
`json_push` on a non-array, is
a clean runtime error with exit 1 naming the builtin, never a
crash. There is no element/entry count cap, matching
`json_parse`, array `push`, and map insert; each copy is
O(children), so building by repeated `json_push`/`json_set` is
O(n^2) in the final size, stated plainly — JSON values have no
capacity/reuse path like array `push` (CP4), because a JSON
child can be stored into its own ancestor and only the copy
keeps that a DAG.

### HTTP that refuses to be unsafe

`http_get(url)`, `http_post_json(url, body)`, and the header forms
`http_get_h(url, headers)` / `http_post_json_h(url, body, headers)`
(headers a map of strings) return a **JSON
value**: success is `{"status": 200, "body": "..."}`, any
network/protocol failure is `{"error": "..."}` and the program
keeps running — an agent script must be able to retry; network
failure never exits. A non-2xx status is a server answer, not an
error.

- **HTTPS only.** Plain `http://` is an error value, and an
  https→http redirect downgrade is refused.
- **Certificate verification is always on** (system CA bundle,
  hostname checked, SNI sent, TLS 1.2 minimum) and **cannot be
  disabled from Grass** — no insecure flag. Custom headers are
  validated before connecting (at most 64, 16 KiB total, token
  names, no CR/LF/control in values, framing headers Grass sets
  itself refused) and their values are never echoed into errors;
  on a redirect to a different origin (host or port) the
  `Authorization` and `Proxy-Authorization` headers are
  stripped. Other credential headers (`X-Api-Key` and friends)
  are **not** stripped — Grass cannot know which custom header
  carries your secret, so do not send one to a URL that may
  redirect cross-origin. Trust anchors come from OpenSSL's default verify paths
  (honoring `SSL_CERT_FILE`/`SSL_CERT_DIR` and OpenSSL config),
  unioned with `$PREFIX/etc/tls/cert.pem` on Termux: the
  environment can add or redirect anchors — the standard OpenSSL
  surface — but cannot disable verification, Grass code cannot set
  environment variables, and empty/garbage anchor sources fail
  closed.
- **Hard bounds:** 30s total deadline across DNS/connect/TLS and
  all redirects (DNS itself is bounded by the resolver's own
  timeouts; the deadline is checked after it), 4 MiB response
  body cap, 64 KiB header cap (status line, interim 1xx blocks,
  headers, and trailers counted together, per response), at most
  5 redirects
  (301/302/303 turn a POST into a GET; 307/308 preserve method and
  body; relative `Location` is resolved; non-https redirect
  schemes rejected, never fetched as a relative path).
- Chunked and Content-Length bodies, strict response parsing
  (HTTP/1.0 or 1.1 status line; one numeric Content-Length,
  differing duplicates rejected; Transfer-Encoding only as the
  single token `chunked`, transfer parameters validated; chunk
  sizes hex with optional extensions, no trailing junk; scheme
  case-insensitive; NUL bytes and whitespace-before-colon in
  header lines rejected; Content-Length accumulation bounded
  before multiply, so no wraparound). A
  non-identity `Content-Encoding` (we never ask for gzip) is an
  error value.
- The body must be valid UTF-8 text without NUL bytes, so binary
  bodies are an error value naming the limit, never smuggled
  bytes. The body string is owned by the returned JSON tree and
  freed with it, **not interned**: a fetch loop does not grow the
  intern table.

HTTP here is read-only by nature; anything that signs or sends a
transaction stays behind the caller's preview + explicit yes.
See `examples/http.grass`.

### The usable pack: args, env, files, strings

Automation needs the outside world, with the same discipline —
bounds stated, failure as a value, secrets never echoed:

```grass
fn main() {
    key := env("API_KEY")
    r := http_get_h("https://api.example.com/v1/status", {"Authorization": concat("Bearer ", key)})
    w := write_file("state.json", json_stringify(r))
    print(args())
}
```

- `args()` — program arguments (no program name) as a fresh array
  of strings on every call; mutating it affects nothing else. A
  non-UTF-8 argument reads as `""`.
- `env(name)` — the environment variable, or `""` when unset or
  when its value is not valid UTF-8.
  Grass code cannot set environment variables, and no error
  message ever echoes a path, file content, or env value.
- `read_file(path)` — `{"ok": true, "content": "..."}` or
  `{"error": "..."}`, never an exit. At most 4 MiB (larger is an
  error, not a truncation); content must be valid UTF-8 without
  NUL bytes. The content lives in the JSON tree, not the intern
  table, so a read loop does not grow it. A non-regular target
  (FIFO, device, directory) is an error value — a FIFO read
  never blocks forever. A kept result pins its 4 MiB buffer
  until the tree is released.
- `write_file(path, content)` — `{"ok": true}` or `{"error": ...}`,
  at most 16 MiB, **atomic**: temp file in the same directory,
  fsync, rename — a crash mid-write leaves the old state intact.
  An existing regular file's permissions are preserved; a new
  file is 0600. The rename replaces a symlink itself rather
  than following it (at 0600, never inheriting the target's
  mode), and an existing non-regular target (FIFO, device,
  directory) is refused with an error value — a rename never
  replaces a device node. Atomic rename breaks hardlinks and
  drops xattrs/setuid bits; directory fsync is best-effort, so
  power-loss durability of the rename itself is not guaranteed;
  a SIGKILL mid-write can leave the temp file behind. There is
  no path sandbox: the program runs with your own permissions,
  like the shell that launched it.
- `sleep_ms(n)` — clamps to 0..=60000 per call, returns the
  clamped value.
- `concat(a, b)` (result over 16 MiB is a clean exit with a
  message — a string has no error-value channel, which also
  means the `write_file` 16 MiB cap is only reachable via
  file/HTTP-sourced content; building a string by repeated
  concat in a loop is still O(n²) in total length — each call
  copies and hashes the whole result and interns it, and the
  intermediates stay interned; CP4 removed one of the two
  full-length copies, a constant factor, not the quadratic),
  `contains`,
  `starts_with`, `trim` (ASCII whitespace), and `to_int(s)` —
  `{"ok": true, "value": n}` or `{"error": ...}`; surrounding
  whitespace and a sign are allowed, fractions and out-of-range
  values are error values, never truncation or wraparound.
- String results (`env`, `concat`, `trim`, `args` elements,
  `substring`, `replace`, `path_join`, `format_ms`,
  `error_message`) are interned, bounded by the distinct
  strings the program produces — the same stated trade-off
  as `json_as_string`.

- `exit_code(n)` (v3.2) — the one explicit exit: clamps to
  0..=255, flushes output, never returns. Every other failure
  stays an error value; a CLI script decides here, in the open,
  that it is done, so cron and shell pipelines can see failure.
- `eprint(s)` (v3.2) — one line to stderr, returns `len(s)`.
  Errors and usage belong on stderr; stdout stays the program's
  actual output.
- `now_ms()` (v3.2) — wall-clock epoch milliseconds for
  timestamps and coarse elapsed checks. A wall clock can step
  backwards; it is not a monotonic guarantee.
- `to_string(n)` (v3.2) — decimal text, the missing half of
  `to_int`: a status code or count can enter a summary line or
  a state file.
- `split(s, sep)` / `join(parts, sep)` (v3.2) — pieces as a
  fresh array of interned strings (`"a,,b"` keeps the empty
  piece; `""` splits to one empty piece), joined back into one
  interned string. An empty separator, over 1,000,000 pieces,
  a piece over 16 MiB, or a join over 16 MiB is a clean exit
  with a message, the same no-error-channel rule as `concat`.
- `list_dir(path)` (v3.2) — `{"ok": true, "entries": [...]}`
  with names sorted bytewise (deterministic, unlike raw
  directory order), `.`/`..` excluded, names only. Missing or
  not a directory, over 10,000 entries, or a non-UTF-8 name is
  an error value, never an exit. Names live in the JSON tree,
  not the intern table.
- `substring(s, start, end)` (v3.4) — byte indices (the unit
  `len(s)` counts), end exclusive, both clamped to
  `[0, len(s)]`; `start >= end` after clamping is `""`. A
  boundary inside a multi-byte UTF-8 character is a clean
  exit with a message naming `substring`, never a silently
  split sequence. A result over 16 MiB is the same clean
  exit (v3.5, every branch). Interned.
- `replace(s, from, to)` (v3.4) — every non-overlapping
  occurrence, left to right (`replace("aaa", "aa", "b")` is
  `"ba"`). An empty `from`, or a result over 16 MiB — the
  no-match branch included (v3.5) — is a clean exit with a
  message, the `concat` rule. Interned.
- `path_join(a, b)` (v3.4) — join with exactly one `/`: an
  absolute `b` (starts with `/`) replaces `a`, an empty side
  returns the other unchanged, trailing slashes on `a`
  collapse into the join slash (`path_join("/", "x")` is
  `"/x"`). No other normalization — `.`/`..` pass through.
  Over 16 MiB on any branch (empty/absolute included, v3.5)
  is a clean exit, the `concat` rule. Interned.
- `file_exists(path)` (v3.4) — `true` when `stat` succeeds
  (file or directory; symlinks followed, so a dangling link
  is `false`). Empty path and any stat failure are `false`.
- `mkdir(path)` (v3.4) — `{"ok": true}` or `{"error": ...}`,
  single level (the parent must exist; no `-p`), mode 0777
  before umask. An existing directory is `ok` (idempotent,
  so a setup script can run twice); an existing file is an
  error value. Error messages never echo the path.
- `remove_file(path)` (v3.4) — `{"ok": true}` or
  `{"error": ...}`. Refuses directories with an error
  value, directory untouched (a symlink to a directory
  removes the link itself, like `rm`). Missing is an error
  value, not silently ok.
- `append_file(path, content)` (v3.5) — `{"ok": true}` or
  `{"error": ...}`, the log-line half of `write_file`:
  appends with `O_APPEND`, fsyncs, content at most 16 MiB.
  A new file is created 0600; an existing regular file
  keeps its permissions. An existing non-regular target
  is refused, and a symlink is refused outright (unlike
  `write_file`, which replaces the link): append has no
  atomic-replace form, so following a planted link could
  redirect log lines into a file the script never named.
  Empty path is an error value; messages never echo path
  or content. Append is **not atomic**: a write/fsync
  failure returns an error value, but some or all of the
  content may already be appended. Empty content still
  creates the file (like shell `>>`).
- `read_stdin()` (v3.5) — `{"ok": true, "content": "..."}`
  or `{"error": ...}`: reads **all** of stdin until EOF
  (on a terminal it waits for Ctrl-D; it is not a line
  reader), at most 4 MiB — more is an error, never a
  truncation. Content must be valid UTF-8 without NUL
  bytes. It lives in the JSON tree, not the intern table.
  A second call after EOF reads `""`.
- `format_ms(ms)` (v3.5) — epoch milliseconds as ISO-8601
  UTC, `YYYY-MM-DDTHH:MM:SS.mmmZ`, interned: the readable
  half of `now_ms()` for log lines. Proleptic Gregorian
  (year 0000 exists); a year outside 0000–9999 is a clean
  exit naming `format_ms`, never a clamp.

### Running other programs (v3.14)

- `exec(cmd, args)` — run a program by **argv array**, never
  through a shell: `exec("git", ["status", "--short"])`.
  There is no shell-string form — `exec("git status")` is a
  parse error and `exec("git", "status")` is a type error
  naming the array — so metacharacters in `cmd`/`args`
  (`;`, `|`, `$(...)`, globs, quotes) are literal bytes
  handed to the program, not syntax. `cmd` with a slash is
  a path; without one, `execvp` searches `PATH` (stated,
  not hidden). The child inherits the environment and
  working directory (Grass cannot set either), reads stdin
  from `/dev/null`, and starts with the usual termination
  signals reset to default. The result is a JSON value:
  `{"ok": true, "code": n, "stdout": s, "stderr": s}` when
  the program ran — a nonzero code is data, not an error,
  and death by signal reports `128 + signal` — or
  `{"error": ...}` when it could not run or be captured:
  empty command, spawn failure (errno named, the command
  never echoed), timeout, output over cap, non-UTF-8
  output. Failure is a value, never an exit, and
  `is_error`/`expect_ok` work on it like every other
  error value. Bounds, stated: a 30-second wall deadline
  for the whole capture, after which the child and its
  descendants (a `/proc` parent scan) are killed and the
  child reaped. The child stays in the Grass program's
  process group, so watch/REPL/test group kills reach it
  (v3.25.1; it used to get its own group and escape them,
  orphaned), and on Linux/Termux it dies with the program
  via `PR_SET_PDEATHSIG` even under a targeted kill. A
  grandchild that calls `setsid`/`setpgid` escapes a group
  kill, and one that double-forks to init escapes the
  timeout scan too — stated, as with every process-group
  timeout. Stdout and stderr each capped at 4 MiB, past
  which the tree is killed and the result is an error,
  never a truncation; at most 1024 arguments and 1 MiB
  of argv bytes; output must be valid UTF-8 without NUL
  bytes (binary output is an error value). Captured
  strings live in the JSON tree, not interned. There is
  no sandbox — the child runs with your own permissions,
  the same stated rule as `write_file` — but the power is
  explicit in the source, one argv array at a time, where
  a reader can see exactly what will run. See
  `examples/exec.grass`.

### Error values get context (v3.6, CP1)

Failure is already a value — `{"error": "msg"}` from HTTP,
file, stdin, and `to_int` — but checking it used to take
`json_has(r, "error")` plus `json_as_string(json_get(r,
"error"))` at every call site, and adding context meant
string surgery by hand. Four keyword builtins work over
that existing shape; no new syntax, no new type:

- `is_error(v)` — true exactly when `v` is an object whose
  `"error"` entry is a string. Extra entries do not
  disqualify it; a non-object, a missing key, or a
  non-string `"error"` entry (`{"error": 1}`) is not an
  error value.
- `error_message(v)` — the message, or `""` when `v` is
  not an error value. Interned, like `json_as_string`.
- `with_context(v, ctx)` — when `v` is an error value and
  `ctx` is non-empty, a **new** `{"error": "ctx: msg"}`
  (extra entries of the original are not carried over; the
  original is unchanged). Otherwise `v` passes through
  unchanged. Chaining nests outermost-first:
  `with_context(with_context(e, "inner"), "outer")` is
  `{"error": "outer: inner: msg"}`. The constructed
  message is capped at 16 MiB like other string results —
  exactly the cap succeeds, over it is a clean exit naming
  `with_context`; passthrough branches construct nothing
  and are not capped.
- `expect_ok(v, ctx)` — `v` unchanged when it is not an
  error value; on an error value it flushes stdout, prints
  exactly `grass: <ctx>: <msg>` to stderr (`grass: <msg>`
  for an empty context), and exits 1. It is the one
  explicit stop in the set, for scripts that decide here,
  in the open, that they are done — propagation stays a
  value until the caller chooses this.

```grass
fn load() => with_context(read_file("config.json"), "loading config")

fn main() {
    cfg := expect_ok(load(), "monitor")
    print(json_as_string(json_get(cfg, "content")))
}
```

`examples/monitor.grass` uses `is_error`/`with_context`/
`error_message` and keeps its own `fail()` — its
`monitor: ...` message shape and exit 1 are unchanged, so
`expect_ok`'s `grass: ...` shape is deliberately not used
there.

### Testing (v3.11, CP6)

- `assert(cond, msg)` — returns `true` when `cond` holds;
  on failure flushes stdout, prints
  `grass: assertion failed at <file>:<line>: <msg>` to
  stderr (the file the assert was written in, imports
  included), and exits 1.
- `grass test [--no-cache] [file-or-dir]` — runs
  `*_test.grass` files (directory mode: non-recursive,
  sorted, at most 256 files; each test gets a 30s
  timeout and 64 KiB captured output), prints PASS/FAIL
  per file plus a summary, and exits 1 when any test
  fails. A symlinked `*_test.grass` to a regular file
  is followed and run; a broken/non-regular one is a
  loud SKIP that fails the run, never silently ignored
  (v3.12). See `examples/sample_test.grass`.
- Skip unchanged tests (v3.15, Blood-inspired): a test
  that passed is reported `CACHED` and not recompiled
  or rerun while the test file, every transitive
  import, the grass version, the `grass` and `grassc`
  binaries, the compile environment (`CC` as named
  and resolved — present-empty `CC=''` is not absent
  `CC`, v3.18.1 — `GRASS_GRASSC`, the driver/linker/
  loader variables the C toolchain consults (exact
  names plus the machinery-owned `LD_`/`GCC_`/
  `CLANG_`-style namespaces by prefix, v3.18.2), and the
  `grass.policy` beside the test), the platform, and
  the working directory are unchanged.
  Passes are recorded by sha256 closure hash in
  `.grass-test-cache.json` in the tested directory (or
  the single test file's directory); only passes are
  recorded, any failure (including a deps/closure
  failure) evicts the entry, concurrent runs merge
  their deltas under a lock (bounded wait: a stuck
  holder costs a warning, never a hung run), and a
  missing or corrupt cache reruns everything.
  `--no-cache` neither reads nor writes it. The hash
  covers source,
  not the world: a test that reads files, env, the
  network, the clock, or `exec` output belongs under
  `--no-cache`, and anyone who can write the cache can
  forge a pass, so delete it in directories that are
  not yours.
- `float_to_string(x)` — shortest-round-trip float text,
  byte-equal to `print(x)` without the newline, interned.

### Tooling (v3.12, CP7)

- `grass fmt` takes several files and directories
  (`grass fmt .` formats every `.grass` in a directory,
  non-recursive, cap 256), `--check` reports **every**
  unformatted file instead of stopping at the first,
  and `grass fmt -` formats stdin to stdout — the
  editor format-on-save hook. Unchanged files are not
  rewritten; a rewrite never follows a symlink —
  leaf, directory (trailing slash included), any
  parent component of the named path, or a symlink
  named before a `..` (`fmt sublink/../real/x.grass`
  is refused: components are judged as written, a
  following `..` does not un-name the link — format
  the real path); `--check` reads through all of
  them and its
  advice names the real file. A file the process
  cannot write under its applicable permission class
  (owner/group/other, not just the owner bit) is
  refused, not replaced through a writable directory.
  Writes are atomic (temp file +
  fsync + rename, mode preserved): a failed write
  leaves the original byte-identical and stops the
  batch (v3.13); a SIGKILL/power loss mid-write may
  leave a `.grass-tmp-*` temp file behind (the
  original is untouched until the rename lands).
  Atomic rename breaks hardlinks (other links keep
  the old content) and drops xattrs/ownership (the
  mode, setuid bits included, is preserved) — the
  same trade-off `write_file` states, here in the
  fmt section where it also applies.
- Syntax highlighting for vim and nano (the editors
  that exist in Termux) lives in `editors/` with
  install steps. Keyword lists mirror the lexer, and
  a Go test fails if either file's keyword list
  differs from the 101 lexer keywords in either
  direction (missing or stale). Since v3.23.0 the
  same directory holds a declarative VS Code
  extension (`editors/vscode/`: TextMate grammar,
  `#` comments, brackets/auto-closing/indentation,
  snippets; no `main`, no TypeScript, no
  dependencies), gated the same way plus manifest
  paths and version sync. It is not published to
  the Marketplace: package it with `vsce` or copy
  the folder into `~/.vscode/extensions/` (steps in
  `editors/vscode/README.md`). It does not wire up
  LSP-lite — VS Code needs client code for that,
  which the extension deliberately does not ship;
  a generic LSP client pointed at `grass lsp` is
  the stated route.
- LSP-lite (v3.17): `grass lsp` speaks the Language
  Server Protocol over stdio — diagnostics, hover and
  completion, nothing else advertised. The §69
  rejection reason is gone because `grassc` now has a
  read-only check mode: `grassc diagnose <file>` takes
  the entry source on stdin (an editor's unsaved
  buffer), resolves imports relative to the document
  path, lexes/parses/merges/typechecks, and prints
  JSON diagnostics — no codegen, no link, no
  execution, no file written. Go stays the shell
  (framing, lifecycle, UTF-16 position conversion);
  Rust stays the brain (every diagnostic is grassc's;
  there is no Go parser). Full-sync documents only,
  `file://` URIs only, bounds stated: 4 MiB messages,
  1 MiB documents, 32 open documents, 100 diagnostics
  per round, 128 completion items, a 15s diagnose
  deadline. Hover/completion cover the 97 lexer
  keywords/builtins (gated against the lexer both
  ways) plus symbols declared in the open document
  (bounded scan, first declaration wins, not
  scope- or type-aware; imported symbols are not
  offered, though a module alias declared in the
  document is, since v3.24). Diagnostics in an imported file publish
  under that file's URI and clear when fixed.
  Malformed framing/JSON is a clean JSON-RPC error;
  an oversize message is discarded and answered, the
  server keeps serving. Editor wiring and the exact
  rejected scope (definition/references/rename/
  formatting/code actions/workspace symbols,
  incremental sync, untitled buffers) are in
  `editors/README.md` and BUILD-REPORT §77.
- Contract verifier (v3.18): `grass verify-contract
  <preview.json>` previews a proposed EVM contract
  call offline and read-only — the last item in the
  queue. One strict JSON object (unknown/duplicate
  fields and trailing data refused; secret-looking
  fields — private key, seed, password — refused
  loudly, because this tool never handles them):
  `chain_id`, `to` (mixed-case must carry a valid
  EIP-55 checksum; the zero address is refused),
  `value_wei` (canonical decimal string, shown also
  as exact ether), `function` + `args` and/or raw
  `calldata` (when both are given they must agree
  byte-for-byte; supplied calldata is decoded
  canonical-only, padding and offsets included),
  optional `gas_limit` (checked against the
  intrinsic minimum), optional `expected_codehash`
  vs supplied `deployed_code` (compared locally;
  without the code it is stated NOT checked — there
  is no RPC). ABI subset: address, bool, uintN,
  intN, bytesN, bytes, string, one-dimensional
  arrays of static types; tuples and nested/dynamic
  arrays are refused, never guessed. Keccak-256 is
  pure Go in the CLI (standard library only), pinned
  by known vectors. The preview always prints in
  full, plain and deterministic (`--quiet` never
  suppresses a safety surface); the verdict needs
  acknowledgement — type the last 6 hex of the
  calldata hash on a terminal, or explicit `--yes`
  for scripts; a non-terminal without `--yes` is
  refused. Exit 0 acknowledged, 1 verification
  failed/refused, 2 usage. It never signs and never
  sends: no wallet, no RPC, no network code path.
  Example: `examples/contract-preview.json`
  (gated by a test). Design, threat model, bounds
  and rejected scope (signing/sending/RPC/source
  verification/wallet) in BUILD-REPORT §78.
- Local-first package registry (v3.19): a registry is
  a local directory holding a `registry.json` index
  (`{"version":1,"packages":[{"name","version",
  "path","sha256"}]}`) plus the `.grass` files it
  names. `grass list [--registry <dir>]` lists it
  (default `./registry`, or `$GRASS_REGISTRY`);
  `grass add [--registry <dir>] math@1.0.0
  [entry.grass]` resolves that exact name@version
  locally, verifies the file against the index
  sha256, and pins name, version, path (relative to
  the lock directory) and sha256 in `grass.lock`
  (lockfile version 2; `grass lock` preserves the
  pins, `grass verify` checks them). Source imports
  by name — `import "math"` or `import "math@1.0.0"`
  — and `grassc` resolves only through the nearest
  `grass.lock` pin at or above the importing file,
  verifying the hash before merging; a changed
  package file is a compile error, not a silent
  substitution. Versions are exact `x.y.z` (optional
  `-pre`/`+build`): no ranges, no `latest`, one
  pinned version per name. There is no network path:
  a URL registry is rejected and `--fetch` is parsed
  only to be rejected clearly — copy packages into a
  local registry instead. Example:
  `examples/packages/` (registry + app + pinned
  lock). Design and rejected scope in BUILD-REPORT
  §81.
- Namespace modules (v3.24): `import "lib.grass" as
  lib` (also `import "math" as m` for a pinned
  package) binds a namespace in the importing file
  only; its functions are reached as `lib.fn(...)`
  and do not enter the flat namespace, so the same
  function name in two namespaced modules and the
  entry file coexists. Inside a namespaced module,
  unqualified calls resolve to its own functions and
  its own imports per their form (flat dep, or its
  own alias); what it flat-imports is not re-exported
  through the alias. Flat imports keep their exact
  semantics: the entry file plus everything reached
  through flat imports only is one namespace,
  duplicates are errors, and transitive flat imports
  stay callable unqualified from inside that closure.
  One file reached flat, under several aliases, or
  both is one instance. An alias is not a value
  (`lib` alone, `lib.fn` without `()`, assigning to
  `lib` are clean diagnostics), unknown alias/member
  and alias collisions with a local function or
  variable name the fix, and `as` is contextual — it
  stays an ordinary identifier everywhere else, so
  the keyword count stays 81. Loading, bounds, cycle
  detection, package pins, `deps`/`lock`/`watch`
  closures and the wasm target treat aliased
  imports exactly like flat ones. Example:
  `examples/modules-namespaced/`. Design and stated
  limits in BUILD-REPORT §86.
- Visibility (v3.27): `pub fn` exports a function from
  its file. A file with any `pub fn` exports only
  those — the rest are private: callable inside the
  file, invisible to flat imports and alias members
  (`lib.helper(...)` on a private `helper` is a clean
  diagnostic naming the fix), and never colliding with
  another file's functions, so a private `helper` and
  your own `helper` coexist. An own private function
  shadows a same-named exported import inside its own
  file only; exported-vs-exported duplicates stay
  errors. A file with no `pub` at all is legacy and
  exports everything, exactly as before, so existing
  modules need no changes. `pub` is contextual like
  `as` (keyword count stays 81; `fn pub()` and a
  variable named `pub` still work), `pub fn main` is
  rejected, and `grass doc` lists only the exported
  surface of a `pub` file. Example:
  `examples/modules-namespaced/` (`math.grass` uses
  `pub`, `text.grass` stays legacy). Design in
  BUILD-REPORT §92.

See `examples/usable.grass` and `examples/monitor.grass` — a
complete CLI program (flags, config file, HTTPS call with an
env key, atomic state, summary, nonzero exit on failure) with
no Python escape hatch.

## What Grass refuses

A language's character shows in what it will not do:

- **No insecure TLS.** There is no flag, environment variable, or
  API in Grass that turns certificate verification off. If a
  server cannot prove who it is, you get an error value.
- **No silent truncation.** A JSON integer beyond i64 or a
  float beyond f64 is a parse error, not a rounded value;
  integers and floats never convert implicitly, in Grass or
  in JSON accessors. An oversized
  response or file is an error, not a partial body. A too-deep
  program is a diagnostic, not a compiler crash. Running
  other programs exists only as `exec(cmd, args)` (v3.14):
  an argv array, never a shell string — there is no form
  in which Grass parses a command line for you.
- **No hidden cost.** Repeated `a = push(a, v)` is amortized
  O(1) per append and the README says when it is not (aliased
  base: O(n) copy). Repeated `concat` in a loop is O(n²) and
  the README says so. Map lookup is average O(1) past 16
  entries, delete is O(n), and the README says so. The compiler may
  make complex decisions on your behalf; it may not hide what they
  cost.
- **No guessing at ownership.** Sharing aliases truthfully, the
  last reference frees, and the invariant is checkable. Grass
  would rather refuse a program (infinite type, mixed map values,
  JSON mixed with numbers) than compile a guess.
- **No confirmation as proof.** Asking the user is for decisions
  that are theirs. It is never a way to launder an unsound program
  into a shipped one.

## Honest limits

Stated here so nobody has to discover them in production. Each is
a clean diagnostic or a documented behavior, never a silent
miscompile:

- Watch mode (v3.22) polls and hashes: it reruns on content
  change to the entry or its imports — or on an import
  symlink being repointed (v3.25.1) — not on touch, and a
  still-running program is killed (process group, bounded
  grace, `exec()` children included) before recompiling, so
  a broken edit leaves nothing running rather than stale
  code. The program's stdin is /dev/null; see "Watch mode".
- The REPL (v3.21) replays the session: each statement chunk
  recompiles and re-runs every earlier statement, output
  suppressed but side effects repeated (file writes, HTTP,
  exec, sleep). It is an exploration tool, not a persistent
  process; see "REPL".
- The WebAssembly target (v3.20 core subset, v3.29 full
  parity) compiles the whole language: arrays, maps, JSON,
  clone, string builtins, and the host-dependent builtins
  through the `env` host contract; see "WebAssembly target"
  for the contract and the stated bounds.
- Values are 64-bit integers, f64 floats, strings, booleans,
  arrays, maps (string keys, one homogeneous value type), and
  JSON values.
  Nested containers work; printing them does not — print the
  elements/values (JSON prints in stringify form, one level for
  arrays/maps).
- No string indexing, no chained comparisons
  (`a < b < c`), no type annotations, no custom types, no NUL
  bytes in string literals. String `==`/`!=` is exact byte
  equality (v3.3.0); ordering on strings and array/map/JSON
  equality are compile errors, as is a string comparison whose
  operand type is only known at a call site.
- Integer overflow wraps silently (two's-complement i64).
  Division or remainder by zero traps at runtime (SIGILL exit 132
  on ARM64 for both `/` and `%`; on x86_64 `/` is SIGILL/132 and
  `%` is SIGFPE/136), with no Grass-level message — check the
  divisor if that matters. Lines already printed survive the
  trap (`print` flushes, v3.4.0).
- Float inference has edges, stated: an unpinned numeric
  operation defaults to integer (`fn f(x) => x + x` rejects
  `f(1.5)`; write `x + 0.0` to pin float), and a polymorphic
  comparison instantiated at float is refused (compare where
  both sides are known floats). Float printing/`%` link the
  small C float runtime + `-lm`; other float operations are
  native code with no runtime.
- Inference has edges, stated: `m["a"]`, `has`, and `del` pin an
  unproven value as a map, but `len(x)`, `for k in x`, and `c[k]`
  with neither side proven pin it as an array (no union types) —
  write `has(m, "a")` once to pin a parameter as a map before
  walking it. An unpinned `[]`/`{}` is a compile error to print.
- Mutating a map during `for` iteration is defined (live index
  walk: inserts are visited, deleting the current key skips the
  next) but don't.
- A variable declared inside a branch or loop and used after it is
  a compile error (`may not be initialized here`) — definite
  assignment is checked, because reading it could load an empty
  slot.
- Nesting is limited to 256 levels — expressions, blocks,
  `else if` chains, and flat operator/index chains counted
  together; past it the compiler reports `nested too deep` with
  the limit instead of recursing until it aborts. Type depth built
  across statements is not capped and does not need to be:
  inference shares types by reference, so deep chains and repeated
  use of deep-typed variables stay linear (measured in
  BUILD-REPORT; deep polymorphic signatures instantiate in O(1)
  within a 262,144-entry occurs-cache bound, cleared when full —
  a chain deeper than the bound re-walks, disclosed there).
- Runtime recursion is bounded by a stack budget, not a call
  count: `main` runs on a dedicated 64 MiB-stack thread and every
  function entry checks its frame against a 56 MiB budget,
  stopping with `grass: recursion too deep ...` on stderr and
  exit 1 instead of segfaulting. Small frames recurse roughly
  500,000 deep; functions with many locals trip sooner. If the
  thread cannot be created, the program runs inline under a budget
  derived from the actual host stack limit (an eighth of
  RLIMIT_STACK, capped at 7.5 MiB) and trips cleanly at every
  stack size comfortably above the platform startup floor
  (verified 512/64/32 KiB on Linux; 512/1024 KiB on the phone).
  Near the floor the outcome is nondeterministic, and below it —
  argv/env plus libc init alone exceed the stack, a floor that
  depends on the platform (Bionic's is higher than glibc's) and
  environment size — the process may not start at all, which no
  in-program guard can report. That region is outside the claim;
  the test suite probes it for consistency (5/5 trivial starts
  before a near-floor size is asserted; a deep-run death there
  re-probes and retries once, and only inconsistent probes are
  reported OUT-OF-CLAIM in the quiet gate summary — reliable
  probes with repeated death still fail the gate) instead of
  skipping silently. 512 KiB is always asserted.
  `GRASS_NO_DEDICATED_STACK=1` forces the inline path.
- Memory is reclaimed exactly when the last reference goes away,
  nested elements/values and map key copies included. The only
  ways it is not: process exit, a runtime trap (div-by-zero,
  out-of-bounds, missing key), out-of-memory itself, and the
  intern tables (one copy per distinct iterated map key and per
  distinct string returned by `json_stringify`/`json_as_string`/
  `env`/`concat`/`trim`/`args`/`substring`/`replace`/
  `path_join`/`format_ms`/`error_message`,
  bounded by distinct strings the
  program produces). JSON object hash indexes are freed with
  their node; file content and HTTP bodies live in their JSON
  tree and are freed with it, never interned.
- Not in v3.0.0: in-place JSON mutation or array-element
  deletion (`json_set`/`json_push` copy, v3.7; functional
  `json_del` for object keys landed in v3.16), package
  manager, shell exec/subprocess (argv-only `exec` landed
  in v3.14), HTTP methods beyond GET and POST-JSON, gzip
  bodies, LSP (LSP-lite landed v3.17: diagnostics/
  hover/completion only), `grass test` (landed
  v3.11), `main:` as an
  entry point (`fn main()` stays), a user-facing `clone()`
  (landed v3.16; sharing stays the default semantics),
  codegen optimisations
  (Cranelift `opt_level = none` on purpose; the compiler's own
  Cargo release profile is `opt-level = 2`).

## Install and run

### With npx / npm

```bash
npx grass-lang version
npx grass-lang run hello.grass

# Or install the `grass` command globally:
npm install -g grass-lang
grass run hello.grass
```

The npm package (`npm/`, published as `grass-lang`) is a small
dependency-free wrapper, not a second implementation. On first use
it downloads the matching `grass` + `grassc` pair from the GitHub
release for the same version, verifies the archive and both
binaries against the hashes pinned inside the npm package
itself (`pinned-hashes.json`, copied from the release before
publish, with publish gated on a complete pin set; the
release `SHA256SUMS` is a cross-check, never the sole
authority), and caches the verified pair under
`~/.cache/grass-lang/<version>/<target>`; later runs are
offline, and a cached pair is run only when both binaries
still hash to the pinned values, so a forged cache marker
cannot authenticate planted binaries.
Prebuilt targets: Linux x64, Linux arm64, Android arm64 (Termux).
Compiling a program still links through the system C compiler, so
`cc` must exist (Termux: `pkg install clang`; HTTP programs also
`pkg install openssl ca-certificates`). Building from source below
remains fully supported and is the route on any other platform.

### On Termux (phone, from source)

Grass must be buildable, usable, and debuggable from a mobile
terminal: **Android AArch64 via Termux, no root, no Docker**.
Android uses Bionic libc, not glibc, so binaries are built for
`aarch64-linux-android` and linked with the Termux C compiler.
Nothing in this repo hardcodes `/usr/bin` paths or assumes glibc.

```bash
pkg install golang rust clang python
pkg install openssl ca-certificates   # only for http_* programs
git clone https://github.com/ZyeL13/grass.git
cd grass && ./scripts/build-termux.sh
```

That script builds both binaries, installs them to `$PREFIX/bin`,
and runs Hello World. Full steps, including the phantom-process
killer and `CARGO_BUILD_JOBS=2`: [TERMUX.md](TERMUX.md).

### On Linux

```bash
# Compiler. Keep jobs low on small machines.
CARGO_BUILD_JOBS=2 cargo build --release --manifest-path compiler/Cargo.toml

# CLI.
(cd cmd/grass && go build -o grass .)

# Put grassc where grass can find it (next to the binary):
cp compiler/target/release/grassc cmd/grass/grassc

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

### The CLI

| Command | What happens |
| --- | --- |
| `grass run <file>` | Compile to a temp dir, run the binary, stream its output, exit with its exit code. No binary left behind. |
| `grass repl` | Interactive session (below): statements, bare expressions echo, `:help`/`:show`/`:clear`/`:quit`. Piped stdin works with no prompts. |
| `grass watch [--interval <ms>] <file>` | Compile and run; poll the file + transitive imports by content hash and rerun on change (below). Ctrl-C stops, exit 0. |
| `grass build <file> [-o out]` | Compile to `out` (default: file name without `.grass`). Prints `Built <path>`. |
| `grass build --target wasm32 <file> [-o out.wasm]` | Compile the whole language (below) to a WebAssembly module (default: file name with `.wasm`). |
| `grass check <file>` | Compile to a temp dir and discard it. Prints `OK: <file> compiles` or diagnostics. |
| `grass version` | Versions of `grass` and `grassc`, plus platform and compiler path. |
| `grass --help` | Welcome/identity frame, commands, grammar sketch. |
| `grass fmt [--check] <file-or-dir>...` | Conservative formatter (reindent by brace depth, trim, collapse blank lines); directories expand non-recursively, `--check` reports every unformatted file without writing, `grass fmt -` formats stdin to stdout (editor hook). |
| `grass test [--no-cache] [file-or-dir]` | Run `*_test.grass` (non-recursive, sorted, cap 256; symlinks to regular files followed, broken ones loud SKIP). PASS/FAIL/CACHED per file + summary; unchanged passes skip via `.grass-test-cache.json`. |
| `grass lock <file>` | Pin the entry file + every transitive import by sha256 in `grass.lock` next to the entry (paths relative to it). |
| `grass verify <file>` | Read-only: recompute the pins and report changed/added/removed drift vs `grass.lock` (exactly one JSON value; trailing garbage is malformed); writes, compiles and runs nothing. |
| `grass add [--registry <dir>] <name>@<version> [entry]` | Pin an exact package from a local registry index into `grass.lock` v2 (sha256 verified against the index; no network, `--fetch` rejected). |
| `grass list [--registry <dir>]` | List `name@version` entries in a local registry index (default `./registry` or `$GRASS_REGISTRY`). |
| `grass doc <file> [-o out.md]` | Markdown API docs for the file + transitive imports (below); read-only, nothing runs. |
| `grass lsp` | Language Server Protocol over stdio (LSP-lite): full-sync diagnostics from `grassc diagnose` on the unsaved buffer, hover, completion. No arguments; stdout is protocol-only. |
| `grass verify-contract [--yes] <preview.json>` | Offline, read-only preview of a proposed EVM contract call: EIP-55 target, exact value, selector/ABI/calldata agreement, codehash vs supplied code. Never signs, never sends, no wallet/RPC/network; acknowledgement is the last 6 hex of the calldata hash (or explicit `--yes`). |

**Terminal style: tree + sprout (v3.14).** Report commands
(`test`, `fmt`, `lock`, `verify`, `build`, `check`) render a
tree on a terminal under a one-per-invocation sprout header:

```text
  \ | /
 -- 🌱 --  grass 1.0.0
  / | \   growing something reliable

grass test
├─ a_test.grass ✓ 0.12s
└─ b_test.grass ✗
   └─ assertion failed at b_test.grass:2

1/2 passed · 1 failed
```

Piped output is byte-identical to the plain form (no sprout,
no ANSI, no tree glyphs) unless `--pretty` forces the styled
form — and even then ANSI color never enters a pipe.
`--quiet` suppresses header and summary and keeps failures.
`NO_COLOR` keeps the sprout and tree, drops color;
`TERM=dumb` drops the header. Styling writes only to stdout:
errors keep their current channel, byte-identical, and exit
codes never change. `grass run` renders nothing of its own —
program output is never decorated. ✓/✗ carry the meaning
without color; the sprout is double-width and the header
layout accounts for it literally.

**Terminal identity (v3.1.0).** One visual language across the
CLI, `build-termux.sh`, and `test.sh`: the `grass.` wordmark, a
plain rule, `[0x/04]` stage headers, and a calm palette (grass
green `#8FCB91`, soft sage `#B6D9A5`, muted gray `#819887`, soft
red `#E08A8A`; deep forest `#111B16` is the brand background and
is never forced on your terminal). Each command keeps its
character: help is the welcome, `run` is minimal (program output
is never decorated), `build`/`check` print one exact line,
`version` shows environment, `test.sh` is the verification
report. Color appears only on a tty and honors `NO_COLOR` and
`TERM=dumb`; piped output is plain text with identical meaning,
diagnostics are never colored, and lines fit a 360px Termux
screen. Calm, precise, trustworthy — decoration is never
information.

`run` / `build` / `check` accept `--interactive` and `--strict`
for compatibility; both are inert since v2.0.0 (one-line note), as
is a `grass.policy` file next to the source (validated, then
ignored). `grassc` lookup order: `$GRASS_GRASSC` → next to the
`grass` binary → on `PATH` → `../compiler/target/release/grassc`
(fresh checkout) → `./grassc`.

### Watch mode (v3.22)

`grass watch [--interval <ms>] <file.grass>` compiles and runs
the program, then reruns it whenever the source changes. It is
poll-based on purpose: no filesystem-notification dependency, no
daemon, the same code path on Linux and Termux.

The watched set is the entry file plus its transitive imports —
the exact closure `grassc deps` reports, the same list
`grass lock` pins, plus deps' unresolved watch spellings (the
symlink name an import was reached through; v3.25.1, so
repointing an import symlink reruns instead of leaving the
stale program up) — plus `grass.policy` and `grass.lock`
beside the entry, either of which may be absent until created
(the loader caps a program at 64 files). Every poll (default
500ms, `--interval` bounds 50..60000ms) hashes the set's
contents with sha256 and records each path's resolved
identity: touching a file does not rerun, a same-size
same-mtime edit does, and a symlink repoint does even to
identical bytes. A change must stay stable for a 300ms debounce before
it reruns, so an editor writing in several steps produces one
rerun; reverting inside the window cancels it. Polling hashes
the whole set each time — source files are small, and
`--interval` is the knob if that ever matters on a phone.

Compile errors are reported and watch keeps polling; fixing the
file reruns. Deleting the entry or an import is a compile error
like any other, and restoring it reruns: while `grassc deps`
cannot list the closure, watch retains the last known set and
retries deps at most once a second, so creating a missing
import (or fixing a newly added one) is noticed without
touching the entry. That retry is the only `grassc` spawn
between attempts, and only while the program is broken.

A still-running program is killed on the next change, before
recompiling: SIGTERM to its process group (children it spawned
with `exec()` included, on Linux/Termux), a 2s grace, then
SIGKILL to the group, with a bounded final wait. What is
running therefore always matches the last successful compile of
the current source; a broken edit leaves nothing running, with
the error shown, rather than a stale program serving old code.
Ctrl-C stops the program the same way and exits 0; SIGTERM
cleans up the same way and exits 143.

The program's stdin is `/dev/null` — the terminal belongs to
watch, and `read_stdin` sees EOF, as in the REPL. Stdout/stderr
pass through undecorated; watch's status lines go to stderr, so
stdout is the program's alone (`--quiet` suppresses the status
lines, never diagnostics). There are no program arguments
(`args()` is empty), matching `grass run`. Environment changes
(`CC`, `GRASS_GRASSC`, ...) are not watched; restart watch for
those. A `grass.lock` in a parent directory (pinned packages)
is not itself watched, though the pinned files are, through
the deps closure.

### REPL (v3.21)

`grass repl` is an interactive session over the same compiler:
type statements, `fn` definitions, and `import "lib.grass"`
(or `import "lib.grass" as lib`, then `lib.fn(...)`);
a bare expression echoes its value via `print`. Multi-line
input continues while braces/parens/brackets are unbalanced
(keep `} else {` on one line). Commands: `:help`, `:show`
(the generated program the session compiles to), `:clear`,
`:quit`/`:exit`. Piped stdin is a script: no banner, no
prompts, program output only on stdout, exit 1 if any chunk
failed.

```text
grass> fn square(x) => x * x
grass> x := 7
grass> square(x)
49
grass> x = 8
grass> square(x)
64
```

How it works, honestly: Grass is compiled and the CLI has no
interpreter, so the session is source chunks — imports and
functions at top level, statements inside a generated
`fn main()` — recompiled whole through `grassc` in a temp
dir on every chunk. A statement chunk also runs the program;
defining a function or import only compiles, so it never
re-runs earlier statements. Running a statement REPLAYS
every earlier statement: their stdout/stderr is suppressed
(a random marker separates old output from new), but their
side effects repeat — `write_file`, `append_file`, HTTP,
`exec`, and `sleep_ms` in an earlier chunk happen again on
every later statement chunk. That is the stated cost of a
compiled REPL with no hidden interpreter; keep
side-effecting chunks for last, or use `grass run` on a file.

A chunk joins the session only after it compiles and (for
statements) exits 0, so a failed chunk never poisons the
session — but side effects it already made are not undone.
Redefining a function replaces it (replay then uses the new
definition for earlier statements too); redeclaring a
variable is the compiler's error, assign with `=` instead.
Direct `return` and `exit_code` in a statement are refused:
they would end every later replay. File imports resolve
relative to the current directory and re-importing is a
no-op; pinned-package imports are refused, because the
session compiles in a temp dir away from `grass.lock`.
`read_stdin` sees EOF and `args()` is empty: stdin belongs
to the REPL. Bounds: 64 KiB per line and per chunk, 256 KiB
and 4096 chunks per session, 1 MiB of shown output per
chunk, 60s to compile and 60s to run a chunk. Ctrl-C during
a chunk cancels that chunk; at the prompt it exits.

### Doc generator (v3.25)

`grass doc <file.grass>` prints Markdown API documentation for
the entry file and every transitive import; `-o out.md`
writes it atomically instead (symlink leaves refused, existing
mode preserved, like `fmt`/`lock`; an output that IS a source
in the documented closure — entry, import, or hardlink — is
refused, v3.25.1, as is `grass build -o <source>`). The file list comes from
`grassc deps` — the compiler's own loader — so the documented
set is exactly the set that would compile, and syntax or
import errors are ordinary diagnostics before anything is
written. Nothing is compiled to a binary and nothing runs.
Extraction is lexical and stated as such: imports (flat and
`as alias`), function signatures as written (untyped), `main`
marked as the entry point, and the contiguous `#` comment
block directly above a function as its documentation — Grass
has no doc-comment syntax, so that block is the convention.
Signatures split across lines are documented whole. Comment
text, paths and import strings are escaped/fenced so they
render as text, never markup (headings, lists, fences and
backticks in the source cannot inject into the doc).

### WebAssembly target (v3.20 core, v3.29 full parity)

`grass build --target wasm32 <file.grass>` compiles the **whole
language** to a `.wasm` module (default output: the file name with
`.wasm`; `-o` overrides; `--target native` is the default native
executable, and `run`/`check` reject `--target` rather than
silently using native). Every construct and builtin runs with
native semantics given a conforming host: arrays (literal, index,
index-assign, functional `push`, `len`, `for`, print), maps
(literal, insert-or-update, `has`/`del` in place, insertion-order
live `for` walk, print), nested containers, `clone` deep copy
preserving sharing, JSON (parse/stringify/kind/get/at/len/has/
as_*/is_null, constructors, functional set/push/del, error
ergonomics — depth cap 128, int vs float kinds distinct,
duplicate keys last-wins at first position, `\u` + surrogate
handling, `\u0000` rejected, malformed/beyond-i64/wrong-kind
clean fatals with byte position or op name), string builtins
(`trim`/`substring`/`replace`/`split`/`join`/`path_join`/`to_int`/
`float_to_string`/`format_ms` with the native caps and fatals),
print of arrays/maps one level and JSON in stringify form, and
the host-dependent builtins (`args`/`env`/file I/O/`read_stdin`/
`now_ms`/`sleep_ms`/`exec`/HTTP) through the host contract below.
Modules/imports/visibility merge before HIR as usual. Type
errors are identical on both targets (shared typechecker): wasm
accepts nothing native rejects, including print of an unpinned
or nested-container value. The one rejected shape is a function
over 500 parameters (values ride in pairs, wasm hosts cap
parameters at 1000), named with line and column; over 50000
locals is likewise a named compile error.

Cranelift compiles WebAssembly *to* native code, it does not emit
modules, so this backend is a hand-rolled encoder in
`compiler/src/wasm.rs` over the same typed HIR, merging a
runtime: `compiler/src/wasm_runtime.c` is compiled once, offline
(`scripts/build-wasm-runtime.sh`, clang `--target=wasm32
-nostdlib`), embedded as base64 text in
`wasm_runtime_blob.rs` (every tracked file stays UTF-8; the
encoder decodes the exact bytes in a const fn), and at build
time the encoder parses it, tree-shakes it to the entry points
the program uses plus their call graph, remaps indices, and merges
it with the user functions. Building a `.wasm` therefore needs
no clang, `cc`, or new dependency — on the phone either. Values
are `(word, tag)` pairs mirroring the native shape tag, so
polymorphic dispatch (`clone`, container elements) reads the
tag, never the word: an int whose bits look like a heap pointer
clones as an int.

**Host contract.** The module exports `memory`, `main`
(`() -> ()`), the ABI accessors below, plus the memory
controls when the runtime is merged. It imports only
what the program uses, from module `env`: `print_int(i64)`,
`print_bool(i32)`, `print_float(f64)`, `print_string(ptr, len)`,
`eprint_string(ptr, len) -> i64` (byte length),
`assert_fail(msg_ptr, msg_len, loc_ptr, loc_len)`,
`exit_code(i64)` (already clamped to 0..=255; must not return),
`fmod(f64, f64) -> f64` (float `%` only), `fatal(ptr, len)`
(clean fatal message, newline included; must not return — this
is how native fatals mirror instead of bare traps),
`format_float(f64) -> ptr` and `parse_float(ptr, len) -> f64`
(native float text conversion; the returned string is
length-prefixed and allocated via `grass_alloc`), and
`host_call(op_ptr, op_len, req_ptr, req_len) -> ptr` for the
host-dependent builtins: the request is JSON text, the response
is length-prefixed JSON text allocated via `grass_alloc` and
parsed by the module's own JSON parser, with the native
`{"ok": ...}` / `{"error": ...}` / `{"status": n, "body": s}`
shapes. Validation that native does before touching the host
(empty paths, caps, exec argv bounds, HTTP URL/header rules)
happens in the module, so error values match even with a minimal
host; a malformed host response is a clean fatal naming the
contract violation. `grass_alloc` may only be called from inside
`host_call`/`format_float` callbacks, after `main` has started.
Print imports add the newline, like native `print`. There is no
WASI; files/env/args/clock/network come from the host contract.
`examples/wasm-host.mjs` is a Node host implementing the whole
contract for real (fs with the native caps, `exec` argv-only
without a shell, HTTPS via curl with redirect/header bounds,
native shortest-round-trip float format); its stated limits
(Node-decoded argv/env, exec descendant kill, curl error-text
mapping, header cap enforced after receipt) are in that file's
header.

**FFI (v1.3, §108).** Entry-file `pub fn`s are exported from
the module under their bare names, so Grass works as a library
JavaScript calls directly, not only as `main()`. Every module
exports `grass_abi_version() -> i32` (currently 1; bumped only
on a breaking contract change) and
`grass_abi_manifest_ptr/len`, a JSON manifest
`{"abi":1,"exports":[{"name":"calculate_damage","params":["int","int"],"returns":"int"}]}`
so hosts discover signatures and new exports/types can be
added without breaking older hosts. Types that cross:
`int` (i64/BigInt), `float` (f64), `bool` (i32), `string` and
`json` as `(ptr, len)` byte buffers (UTF-8 / JSON text).
Arrays, maps and unpinned polymorphic types are a named
compile error: pass structured data as `json`, pin types by
using the function in `main`. Reserved names (`memory`,
`grass_*`) are refused. Ownership: inbound buffers are copied
into arena-owned Grass values (the host may reuse its buffer
after the call); outbound `(ptr, len)` points into the arena
and stays valid until a reset reclaims it, copy out anything
kept longer. `grass_init()` initialises the heap before the
first call (exported calls also initialise it), so hosts can
`grass_alloc` argument buffers first; mark/reset around each
call bounds repeated-call memory. Inbound `(ptr, len)` pairs
are bounds-checked against module memory in 64-bit before any
read, and bool arguments are normalised (any nonzero i32 is
true; returns are canonical 0/1). Errors: out-of-bounds,
invalid UTF-8, or invalid JSON argument bytes never reach
Grass code, the call traps and the reason is readable via
`grass_last_error_ptr/len`;
Grass fatals inside a call keep the `env.fatal` contract.
See `examples/wasm-ffi.grass` + `examples/wasm-ffi-host.mjs`.

```bash
grass build --target wasm32 examples/wasm.grass
node examples/wasm-host.mjs wasm.wasm one two
# 610
# grass-wasm
# 3.75
# true
# [3, 1, 2, 4]
# ana=10
# budi=7
# {"tags":["wasm","grass"],"n":2}
# [3, 1, 2]
# [a, b, c]
# [one, two]
```

Strings are length-prefixed in linear memory (i32 byte length,
then the UTF-8 bytes; `len` counts bytes, as native); literals
are deduplicated in a data segment. Bounds, stated: allocation
is a boundary-tag free-list allocator with arena watermarks
(v1.1): runtime temporaries are freed and reused, the host can
`grass_arena_mark()` / `grass_arena_reset(mark)` between
frames or calls, and `grass_memory_*` exports report heap /
live / free / high-water bytes plus allocation counts, so
repeated allocation is bounded by the live set plus
fragmentation instead of growing per iteration. Grass values
are arena-owned: copy out anything kept across a reset that
reclaims it. When the runtime is merged
its shadow stack is the first 1 MiB of memory (a core-only
program keeps the small layout, literals at 1024, one page);
clone nesting is capped at 8192 levels with the native recursion
message past it; user recursion depth is the host's stack, so
overflow traps instead of native's clean `grass: recursion too
deep`; integer division/remainder by zero traps, as native, and
wasm also traps `i64::MIN / -1` where ARM64 native wraps; the
hash index seed is fixed for deterministic output (native seeds
from `/dev/urandom`), so crafted keys can degrade map/JSON
lookups toward quadratic — correctness and insertion order
unaffected. The module uses multi-value returns,
`i64.trunc_sat_f64_s` and `memory.copy`, so the host needs
WebAssembly 2.0 (Node, current browsers, wasmtime). Output is
deterministic: same source, same bytes. A rejected or
unwritable build leaves any existing output byte-identical
(encoded in memory, written via temp + rename).

## Status and evidence

Grass is young and says so. What exists is tested; what is claimed
is bounded by the evidence:

- **431 automated tests** (344 Rust + 87 Go) plus a
  **618-program proof harness** (`harness/`): an independent
  oracle interpreter checks exhaustive enumeration to a stated
  bound (476 generated programs, depth ≤3, sentinel-observed,
  including JSON and float shapes), 18 compile-error-expected
  negatives, a
  74-program corpus (audit triggers plus deterministic
  usable-pack/usability/string-path/format/error-ergonomics/
  JSON-construction/data-structure/float/assert/clone shapes;
  args/env/file/
  stdin/HTTP/exec depend on the host and stay outside the harness
  bound), and 50 leak
  shapes flat under a memory cap. The gate asserts its exact
  program counts and every program's stderr, so it cannot shrink
  silently. The harness was built first and proven against
  v1.0.6, where it caught all round-11 HIGHs (272/334 pass on the
  then-334 programs); under reference counting it passes 618/618
  with no leak allowances. That is exhaustive-to-the-bound
  evidence, not a formal proof — ASan/Valgrind/enumeration are
  dynamic detection, and the claim is exactly as strong as the
  bound in `harness/README.md`.
- **Audit history, honestly:** rounds 4–11 rejected the old
  provenance ownership model (seven consecutive REJECTs); the
  foundation re-audit replaced it with reference counting in
  v2.0.0. Since then every feature surface — maps, JSON, HTTP —
  went through independent re-audit, and the recent rounds pass
  with warnings: findings are fixed at the mechanism level, gates
  are proven to fail on the unfixed code, and residuals are
  disclosed rather than rounded down. The full record, including
  every phone-gate red and what it taught, is in
  [BUILD-REPORT.md](BUILD-REPORT.md).
- **Phone status:** v2.4.0 verified green on Termux ARM64
  (2026-12-21: Rust 238/0/0 in 135.92s, Go 21, harness RSS
  573/573 in 139.0s, OUT-OF-CLAIM at 32 KiB visible in quiet
  output, fallback asserted 2/3); its independent audit passed
  with warnings (two file MEDIUMs, fixed in v2.4.1).
  Phone v2.4.1 gate went RED (2026-12-21 screenshot: Rust
  242/243 — the fallback test's single trivial probe started
  at 32 KiB but the deep run died by signal with no output
  under the new default threads=4; near-floor nondeterminism,
  one sample each side); v3.0.0 makes that probe
  consistency-based (above) without weakening the claim.
  The v3.0.0 re-audit was sent by the user on 2026-12-21;
  phone v3.0.0 GREEN recorded (green screenshot on record).
  Phone v3.1.0 GREEN recorded (screenshot);
  v3.2.0 phone never run before v3.3.0 superseded it.
  **Phone v3.3.0 GREEN scoped** (2026-12-21 09:52 WIB
  screenshot: banner v3.3.0 Termux ARM64, Rust 248, Go 24,
  harness `rss` 576/576, fallback asserted 2/3, OUT-OF-CLAIM
  32 KiB visible). v3.3.1 fixes the v3.3.0 audit LOWs: fatal
  runtime messages to stderr, TE parameter must carry
  `=value`, real isatty. v3.4.0 fixes the v3.3.1 audit LOWs
  (merged-pipe ordering, clippy `--all-targets`, v3.0.0
  phone record) and adds substring/replace/path builtins.
  Phone v3.4.0 NOT VERIFIED. v3.5.0 fixes the v3.4.0 audit
  LOW (16 MiB cap on early-return branches) and adds
  append_file/read_stdin/format_ms. Phone v3.5.0 NOT
  VERIFIED. v3.6.0 is CP1 error ergonomics
  (is_error/error_message/with_context/expect_ok over the
  existing error values; no new syntax). Phone v3.6.0 NOT
  VERIFIED. v3.7.0 is CP2 JSON construction
  (json_obj/json_arr/json_null/json_from_*/functional
  json_set/json_push). Phone v3.7.0 NOT VERIFIED. v3.8.0
  is CP3 local modules (`import "lib.grass"` merges
  functions from local files; cycle/diamond/bounds rules
  in BUILD-REPORT §64). Phone v3.8.0 NOT VERIFIED. v3.8.1
  fixes the CP3 audit MEDIUM: every compiler/CLI file read
  is bounded and regular-file-only (FIFO/`/dev/zero`
  imports are clean diagnostics, never hang/OOM), C lint
  gate `-Werror`, canonical cycle chains (§65). Phone
  v3.8.1 NOT VERIFIED. v3.9.0 is CP4 data-structure cost
  (seeded-hash map index at 16+ entries, capacity-carrying
  push with refcount-proven in-place append, concat/join
  intern-adopt; no syntax or semantics change, measured
  before/after in BUILD-REPORT §66). Phone v3.9.0 NOT
  VERIFIED. v3.10.0 is CP5 numbers: an f64 float scalar
  type (not fixed-point helpers), explicit int/float
  conversions, IEEE division-by-zero/NaN, deterministic
  printing, and the JSON float kind (BUILD-REPORT §67).
  Phone v3.10.0 NOT VERIFIED. v3.11.0 is CP6
  testing/debugging: `assert(cond, msg)` with file:line
  failure diagnostics, `grass test` runner for
  `*_test.grass`, and `float_to_string(x)` (BUILD-REPORT
  §68). Phone v3.11.0 NOT VERIFIED. v3.12.0 is CP7
  tooling: multi-target/dir/stdin `grass fmt`, vim +
  nano highlighting gated against the lexer keyword
  list, and the CP6 LOW fixes (harness corpus count
  73, `grass test` symlink follow/loud skip)
  (BUILD-REPORT §69). Phone v3.12.0 NOT VERIFIED.
  v3.13.0 fixes the CP7 audit MEDIUM (fmt writes are
  atomic; a failed write leaves the file byte-identical
  and stops the batch) and its LOWs, and is CP8
  ecosystem: `grass lock`/`grass verify` pin and
  read-only-check the entry + transitive imports by
  sha256, no registry or network (BUILD-REPORT §70).
  **Phone v3.13.0 GREEN** (2026-12-25 screenshot:
  banner v3.13.0, Rust 296, Go 33, harness 615/615
  `rss`, fallback 2/3 stack sizes, 32 KiB
  OUT-OF-CLAIM). v3.13.1 fixes the CP8 audit LOWs
  (symlink parent/trailing-slash fmt bypass, effective
  read-only check, SIGKILL temp-litter disclosure,
  lockfile trailing garbage, stale test count) and
  closes the roadmap (BUILD-REPORT §71). Phone
  v3.13.1 NOT VERIFIED. v3.14.0 fixes the final-audit
  LOW (`fmt sublink/../real/...` no longer writes
  through the symlink; hardlink/xattr trade-off stated
  in the fmt section) and adds `exec(cmd, args)`, the
  argv-array subprocess with no shell form (30s
  deadline, 4 MiB per stream, failure as a value),
  and the tree + sprout terminal style for report
  commands (TTY only; piped output byte-identical
  plain unless `--pretty`; `--quiet` keeps failures;
  BUILD-REPORT §72). **Phone v3.14.0 GREEN**
  (2026-12-26 screenshot: banner v3.14.0, Rust 298,
  Go 36, harness 615/615 `rss`). v3.14.1 fixes the
  v3.14 audit LOWs: the shipped exec example compiles
  (every example is now gated by a compile test),
  the first exec output-cap breach classifies the
  failure, TERM=dumb wins over `--pretty` for the
  sprout header, fmt expansion errors render as tree
  rows instead of an empty tree, and the style usage
  text is three lines (BUILD-REPORT §73). Phone
  v3.14.1 NOT VERIFIED (expect banner v3.14.1,
  Rust 298, Go 38, harness 615/615 `rss`). v3.15.0
  adds skip-unchanged `grass test` (Blood-inspired):
  passes cached by sha256 over the test file plus
  transitive imports, grass/grassc/platform/cwd in
  the hash, `.grass-test-cache.json` in the tested
  directory, corrupt cache reruns, `--no-cache`
  bypasses (BUILD-REPORT §74). v3.15.1 fixes the
  v3.15 cache audit MEDIUMs: compile inputs hashed
  (grass binary, CC named+resolved, GRASS_GRASSC,
  grass.policy beside the test), deps failures evict,
  concurrent runs merge deltas under a lock instead
  of writing back a stale snapshot (BUILD-REPORT
  §75). Phone v3.15.1 NOT VERIFIED (expect banner
  v3.15.1, Rust 298, Go 40, harness 615/615 `rss`).
  v3.16.0 adds `clone(x)` (deep copy of arrays/maps/JSON,
  sharing inside the value preserved, no aliasing of the
  original) and functional `json_del(obj, key)`
  (BUILD-REPORT §76). Phone v3.16.0 NOT VERIFIED.
  v3.17.0 adds LSP-lite (`grass lsp`: stdio JSON-RPC
  diagnostics/hover/completion over the new read-only
  `grassc diagnose` stdin-buffer check; bounds and
  rejected scope in BUILD-REPORT §77). Phone v3.17.0
  NOT VERIFIED (expect banner v3.17.0, Rust 303,
  Go 45, harness 618/618 `rss`). v3.18.0 adds the
  contract verifier (`grass verify-contract`:
  offline read-only preview of a proposed EVM call,
  EIP-55/selector/ABI/calldata/codehash checks,
  typed-hash acknowledgement, never signs or sends;
  BUILD-REPORT §78) — the last item in the queue.
  Phone v3.18.0 GREEN scoped (2026-12-27: banner
  v3.18.0, Rust 303, Go 51, harness 618/618 `rss`).
  v3.18.1 fixes the v3.18 audit MEDIUM + LOWs:
  present-empty `CC=''` no longer hashes as absent
  (it masked a linker failure behind CACHED), the
  driver/linker/loader environment is hashed, the
  cache lock wait is bounded, and the stale 348
  test count is corrected (BUILD-REPORT §79).
  Phone v3.18.1 NOT VERIFIED (expect banner
  v3.18.1, Rust 303, Go 53, harness 618/618 `rss`).
  v3.18.2 fixes the v3.18.1 audit LOW:
  `DEPENDENCIES_OUTPUT`/`SUNPRO_DEPENDENCIES` are
  hashed (an unwritable dependency path failed gcc
  behind a CACHED pass), and the machinery-owned
  env namespaces are hashed by prefix so the next
  sibling cannot slip the list (BUILD-REPORT §80).
  Phone v3.18.2 NOT VERIFIED (expect banner
  v3.18.2, Rust 303, Go 54, harness 618/618 `rss`).
  v3.19.0 adds the local-first package registry
  (`grass add`/`grass list` over a local
  `registry.json` index, exact name@version pins in
  `grass.lock` v2, `import "name"` resolved by
  grassc only through the pin with hash verified
  before merge, no network fetch — `--fetch`
  rejected; BUILD-REPORT §81). Phone v3.19.0 NOT
  VERIFIED (expect banner v3.19.0, Rust 306, Go 57,
  harness 618/618 `rss`). v3.20.0 adds the WebAssembly
  target (`grass build --target wasm32`, core subset:
  int/bool/float/string, functions, if/while, print and
  ten builtins; arrays/maps/JSON/HTTP and other
  builtins rejected by name; hand-rolled encoder over
  the HIR, host imports only what is used, Node host
  example; BUILD-REPORT §82). Phone v3.20.0 NOT
  VERIFIED (expect banner v3.20.0, Rust 309, Go 59,
  harness 618/618 `rss`). v3.21.0 adds the REPL
  (`grass repl`: session chunks compiled whole through
  grassc, bare expressions echo, replay side effects
  stated; BUILD-REPORT §83). Phone v3.21.0 NOT
  VERIFIED (expect banner v3.21.0, Rust 309, Go 65,
  harness 618/618 `rss`). v3.22.0 adds watch mode
  (`grass watch`: poll + content hash over the
  `grassc deps` closure, 300ms debounce, running
  program killed by process group on change, compile
  errors reported while watching continues;
  BUILD-REPORT §84). Phone v3.22.0 NOT VERIFIED
  (expect banner v3.22.0, Rust 309, Go 71, harness
  618/618 `rss`). v3.23.0 adds a declarative VS Code
  extension (`editors/vscode/`: TextMate grammar,
  language configuration, snippets; no extension
  code, no dependencies, not Marketplace-published —
  install via `vsce package` or by copying the
  folder; LSP-lite still needs a generic LSP client,
  stated in `editors/vscode/README.md`;
  BUILD-REPORT §85). Phone v3.23.0 NOT VERIFIED
  (expect banner v3.23.0, Rust 309, Go 73, harness
  618/618 `rss`). v3.24.0 adds namespace modules
  (`import "lib.grass" as lib`, `lib.fn(...)`, also
  for pinned packages; flat imports unchanged,
  namespaced functions stay out of the flat
  namespace, `as` contextual so the keyword count
  stays 81; BUILD-REPORT §86). Phone v3.24.0 NOT
  VERIFIED (expect banner v3.24.0, Rust 320, Go 75,
  harness 618/618 `rss`). v3.25.0 adds the doc
  generator (`grass doc`: Markdown API docs over the
  deps closure, read-only, lexical extraction of
  signatures + `#` doc blocks; BUILD-REPORT §87),
  closing the post-v3.18 queue (registry, wasm, REPL,
  watch, VSCode, namespace modules, doc). Phone
  v3.25.0 NOT VERIFIED (expect banner v3.25.0,
  Rust 320, Go 78, harness 618/618 `rss`). v3.25.1 is
  an audit-fix release (BUILD-REPORT §88): `exec()`
  children no longer escape watch/REPL/test kills,
  watch sees import-symlink repoints, `grass doc -o`
  and `grass build -o` refuse to overwrite a source in
  their input closure, the doc test fixture no longer
  depends on umask (the Termux suite blocker), plus
  doc Markdown-injection/multiline-signature, VSCode
  gate allowlist, duplicate-JSON-key and REPL
  exact-cap-line fixes. Phone v3.25.1 NOT VERIFIED
  (expect banner v3.25.1, Rust 321, Go 84, harness
  618/618 `rss`). v3.25.2 closes the residual
  watch-orphan MEDIUM (BUILD-REPORT §89): group kills
  escalate until the group is empty, so a depth-2
  grandchild trapping SIGTERM is SIGKILLed instead of
  orphaned, on rerun, on watch SIGTERM, after natural
  program exit, and after managed test/REPL/LSP
  commands; plus doc title-newline and multiline
  param-comment LOWs and case-variant duplicate JSON
  keys refused at the same trust boundaries. Phone
  v3.25.2 NOT VERIFIED (expect banner v3.25.2,
  Rust 321, Go 85, harness 618/618 `rss`). v3.26.0 adds
  the C runtime object cache (BUILD-REPORT §90): embedded
  runtime objects are reused only when source, compiler
  identity, driver environment, platform, and every header
  read are provably unchanged; corruption or mismatch
  recompiles, writes are atomic, the cache is bounded, and
  `GRASS_RUNTIME_CACHE=off` restores compile-every-time.
  Phone v3.26.0 NOT VERIFIED (expect banner v3.26.0,
  Rust 329, Go 85, harness 618/618 `rss`). v3.27.0 adds
  visibility modules (BUILD-REPORT §92): `pub fn`
  exports, files without `pub` stay legacy-export-all,
  private functions never collide across files and
  shadow same-named exported imports at home only.
  Phone v3.27.0 RED (Rust 330/332: one transient
  loopback fetch failure in the HTTP leak gate, and
  hardlink creation denied by Android/Termux SELinux;
  BUILD-REPORT §93). v3.27.1 fixes both honestly: the
  leak gate retries a transport error a bounded number
  of times while still fetching and dropping exactly
  1000 successful 64 KiB bodies, the test server no
  longer dies on a transient accept error, RSS-capped
  failures surface their stderr, and the hardlink
  sub-cases are OUT-OF-CLAIM (loud, not skipped) only
  where link() itself is denied. Phone v3.27.1 GREEN
  scoped (Rust 333, Go 86, harness 618/618 `rss`).
  v3.27.2 fixes the audit's two MEDIUMs (BUILD-REPORT
  §94): a flat import directly followed by `pub fn`
  parses (entry and module alike), and a passing Go
  test's OUT-OF-CLAIM line is visible in the quiet
  gate, same as the Rust stage. Phone v3.27.2 NOT
  VERIFIED (expect banner v3.27.2, Rust 334, Go 86,
  harness 618/618 `rss`). v3.28.0 wires the VS Code
  extension's LSP client (BUILD-REPORT §96): a
  dependency-free hand-rolled JSON-RPC client in
  `editors/vscode/extension.js` starts `grass lsp`
  for diagnostics, hover and completion, only in a
  trusted workspace and never through a shell. Phone
  v3.28.0 NOT VERIFIED (expect banner v3.28.0, Rust
  334, Go 87, harness 618/618 `rss`). v3.29.0 brings the
  wasm32 target to full parity (BUILD-REPORT §97): every
  construct and builtin compiles and runs with native
  semantics given a conforming host, via tagged-pair
  values and a tree-shaken embedded runtime merged by the
  encoder; the Node host implements the whole contract.
  Phone v3.29.0 NOT VERIFIED (expect banner v3.29.0, Rust
  337, Go 87, harness 618/618 `rss`). v3.29.1 fixes the
  CI-only test flake behind run 52441542558 (BUILD-REPORT
  §99): a parallel test toggled a GRASS_* variable on the
  shared test process, changing the runtime-cache key
  between builds; the variable now goes to the child only
  and a gate bans process-global env mutation in the
  compiler sources. Phone v3.29.1 NOT VERIFIED (expect
  banner v3.29.1, Rust 338, Go 87, harness 618/618
  `rss`). v3.29.2 closes the v3.29.1 audit findings
  (BUILD-REPORT §100): the env gate bans the mutation
  names however reached (glob/alias/renamed/C spellings),
  the LSP server and VS Code client survive a broken
  pipe cleanly, initialize is strict, and the Node wasm
  host reports a trap as one line, never a stacktrace.
  Phone v3.29.2 NOT VERIFIED (expect banner v3.29.2,
  Rust 338, Go 87, harness 618/618 `rss`). v3.29.3 closes
  the v3.29.2 residual findings (BUILD-REPORT §101):
  the env gate decodes string escapes, scans every
  file under compiler/ and bans the obfuscation
  primitives themselves; LSP usage survives a closed
  stderr, invalid UTF-8 is a parse error never echoed,
  initialize validation is complete for known fields;
  the Node wasm host labels trap/module/host failures.
  Phone v3.29.3 GREEN scoped (Rust 338, Go 87,
  harness 618/618 `rss`). v3.29.4 closes the
  v3.29.3 fix-round findings (BUILD-REPORT §102):
  the env gate scans nested target directories,
  strips comments before scanning, matches every
  macro delimiter, bans the sibling primitives and
  stripped-scans C; LSP capability subfields are
  shape-checked, wasm stack overflow is labelled a
  trap, and report commands survive a closed pipe.
  Phone v3.29.4 NOT VERIFIED (expect banner v3.29.4,
  Rust 338, Go 87, harness 618/618 `rss`). v3.29.5 closes
  the v3.29.4 fix-round findings (BUILD-REPORT §104):
  the env gate is a class property (macro/attribute
  allowlists, unsafe/foreign keywords banned, manifest
  allowlist) instead of a longer name list, and the LSP
  notebookDocument capability is shape-checked.
  Phone v3.29.5 NOT VERIFIED (expect banner v3.29.5,
  Rust 338, Go 87, harness 618/618 `rss`). v1.0.0 restarts
  the public release line at the same surface and adds the
  npm wrapper + tag-driven release archives (BUILD-REPORT
  §105): `npx grass-lang` downloads the matched pair from
  the GitHub release and verifies SHA256 before caching.
  Phone v1.0.0 NOT VERIFIED (expect banner v1.0.0,
  Rust 338, Go 87, harness 618/618 `rss`). v1.1.0 is P0.1
  memory runtime (BUILD-REPORT §106): WASM free-list
  allocator (split/coalesce, double-free refused), arena
  mark/reset, memory stats, runtime temporaries freed.
  Phone v1.1.0 NOT VERIFIED (expect banner v1.1.0,
  Rust 339, Go 87, harness 618/618 `rss`). v1.2.0 is P0.2
  math (BUILD-REPORT §107): pow/sqrt/log/exp/floor/ceil/
  round/abs/min/max/sin/cos/tan/atan2 + PI/E, native libm
  and WASM host/instruction parity. Phone v1.2.0 NOT
  VERIFIED (expect banner v1.2.0, Rust 341, Go 87,
  harness 618/618 `rss`). v1.3.0 is P0.3 WASM FFI
  (BUILD-REPORT §108): pub fn exports, ABI version +
  manifest, string/json buffers, last-error. Phone
  v1.3.0 NOT VERIFIED (expect banner v1.3.0, Rust 342,
  Go 87, harness 618/618 `rss`). v1.3.1 closes the
  v1.3.0-span + v3.29.5 audit findings (BUILD-REPORT §109):
  pinned npm archive hashes and a bound cache marker,
  release test/build/publish trust split with no clobber,
  packager ELF validation, WASM FFI inbound bounds and bool
  normalisation, env-gate qualified/alias/unicode/dotted-key
  siblings, LSP capability depth-2, docs counts. Phone
  v1.3.1 GREEN scoped (screenshot 2027-01-02: Rust 342,
  Go 87, harness 618/618 `rss`, fallback 2/3, 32 KiB and
  hardlink OUT-OF-CLAIM visible). v1.3.2 closes the
  v1.3.1 audit's remaining MEDIUMs (BUILD-REPORT §110):
  binary hashes pinned in the npm package so an informed
  cache plant is refused, a prepublish gate refusing
  empty/incomplete pins, and the env gate parsing whole
  attribute paths, derive lists, and `use` statements
  (glob/alias/raw-ident siblings). Phone v1.3.2 NOT
  VERIFIED. v1.3.3 closes the v1.3.2 audit MEDIUM + LOWs
  (BUILD-REPORT §111): the env gate no longer trusts a
  decoy local enum to allow a glob (only `super::*`
  globs; variant imports are explicit), tarball creation
  is pin-gated like publish, cache hashing is size-capped
  through a descriptor, and the pair is re-verified
  against the pins immediately before spawning. Phone
  v1.3.3 NOT VERIFIED. v1.4.0 adds the deterministic RNG
  (BUILD-REPORT §112): `rng_seed`/`rng_next`/`rng_range`/
  `rng_float`, splitmix64, explicit seed, previous-state
  save/restore, golden native/WASM parity including a
  10,000-tick economy/combat replay from initial state +
  actions. Phone v1.4.0 NOT VERIFIED (expect banner
  v1.4.0, Rust 344, Go 87, harness 618/618 `rss`).
- **CP0 foundation freeze:** the v3.5.0 surface is the
  frozen baseline for the usability roadmap CP0–CP8
  (error ergonomics, JSON construction, modules,
  data-structure cost, numbers decision, testing/
  debugging, tooling, ecosystem — done features are not
  repeated). Known issues at freeze and a reproducible
  benchmark baseline (method, machine, numbers; compile
  hello 52.8 ms median, monitor 723.7 ms with its C
  runtimes, sieve run 2.30 ms/exec startup-included, VM
  x86_64) are stated in BUILD-REPORT §59. The freeze is
  docs-only and keeps version 3.5.0. **CP1 (v3.6.0) is
  done:** error ergonomics as four keyword builtins over
  the existing error values, BUILD-REPORT §61. **CP2
  (v3.7.0) is done:** JSON construction with functional
  copy semantics, BUILD-REPORT §62. **CP3 (v3.8.0) is
  done:** local `import` modules, BUILD-REPORT §64. **CP4
  (v3.9.0) is done:** data-structure cost — map hash index,
  push capacity/reuse, concat intern-adopt (mechanism
  only, ~1x interleaved A/B) — measured against the §59
  baseline method, ratios load-sensitive, BUILD-REPORT §66.
  **CP5 (v3.10.0) is done:** numbers — f64 float scalar,
  no implicit int/float mixing, JSON float kind,
  BUILD-REPORT §67. **CP6 (v3.11.0) is done:** testing/
  debugging — assert with location, `grass test`,
  BUILD-REPORT §68. **CP7 (v3.12.0) is done:**
  tooling — formatter completion + editor
  highlighting, LSP rejected with reasons,
  BUILD-REPORT §69. **CP8 (v3.13.0) is done:**
  ecosystem — local dependency lockfile + read-only
  verifier (`grass lock`/`grass verify`), registry/
  network/semver rejected with reasons, BUILD-REPORT
  §70. **That completes CP0–CP8**; v3.13.1 is the
  CP8 audit LOW fix round that closes the roadmap
  (§71), phone v3.13.0 GREEN recorded there.
- **Versioning:** v1.0.0 froze the grammar; v2.0.0 kept it
  byte-for-byte and changed only ownership semantics, hence the
  major bump. Maps (v2.1.0), JSON (v2.2.0), and HTTP (v2.3.0) are
  grammar additions as minor bumps, each gated on the previous
  surface passing independent audit. The usable pack (v2.4.0:
  args/env/file/sleep/string builtins, custom HTTP headers)
  follows the same pattern. v3.0.0 is a stability declaration
  over that surface, not a semantics change: the only code
  change from v2.4.1 is the fallback test's near-floor probe
  consistency (plus its unit test).

## Grammar

The grammar (frozen at v1.0.0, unchanged in v2.0.0, maps added in
v2.1.0, JSON builtins in v2.2.0, HTTP builtins in v2.3.0,
usable-pack builtins and header forms in v2.4.0, float
literals and conversions in v3.10.0) is exactly this shape:

```text
program     := import* fn_def+
import      := "import" string ["as" ident]  # v3.8: local .grass file, merged flat; v3.19: pinned package name[@version]; v3.24: "as" namespaces it (alias.fn(...)), "as" contextual
fn_def      := "fn" "main" "(" ")" "{" statement+ "}"
             | "fn" ident "(" [ident ("," ident)*] ")" ("=>" expr | "{" statement* "}")
statement   := declaration | assignment | index_assignment
             | if_stmt | while_stmt | for_stmt | "break" | "continue"
             | "return" expr
             | print_stmt
declaration := ident ":=" expr | "let" ["mut"] ident "=" expr
assignment  := ident "=" expr
index_assignment := ident "[" expr "]" "=" expr   # a[0] = v, m["k"] = v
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
primary     := integer | float | string | "true" | "false" | ident | call
             | ident "." ident "(" [expr ("," expr)*] ")"  # v3.24 qualified module call
             | array_literal | map_literal | "len" "(" expr ")"
             | "clone" "(" expr ")"
             | "push" "(" expr "," expr ")"
             | "has" "(" expr "," expr ")" | "del" "(" expr "," expr ")"
             | json_builtin "(" [expr ["," expr ["," expr]]] ")"   # json_parse, json_obj(), json_set(o, k, v), is_error, ...
             | http_builtin "(" expr ["," expr ["," expr]] ")"  # http_get(_h), http_post_json(_h)
             | sys_builtin "(" [expr ["," expr ["," expr]]] ")"  # args, env, read_file, concat, substring, ...
             | "(" expr ")"
array_literal := "[" [expr ("," expr)*] "]"
map_literal := "{" [expr ":" expr ("," expr ":" expr)*] "}"
call        := ident "(" [expr ("," expr)*] ")"
```

Comments start with `#`. Keywords include `len`, `push`, `has`,
`del`, `for`, `in`, `break`, `continue`, `return`, the
`json_*` / `http_*` builtins, and the usable-pack builtins
(`args`, `env`, `read_file`, `write_file`, `sleep_ms`, `concat`,
`contains`, `starts_with`, `trim`, `to_int`, `exit_code`,
`eprint`, `now_ms`, `to_string`, `split`, `join`, `list_dir`,
`substring`, `replace`, `path_join`, `file_exists`, `mkdir`,
`remove_file`, `append_file`, `read_stdin`, `format_ms`,
`is_error`, `error_message`, `with_context`, `expect_ok`,
`to_float`, `float_to_int`, `assert`, `exec`) —
variables cannot take those names.

## How it's built

Implementation choices, in service of the identity above — not
the identity itself:

- The **CLI** (`grass run/repl/watch/build/check/fmt/test/lock/verify/
  add/list/lsp/version`, diagnostics rendering, build
  orchestration) is a small Go program (`cmd/grass/`).
  It never parses Grass code to decide validity; the
  LSP shell's only language-shaped data is the gated
  keyword table and a bounded declaration scan for
  hover/completion hints.
- The **compiler** (`grassc`: lexer → parser → AST → type
  inference/HIR → reference-count placement → Grass IR → codegen)
  is a Rust program (`compiler/`). The CLI invokes it as a plain
  subprocess once per compile — no daemon, no service, nothing to
  keep alive on a phone.
- The backend is **Cranelift**: no system library to install,
  supports AArch64 and x86_64, compiles fast, produces a ~15–25 MB
  compiler binary. Its generated code is ~1.5–2x slower than LLVM
  `-O2` but compiles 5–10x faster — the right trade for a first
  version on a phone. LLVM is a later opt-in backend, not a
  dependency. The wasm32 target is a second backend: a
  hand-rolled module encoder (`compiler/src/wasm.rs`) over
  the same HIR, merging a tree-shaken embedded runtime
  (`compiler/src/wasm_runtime.c`, compiled offline and
  embedded as base64 text in `wasm_runtime_blob.rs`),
  because Cranelift compiles wasm to native rather than
  emitting it. Building a `.wasm` needs
  no clang or `cc`.
- JSON, HTTP, the usable pack, and float printing/`%` each
  embed a small C runtime (`compiler/src/json_runtime.c`,
  `compiler/src/http_runtime.c`, `compiler/src/sys_runtime.c`,
  `compiler/src/float_runtime.c`, `compiler/src/clone_runtime.c`)
  compiled by the system `cc`, **only for programs that use
  them**; HTTP additionally links the system OpenSSL
  (`-lssl -lcrypto`), with the TLS context and CA bundle built
  once per process, and the float runtime links `-lm`.
  Programs that use none of them have no new dependency; plain
  float arithmetic needs no runtime at all. Compiled runtime
  objects are cached (v3.26.0) under
  `$XDG_CACHE_HOME/grass/runtime-objects-v1` (else
  `~/.cache/grass/runtime-objects-v1`;
  `GRASS_RUNTIME_CACHE_DIR` overrides, empty disables;
  `GRASS_RUNTIME_CACHE=off` disables, as does a set
  `DEPENDENCIES_OUTPUT`/`SUNPRO_DEPENDENCIES`, whose
  depfile steering the cache's own `-MF` would override): the key covers the
  runtime source, the grassc version, the host platform, the
  compile argv, the resolved `cc` file's contents plus its
  `--version`/`-dumpmachine`/`-print-search-dirs` probes and
  `cc1`/`as` subtools, and the driver environment (the same
  list the test cache hashes), and a manifest beside each
  object records every header the compiler read (`-MD`
  depfile) with its hash, re-verified on every hit. Any
  corruption or mismatch recompiles — never a wrong link —
  writes are atomic (temp + fsync + rename), the cache is
  bounded (64 entries, 128 MiB, oldest evicted), and every
  cache failure degrades to compiling fresh. The honest
  limit: the cache directory is trusted like `$HOME` (the
  leaf is made 0700 and a symlinked leaf is refused, but a
  writer who can already write it can plant a consistent
  object+manifest pair), and a compiler wrapper dispatching
  on state outside the hashed environment/probes can defeat
  the key; disable the cache if either matters.

## Layout

```
grass/
├── README.md            this file
├── docs/                structured guide + reference (docs/README.md)
├── TERMUX.md            exact phone steps
├── ROADMAP.md           principles, pipeline, version plan
├── BUILD-REPORT.md      what was actually verified, and how
├── OWNERSHIP-FOUNDATION.md  foundation audit + RC design record
├── examples/            proof programs (hello … sieve, maps, json, floats, http, usable, monitor)
├── cmd/grass/           Go CLI (module `grass`)
├── compiler/            Rust compiler core (crate `grassc`)
│   └── src/             lexer, parser, types, rc, ir, codegen,
│                        json/http/sys/float_runtime.c, wasm, diag
├── editors/             vim + nano + VS Code highlighting + LSP-lite wiring
├── harness/             proof harness: oracle + enumeration + corpus + leak
├── npm/                 grass-lang wrapper: downloads + verifies the release pair
└── scripts/
    ├── build-termux.sh  build + install + run on the phone
    ├── package-release.py  deterministic release archive (grass + grassc)
    ├── make-pinned-hashes.py  archive+binary pin set for the npm wrapper
    └── test.sh          cargo test + go test + proof harness
```

## Tests

```bash
./scripts/test.sh            # quiet: summaries + heartbeat; failures full
./scripts/test.sh --verbose  # full per-test output (or GRASS_TEST_VERBOSE=1)
```

431 automated tests (344 Rust + 87 Go) plus the 618-program proof
harness. The script builds the release `grassc` first so no Go
test silently skips, fails the gate on any SKIP line or ignored
test in either mode, heartbeats every 30s, bounds every stage and
every compiled-program run, and refuses a second concurrent run.
A missing `python3` fails loudly (Termux: `pkg install python`).

The suite exists because audits found real bugs by reading and
executing code — each now has regression tests, so they cannot
come back silently. See [BUILD-REPORT.md](BUILD-REPORT.md) for the
audit follow-up and build records, including the round 4–11
ownership audits and the v2.0.0 foundation replacement.

## Troubleshooting

- **`could not find 'grassc'`** — build the compiler first
  (`cargo build --release` in `compiler/`) and put `grassc` next to
  the `grass` binary or on `PATH`. `GRASS_GRASSC=/path/to/grassc`
  overrides the search.
- **A diagnostic with file + line + column** — that is the compiler
  working as designed. Fix the exact token it points at; Grass only
  accepts the grammar above.
- **Build killed halfway on Termux** — Android's phantom-process
  killer. Keep `CARGO_BUILD_JOBS=2`, stay in the Termux app while it
  builds (do not switch apps or lock the phone), and build on Wi-Fi.
- **Linker error (`cc` not found)** — install a C compiler:
  Termux `pkg install clang`; Linux `apt install gcc` /
  `build-essential`. HTTP programs also need OpenSSL headers/libs:
  Termux `pkg install openssl ca-certificates`.
- **`rustup` on Termux** — does not work (`aarch64-linux-android`
  is not a supported rustup host). Use `pkg install rust`,
  Termux's own Bionic-linked build.

---

*Touch the Grass. Memory safe. Developer sane.*
