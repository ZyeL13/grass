# Grass v2.3.2 — Memory safe. Developer sane. Touch grass.

> **Memory safe. Developer sane. Touch grass.**

Grass is a new programming language: Rust-inspired safety with
Go-level simplicity, Python-inspired syntax. Ownership is
**reference counting** (v2.0.0): arrays and maps are shared, writes alias,
and the last reference frees — exactly, with no garbage collector
and no ownership annotations.

Repo: https://github.com/ZyeL13/grass — clone it, `cd grass`, and
`./scripts/build-termux.sh` (phone) or `./scripts/test.sh` (tests).

**v2.0.0 replaced the ownership model, not the grammar.** v0.6–v1.0.6
tracked provenance (moves, borrows, boundary deep-clones, declared
leaks) and asked the programmer about ambiguous cases (the v0.7
Interactive Compiler dialog). Seven consecutive independent audits
(rounds 4–11) rejected that model: every fix closed its headline
shapes and a HIGH remained one boundary deeper. The foundation audit
(`OWNERSHIP-FOUNDATION.md`) concluded the invariant could not be
maintained through local annotations, so v2.0.0 counts references
instead: every array block is `[refcount][length][shape][elems...]`
(shape is a bounded word: 0..=3 for arrays/maps — kind +
whether the children are counted references, exact at any
nesting depth — and 4/5 for JSON branch/leaf nodes),
retain/release are inserted at syntactic sites, kind proofs are
per-binding (a `for` variable never poisons a later same-name
declaration), and values whose type is not proven (polymorphic
parameters/locals/returns) travel with a runtime tag so their
counting is exact too — no declared-leak corner. The dialog retired with the ambiguity it
asked about: `--interactive`, `--strict` and `grass.policy` are
accepted and validated but inert. That is a real loss of a signature
feature, stated plainly; what it bought is an invariant that can be
stated in one sentence and checked exhaustively to a bound (below).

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
immutable array's elements cannot change through that binding
either; `:=` / `let mut` arrays can be index-assigned.
Immutability is binding-level, not value-level: an alias
(`b := a`) can still mutate the shared array or map, and the
write is visible through the immutable name — sharing is the
semantics, stated plainly.

Maps (v2.1.0) have string keys and one homogeneous value type per
map, inferred like arrays: `{"ana": 10, "budi": 7}` is a map of
numbers, `{"row": [7]}` a map of arrays. Mixed value types
are a compile error that says so — heterogeneous data is the JSON
value type below. The empty map
`{}` takes its value type from context, like `[]`. Keys are any
string expression, not only literals. `m["ana"]` reads (a missing
key prints `grass: key not found: "ana"` and exits 1, like an
out-of-bounds index); `m["citra"] = 12` inserts or updates;
`len(m)` counts entries; `has(m, "ana")` tests a key and
`del(m, "ana")` removes one, returning whether it existed — both
are builtins like `len`/`push` (minimal grammar growth: `in`
already means iteration), and both are keywords now, so variables
named `has`/`del` no longer parse. Entries keep **insertion
order**: updating keeps position, delete-then-reinsert appends, a
duplicate literal key updates in place, and `for k in m` walks
keys in insertion order. Printing is one level, like arrays:
`{"ana": 10, "budi": 7}` with keys quoted and escaped
(`\"`, `\\`, `\n`, `\t`), string values raw; a map whose
value type is pinned prints `{}` when empty (a wholly unpinned
`{}` is a compile error to print, like an unpinned `[]`);
nested maps/arrays are a compile error to print (print the values),
and map equality is a compile error like array equality. Lookup,
insert, and delete are a **linear scan** over the entries — O(n),
stated plainly; no hash table yet. Keys are copied into map-owned
storage on insert, so a key built from a variable or a loop never
dangles; keys handed out by `for` are interned copies that outlive
the map, so storing or returning a loop key is safe (the intern
table holds one copy per distinct iterated key for the process
lifetime — bounded today because strings only come from literals;
that bound must be revisited when dynamic strings arrive).
Mutating a map during `for` iteration is defined (live index walk:
inserts are visited, deleting the current key skips the next) but
don't. Inference limits, also stated: `m["a"]`, `has`, and `del`
pin an unproven value as a map, but `len(x)`, `for k in x`, and
`c[k]` with neither side proven pin it as an array (the pre-map
behaviour; HM inference has no union types) — write `has(m, "a")`
once to pin a parameter as a map before walking it. See
`examples/maps.grass`.

JSON values (v2.2.0) are one dynamic type, created only by
`json_parse(string)` and consumed through keyword accessors (like
`len`/`push`/`has`/`del`, so variables named `json_parse` etc. no
longer parse): `json_stringify(v)` -> string, `json_kind(v)` ->
`"null"`/`"bool"`/`"int"`/`"string"`/`"array"`/`"object"`,
`json_get(v, "key")` and `json_at(v, i)` -> JSON value,
`json_len(v)` (array/object), `json_has(v, "key")`,
`json_as_int(v)` / `json_as_string(v)` / `json_as_bool(v)`, and
`json_is_null(v)`. `print(v)` prints the compact stringify form.
Mixing a JSON value with numbers/strings/arrays/maps is a compile
error naming the fix; extraction is always explicit. Numbers are
**64-bit integers only** — Grass has no float type, so a fraction
or exponent is a clean parse error naming that limit (never silent
truncation), and an integer beyond i64 is a clean error too.
Parse errors carry the byte position (`grass: json parse error at
byte N: ...`, exit 1); nesting is limited to 128 (clean error, no
stack overflow on adversarial input); duplicate object keys are
last-wins keeping the first position; `\u` escapes including
surrogate pairs decode to UTF-8; a `\u0000` is rejected (Grass
strings cannot hold NUL); invalid UTF-8 in a string (overlong,
truncated, surrogate-encoded, above U+10FFFF) is a clean parse
error, so external input cannot smuggle invalid bytes through.
Object parse, `json_get`/`json_has`, and result-string
interning are hash-indexed (~linear average case, per-process
randomized seed; v2.2.1 — before, a 100k-key object took
21.8s to parse). Stringify is compact, preserves object
insertion order, and escapes correctly. Wrong-kind access, a
missing key, and an out-of-range index are clean runtime errors
with exit 1, never a crash. JSON values are reference-counted
trees (cycles impossible: the parser builds a tree and there is
no mutation API yet), alias and share like arrays/maps, and live
in arrays, maps, functions and returns exactly; a child taken
with `json_get`/`json_at` stays valid after its parent is
reassigned. Strings returned by `json_stringify`/`json_as_string`
are interned copies (Grass strings are never freed), so the
intern table holds one copy per distinct returned string for the
process lifetime — the same stated trade-off as interned loop
keys, bounded by distinct strings the program produces.
Implementation, stated plainly: the parser/stringifier/accessors
are a small embedded C runtime (`compiler/src/json_runtime.c`)
compiled by the same system `cc` link step, only for programs
that use JSON; non-JSON programs are unchanged. See
`examples/json.grass`.

HTTP (v2.3.0): `http_get(url)` and `http_post_json(url, body)`
are keyword builtins returning a **JSON value** — success is
`{"status": 200, "body": "..."}`, any network/protocol failure
is `{"error": "..."}` and the program keeps running (an agent
script must be able to retry; network failure never exits).
A non-2xx status is a server answer, not an error. **HTTPS
only**: plain `http://` is an error value, and an https->http
redirect downgrade is refused. Certificate verification is
always on (system CA bundle, hostname checked, SNI sent, TLS
1.2 minimum) and **cannot be disabled from Grass** — there is
no insecure flag and no custom-header API in v1. Trust
anchors come from OpenSSL's default verify paths, which
honor the process environment (`SSL_CERT_FILE` /
`SSL_CERT_DIR` and OpenSSL config generally), unioned with
`$PREFIX/etc/tls/cert.pem` when `PREFIX` is set (Termux):
the environment can add or redirect anchors — the standard
OpenSSL surface — but cannot disable verification, Grass
code cannot set environment variables, and empty/garbage
anchor sources fail closed
(`http_post_json` sends `Content-Type: application/json`).
Hard bounds: **30s total deadline** across DNS/connect/TLS and
all redirects (DNS itself is bounded by the resolver's own
timeouts; the deadline is checked after it), **4 MiB response
body cap**, 64 KiB header cap (status line, interim 1xx
blocks, headers, and trailers counted together), **at most
5 redirects**
(301/302/303 turn a POST into a GET; 307/308 preserve method
and body; relative `Location` is resolved). Chunked and
Content-Length bodies are supported, with strict response
parsing (HTTP/1.0 or 1.1 status line; one numeric
Content-Length, differing duplicates rejected;
Transfer-Encoding only as the single token `chunked`;
chunk sizes hex with optional extensions, no trailing
junk; scheme case-insensitive, non-https redirect schemes
rejected, never fetched as a relative path); a non-identity
`Content-Encoding` (we never ask for gzip) is an error value.
The body must be valid UTF-8 text without NUL bytes — the
JSON string invariant — so binary bodies are an error value
naming the limit, never smuggled bytes. The body string is
owned by the returned JSON tree and freed with it, **not
interned**: a fetch loop does not grow the intern table
(extracting it with `json_as_string` follows the JSON rule
above). Implementation, stated plainly: a small embedded C
runtime (`compiler/src/http_runtime.c`) compiled by the same
system `cc` link step, only for programs that use `http_*`,
linking the **system OpenSSL** (`-lssl -lcrypto`; Termux:
`pkg install openssl ca-certificates`). The TLS context and
CA bundle are built **once per process** (first fetch), not
per call — v2.3.0 rebuilt them per fetch, which the phone
gate caught (BUILD-REPORT §47). Non-HTTP programs
have no new dependency. HTTP is read-only by nature here;
anything that signs or sends a transaction stays behind the
caller's preview + explicit yes. See `examples/http.grass`.

Ownership (v2.0.0, reference counting): `b := a` *shares* the
array or map — both names stay usable, and a write through one is visible
through the other. There are no moves and no use-after-move errors.
Passing an array to a function, storing a call result, taking an
element out of a container (`row := m[0]`, `row := first(m)`),
storing into a container or `push` — all share, all alias
truthfully. The compiler inserts retain/release at every store,
return, reassignment, loop iteration and scope exit; when a
refcount reaches zero the block is freed, recursively for nested
arrays. Numbers, strings and booleans copy freely. Reference cycles
cannot be constructed — the type checker's occurs check rejects
infinite types (`a[0] = a` is a type error) — so RC needs no cycle
collector. Costs, stated not hidden: a 3-word header per array
block, retain/release instructions at stores, and one extra tag
word in flight for polymorphic values only. See
`examples/ownership.grass` and `examples/dialog.grass`.

The invariant: **refcount equals live references** (slots +
elements/values + temporaries + in-flight arguments/returns), freed
exactly at zero. Evidence, honestly bounded: a proof harness
(`harness/`) with an independent oracle interpreter checks 569
programs — exhaustive enumeration to a stated bound (462 generated:
array and map producers × placements + return-escape bodies ×
caller forms, depth ≤3, sentinel-observed, plus for-name-reuse,
early-return/break/continue heap, depth-4 shapes, and 24 JSON
shapes), 12
compile-error-expected negatives (cycle rejection, deep-nesting
diagnostic, JSON mixing), the trigger corpus (56: round 4–11 shapes, map
shapes, the v2.1 audit F1 shapes, and JSON shapes), and 39 leak shapes flat
under a memory cap (including nesting past depth 62). The full
gate asserts its exact program counts and every program's stderr,
so it cannot shrink silently; a `--limit` run is a dev loop, not
the gate. The harness was built first and proven against
v1.0.6, where it caught all round-11 HIGHs (272/334 pass on the
then-334 programs); under RC, extended with map shapes in v2.1.0
and the v2.1 audit shapes in v2.1.2, it passes 569/569 with no
leak allowances. That is exhaustive-to-the-bound evidence, not a formal
proof — ASan/Valgrind/enumeration are dynamic detection, and the
claim is exactly as strong as the bound in `harness/README.md`.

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

v1.0.0 froze the grammar; v2.0.0 kept it byte-for-byte and changed
only ownership semantics (sharing everywhere, use-after-move errors
gone, dialog inert) — hence the major bump. v2.1.0 is the first
grammar change since the freeze (maps), hence the minor bump;
v2.2.0 adds the JSON value type the same way. What
exists is tested (253 automated tests + the 569-program proof
harness). `examples/sieve.grass` is a whole program in the
language. Future candidates: package manager, LSP, LLVM backend
(the HTTP arc shipped in v2.3.0, below)
(the v2.1 audit rejected RC as shipped in v2.1.1 on
F1/RC-1/F2/RC-3; v2.1.2 fixed those and its re-audit passed
with warnings — compile-time polynomial on statement-chained
type depth, unguarded recursion, a load-flaky harness gate, and
a docs evidence pointer; v2.1.3 was that warnings fix round.
Its first phone test run sat 23+ minutes with no output —
debug test binary, 8 test threads, two concurrent runs, and
quiet capture hiding all progress; v2.1.4 makes test.sh
release-mode, 2-thread, heartbeat + stage-timeout, single-run
locked, and bounds every compiled-program run in the suite.
Its phone run then pinpointed the real hang: the RSS leak
runner piped stdout and read it after exit, deadlocking on
any program printing more than the pipe buffer — v2.1.5
captures to files and bounds every subprocess wait in the
suite, harness, and linker; phone v2.1.5 verified green
2026-12-18 (Rust 205, Go 21, harness 529/529 RSS) and its
re-audit passed with warnings — test.sh Ctrl-C not stopping
the stage, the recursion fallback segfaulting on small host
stacks, and quadratic repeated use of deep types. v2.1.6
fixes those three: interrupt kills the stage group and exits
130/143 with the lock held until the stage dies, dedicated
thread makes one 64 MiB attempt with an inline budget
derived from the actual host stack limit, and type checking
resolves only type heads. Phone v2.1.6 NOT VERIFIED — its gate went red 206/207 on a
test-portability defect: the recursion-fallback test's
`ulimit -v` prevents `exec` itself under bionic/Scudo, the same
trap as v2.0.0; v2.2.0 probes first and skips where the cap
breaks exec, so the phone gate can go green (the skip turned
out silent in both test.sh modes — see v2.2.1 below). The v2.1.6
re-audit passed with warnings; its remaining MEDIUMs (test.sh
env validation, verbose-mode gate parity, the fallback floor
below ~48 KiB host stack, big-frame guard order, polymorphic
deep-signature quadratic) stayed deferred by the owner's
choice — JSON first — and are listed in BUILD-REPORT §39.
Phone v2.2.0 verified green 2026-12-19 (Rust 212, Go 21,
harness 567/567 RSS; JSON runs on bionic) and its re-audit
passed with warnings: that phone green was skip-void (the
fallback test's probe-skip was silent in both test.sh modes,
counted as passed), JSON object parse/intern/get were
undocumented quadratics, and invalid UTF-8 passed the C
parser. v2.2.1 addresses those warnings plus the five deferred
MEDIUMs: the fallback is forced portably with
`GRASS_NO_DEDICATED_STACK=1` (assertions run on the phone,
no skip; test.sh also fails the gate on any SKIP line or
ignored test in either mode, and rejects `00`/overflow env
values before any stage runs), JSON is hash-indexed and
UTF-8-validating, the inline budget has no floor and the
guard runs before slot zeroing (big frames and a huge
`main` trip cleanly), and deep polymorphic signatures
instantiate in O(1). Phone v2.2.1 gate went red 217/218
(2026-12-19): the forced-inline fallback test died by signal
with no output at a 32 KiB host stack under bionic — below
bionic's startup floor, or the overflow helper out of room
at a quarter-limit budget. v2.2.2 budgets an eighth of
RLIMIT_STACK and the test probes a trivial program at each
stack size, asserting the clean exit wherever the probe
starts and reporting OUT-OF-CLAIM where it cannot. Phone
v2.2.2 verified green 2026-12-19 (screenshot 18:12 WIB:
Rust 218, Go 21, harness 567/567 RSS; fallback genuine at
512/1024 KiB, 32 KiB branch indistinguishable in quiet
output). Its re-audit passed with warnings: the J1 hash
index leaked its slots array on every release of a
>=16-key object, a bare `main` (no helper function) with a
huge frame was unguarded, OUT-OF-CLAIM was quiet-silent,
near the startup floor a passing probe does not guarantee
the deep run (nondeterministic), and plain deep types
repeatedly used still cost O(depth) per use in the occurs
check. v2.2.3 fixes those: the index is one allocation
(header + slots) freed whole by release, the
wrapper/guard is unconditional, OUT-OF-CLAIM and the
asserted-count line print in the quiet gate summary, the
near-floor claim is scoped below. Phone v2.2.3 gate went
red 221/222 (2026-12-19 21:14 WIB screenshot):
`audit223_plain_deep_repeated_use_fast` timed full compile
(codegen + cc link) at 17.63s against a 10s bound on the
phone; the same test flaked a fresh-clone VM run at 11.48s.
v2.2.4 times lex+parse+typecheck in-process instead — the
phase the guarded quadratics live in. Its re-audit passed
with warnings: the v2.2.3 occurs cache was dead code
(`try_unify` rebuilt the type head per call, minting a
fresh element Rc, so the cache key never repeated and
plain deep types still cost O(depth) per use), and the
recalibrated gate's slack masked that quadratic. v2.2.5
binds the original type (identity-stable cache key, dead
max-var branch removed) and recalibrates the gate at
20000-deep x 20000 calls, deep < 3x shallow + 100ms
min-of-3 — it fails at v2.2.4 (deep 3.00s vs shallow
174ms) and passes fixed (deep ~130ms vs shallow ~114ms).
Phone v2.2.4 was never run. Phone v2.2.5 gate GREEN
(screenshot 2026-12-19 23:46 WIB): banner v2.2.5, Rust
222/0/0, Go 21, harness RSS 569/569, OUT-OF-CLAIM at
32 KiB visible in quiet output, fallback asserted 2/3
(512/64 KiB; 32 KiB below the bionic startup floor). Its
re-audit passed with warnings: two sibling quadratics
outside the headline shape — var-terminal chains
(`a0 := []`, never cached) repeated-use, and
each-level-once ascending `id(a_i)` (distinct cache key
per level) — plus unbounded occurs-cache growth. v2.2.6
caches every suffix visited with its terminal variable
(valid only while that variable is unbound; concrete
chains cache forever), so both shapes are O(1) amortized
per use within the cache bound of 262,144 entries
(cleared when full; a chain deeper than the bound is
never cached and re-walks — beyond-bound thrash is
disclosed in BUILD-REPORT §45). New gates fail at v2.2.5
(var-terminal deep 2.16s vs shallow 144ms; ascending
1.16s vs 105ms; bound 3x shallow + 100ms). Phone v2.2.6
gate GREEN (reported 2026-12-20, auditor-transcribed
screenshot: banner v2.2.6, Rust 224/0/0, Go 21, harness
RSS 569/569, OUT-OF-CLAIM at 32 KiB, fallback asserted
2/3) and its re-audit passed with warnings — three LOWs:
a stale test count here, the O(1) claim above unscoped
to the cache bound, and a shipped stale-guard test
weaker than its docs wording. v2.3.0 fixes those LOWs
(the test now primes the cache, binds the terminal to a
type containing another variable, and assigns the cached
chain to it) and adds HTTP (above), the first external
input surface, gated on that audit pass by the owner's
choice of system OpenSSL over vendored TLS. Phone
v2.3.0 gate RED (2026-12-20 screenshot: 230/231,
http_repeated_fetch_does_not_leak RSS growth 9620 KB vs
8192 KB allowance — a bounded OpenSSL-init/CA-store
plateau counted from the pre-TLS exec baseline, plus a
per-fetch CA-bundle reparse; not an unbounded leak).
v2.3.1 shares one TLS context per process and sizes the
leak-test cap to the measured plateau (16 MB allowance,
still 4x under the 64 MB leak signal). Phone v2.3.1 gate
GREEN (2026-12-20 screenshot 17:15 WIB: banner v2.3.1,
Rust 231/0/0, Go 21, harness RSS 569/569, OUT-OF-CLAIM at
32 KiB, fallback asserted 2/3) and its re-audit — the
first HTTP-surface audit — passed with warnings, no HIGH
or MEDIUM: seven LOWs (env trust-anchor surface wider
than claimed, VA-mode leak detection floor 20-24 MB on
Linux, uppercase-scheme redirect fetched as a relative
path, header cap excluding status line/trailers/interim,
lax numeric/TE/status parsing, docs staleness, C static
LOWs). v2.3.2 fixes them: env surface stated above, the
HTTP leak test enforces RSS on every platform, scheme
handling case-insensitive with non-https schemes
rejected, the header cap counts everything header-shaped,
response parsing strict, C static items closed. Phone
v2.3.2 NOT VERIFIED until test.sh runs green on the phone.
Detail: BUILD-REPORT §40-48).

Diagnostics & formatter (v0.10): errors show the source line
with a caret under the column. `grass fmt file.grass` reindents by
brace depth (4 spaces), trims trailing space, collapses blank
lines; `grass fmt --check` verifies without writing. Line content
is otherwise untouched.

Block functions (v0.9): `fn name(params) { ... return expr }`
alongside one-line `=>` bodies. Every path must return (checked)
and parameters are mutable. See `examples/blockfn.grass`.

Collections QoL (v0.8): `push(a, v)` returns a grown copy —
write `a = push(a, v)`; the original is untouched and the elements
are shared with the copy. Exact-size allocation: building by
repeated push copies O(n^2) words, stated here rather than hidden.
`for x in a { ... }` walks an array (x aliases each element),
`break`/`continue` work in both loops, and `&&`/`||` short-circuit
(`x != 0 && 10 / x > 1` is safe). See `examples/collections.grass`.

The dialog (v0.7, retired v2.0.0): `b := if c { x } else { m[0] }`
used to be owned on one branch and borrowed on the other, and Grass
asked which cost you preferred (Flexible/clone, Lightweight/leak,
Fast/reject), recording the answer in `grass.policy`. Reference
counting has no such trade-off: `b` shares, the write aliases, the
last reference frees. `--interactive`, `--strict` and
`grass.policy` are still accepted (the policy file is validated, a
dangling symlink still errors) but inert, with a one-line note —
old invocations keep working and change nothing. See
`examples/dialog.grass`.

The grammar (frozen at v1.0.0, unchanged in v2.0.0, maps added in v2.1.0, JSON builtins in v2.2.0, HTTP builtins in v2.3.0) is exactly this shape:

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
index_assignment := ident "[" expr "]" "=" expr   // a[0] = v, m["k"] = v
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
             | array_literal | map_literal | "len" "(" expr ")"
             | "push" "(" expr "," expr ")"
             | "has" "(" expr "," expr ")" | "del" "(" expr "," expr ")"
             | json_builtin "(" expr ["," expr] ")"   // json_parse etc.
             | http_builtin "(" expr ["," expr] ")"   // http_get, http_post_json
             | "(" expr ")"
array_literal := "[" [expr ("," expr)*] "]"
map_literal := "{" [expr ":" expr ("," expr ":" expr)*] "}"
call        := ident "(" [expr ("," expr)*] ")"
```

Values are 64-bit integers, strings, booleans, arrays of those,
maps from strings to one homogeneous value type, and JSON values
(nested containers work; printing them does not — print the
elements/values; JSON prints in stringify form).
Anything else is a clean diagnostic, not a crash. Deliberate limits
(each with a diagnostic, never a silent miscompile): no string,
array, or map comparison, no string indexing, no chained comparisons
(`a < b < c`), no type annotations, no NUL bytes in string literals
(strings and map keys are NUL-terminated), and a nesting limit of
256 levels — expressions, blocks, `else if` chains, and flat
operator/index chains (`1 + 1 + ...`, `a[0][0]...`) counted
together; past it the compiler reports `nested too deep` with the
limit instead of recursing until it aborts, and container literals
within the limit compile in non-exponential time. Type depth
built across statements (`x1 := [x0]`, `x2 := [x1]`, ...) is not
capped by that limit and does not need to be: inference shares
types by reference and caps the type stored per HIR node at three
container levels (every consumer reads at most two), so an
800-deep chain compiles in well under a second and a 5,000-deep
chain in about a second on the dev VM (v2.1.3; before, 800 took
~18s and 2,000 timed out). Repeated use of a deep-typed
variable is likewise linear: checking resolves only the head
of a type (container kind + shared element), never rebuilds
the nested type (v2.1.6; before, a 5,000-deep chain plus 5,000
uses took ~13-20s). Runtime recursion is bounded by a
stack budget, not a call count: `main` runs on a dedicated
64 MiB-stack thread and every function entry checks its frame
against a 56 MiB budget, stopping with `grass: recursion too
deep ...` on stderr and exit 1 instead of segfaulting
(v2.1.3; before, `f(1000000)` died by signal with no message).
Small frames recurse roughly 500,000 deep; functions with many
locals trip the budget sooner. If the 64 MiB thread cannot be
created the program runs inline
under a budget derived from the actual host stack limit
(an eighth of RLIMIT_STACK, capped at 7.5 MiB), so a small host
stack trips the guard cleanly instead of segfaulting — at
every stack size comfortably above the platform startup
floor (verified 512/64/32 KiB on Linux; on the phone the
32 KiB size died by signal under bionic in v2.2.1, and
512/1024 KiB are verified). Near the floor itself the
outcome is nondeterministic — a trivial probe can start
while the deep run still dies by signal (measured at
32 KiB with a large environment) — so no guarantee is
claimed in that band; the test assertion fails loudly
when it triggers there. Below
the platform startup floor — argv/env plus libc init alone
exceed the stack, a floor that depends on the platform
(bionic's is higher than glibc's) and on environment size —
the process may not start at all, which no in-program
guard can report; that region is outside the claim, and
the test suite probes it and reports OUT-OF-CLAIM in the
quiet gate summary (with the asserted-count line) instead
of skipping silently.
`GRASS_NO_DEDICATED_STACK=1` forces the inline path (used by
the test suite so the fallback assertions run on every
platform, including Termux). Division or
remainder by zero traps at runtime: the process dies by signal
(SIGILL, exit 132, on ARM64 for both `/` and `%`; on x86_64 `/`
is SIGILL/132 and `%` is SIGFPE/136), with no Grass-level message
— check the divisor if that matters. Integer overflow wraps
silently (two's-complement i64). A variable
declared inside a branch or loop and used after it is a compile
error (`may not be initialized here`) — definite assignment is
checked, because reading it could load an empty slot. Memory:
arrays and maps are freed exactly when their last reference goes
away, nested elements/values and map key copies included; the only
ways memory is not reclaimed are process exit, a runtime trap
(div-by-zero, out-of-bounds, missing key), out-of-memory itself,
and the intern tables (one copy per distinct iterated map
key and per distinct string returned by `json_stringify` /
`json_as_string`, bounded by distinct strings the program
produces). JSON object hash indexes are freed with their node. Type errors point at the exact line *and*
column; the message always names the variable or operator involved.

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
    |  lexer -> parser -> AST -> types (HIR) -> rc -> IR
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

`run` / `build` / `check` accept `--interactive` and `--strict`
for compatibility; both are inert since v2.0.0 (one-line note),
as is a `grass.policy` file next to the source (validated, then
ignored).

`grassc` lookup order: `$GRASS_GRASSC` → next to the `grass` binary
→ on `PATH` → `../compiler/target/release/grassc` (fresh checkout) →
`./grassc`.

## What is deliberately NOT in v2.3.2

- JSON constructors/mutation (parse is the only way in), floats,
  package manager, modules, imports
- HTTP custom headers / auth, plain http://, an insecure flag,
  methods beyond GET and POST-JSON, gzip bodies
- LSP / `grass test`
- Type annotations, custom types, string/array comparison,
  string indexing, `main:` as an entry point (`fn main()` stays)
- LLVM backend, codegen optimisations (Cranelift `opt_level = none`
  on purpose; the compiler's own Cargo release profile is
  `opt-level = 2`)
- A user-facing `clone()` — sharing is the semantics now; copy
  explicitly with `push` tricks if you need independence

Each of those is a later version, gated on the foundation passing
independent audit first (the audit is next; v2.1.0 maps were built
before it by the owner's choice, and the audit covers them). The wider "Grass Native Expression v0" proposal
(`type` declarations, `|>` pipelines, `?` error propagation,
`match`) is a roadmap, not one version — see `ROADMAP.md` and
`BUILD-REPORT.md` §12–§29.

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
├── examples/ownership.grass  the v2.0.0 proof program (sharing, write-through, nested freeing)
├── examples/dialog.grass  the retired-dialog program (sharing; flags inert)
├── examples/collections.grass  the v0.8 proof program (push/for/logic)
├── examples/blockfn.grass  the v0.9 proof program (block functions)
├── examples/sieve.grass  the v1.0 proof program (sieve + stats)
├── examples/maps.grass  the v2.1.0 proof program (maps, has/del, key iteration)
├── examples/json.grass  the v2.2.0 proof program (JSON parse/access/stringify)
├── examples/http.grass  the v2.3.0 proof program (https GET/POST, error values)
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
│       ├── rc.rs        HIR -> RC placement (retain/release, shape tags)
│       ├── ir.rs        Grass IR (slots + RC instructions)
│       ├── codegen.rs   Grass IR -> Cranelift -> object -> link
│       ├── json_runtime.c  embedded JSON runtime (linked only when used)
│       ├── http_runtime.c  embedded HTTP runtime (linked only when used; -lssl -lcrypto)
│       └── diag.rs      diagnostics (human + JSON)
├── harness/             proof harness: oracle + enumeration + corpus + leak
│   ├── oracle.py        independent interpreter (shared-reference semantics)
│   ├── enumerate.py     569-program gate vs a given grassc
│   ├── corpus/          trigger programs (56: rounds 4–11 + maps + F1 + JSON)
│   └── V106-RESULTS.md  harness vs v1.0.6 (catches round-11 HIGHs)
├── OWNERSHIP-FOUNDATION.md  foundation audit + RC design record
└── scripts/
    ├── build-termux.sh  build + install + run on the phone
    └── test.sh          cargo test + go test + proof harness
```

## Tests

```bash
./scripts/test.sh            # quiet: summaries + heartbeat; failures full
./scripts/test.sh --verbose  # full per-test output (or GRASS_TEST_VERBOSE=1)
```

253 automated tests (232 Rust + 21 Go) plus the 569-program proof harness, run by that script (which builds the release `grassc` first, so no Go test silently skips; a missing `python3` fails loudly — Termux: `pkg install python`):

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
  what the callee demands),   ownership under RC (use-after-move legal sharing, id/wrap/stash/
  pick/sink aliasing, branch alias, same array twice in one literal,
  index-assign through alias, declared-in-branch still rejected,
  reference cycles as type errors, duplicate unproven escape exact
  in a loop under a memory cap, nested arrays freed in a loop,
  for-store-inside-while regression, dialog sharing), maps end to
  end (literal/print/len/insert/update/has/del/iteration order/
  delete-reinsert/empty/dynamic key/duplicate key, alias
  write-through, nested maps/arrays, polymorphic helpers, loop-key
  escape after delete/drop, missing key exit 1, map type errors
  including polymorphic equality and immutable del, map cycles as
  occurs-check type errors, map insert/update/delete freed in a
  loop under a memory cap), JSON end to end (parse/access/
  stringify roundtrip, escapes and surrogate pairs, duplicate
  keys, i64 bounds, containers/functions/aliasing, clean runtime
  and parse errors with exact messages, type-mixing compile
  errors), audit-round
  regression shapes from rounds 6–10 re-asserted under sharing
  semantics (exact stdout, no decisions announced), silent-leak
  shapes flat under a memory cap, deterministic fuzzing (6,000 cases, compiler must never panic), property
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
  rejecting extra arguments; `--interactive` / `--strict` /
  `grass.policy` inert under RC (note printed, no dialog, no policy
  written, sharing semantics); dangling `grass.policy` symlinks
  still erroring; no decision notes under RC; `grass version`
  reporting 2.3.2; and a directory `$GRASS_GRASSC` rejected clearly.

- **Proof harness** (`harness/`): oracle-checked enumeration +
  corpus + leak gate described above; `V106-RESULTS.md` records it
  catching the v1.0.6 failures before RC existed.

The suite exists because the v0.1 audit found real bugs (F1, F2, F3,
F5, I1) by reading code — each now has regression tests, so they cannot
come back silently. See `BUILD-REPORT.md` §8–§29 for the audit
follow-up and build records, including the round 4–11 ownership
audits and the v2.0.0 foundation replacement.
