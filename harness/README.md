# Grass RC proof harness

Artifacts 3–6 of OWNERSHIP-FOUNDATION.md §4: an independent oracle
interpreter, an exhaustive-to-a-bound small-program enumeration, a
leak mode, and the audit-round regression corpus. Built and proven
against v1.0.6 **before** any RC implementation exists — see
`V106-RESULTS.md` (it catches all round-11 HIGHs). Extended with
map shapes in v2.1.0 (500 programs) and with the v2.1 audit
shapes in v2.1.2 (529 programs: F1 for-name-reuse, F2 deep-nesting
leak, RC-1 deep-nesting negatives, RC-3 gate integrity) and with
JSON shapes in v2.2.0, >=16-key JSON leak shapes in v2.2.3 (569
programs), deterministic usable-pack string shapes in v2.4.0
(576 programs; args/env/file/HTTP depend on the host and stay
outside the harness bound), error-ergonomics shapes in
v3.6.0 CP1 (582 programs), JSON-construction shapes in
v3.7.0 CP2 (585 programs), data-structure shapes in
v3.9.0 CP4 (589 programs), and float shapes in v3.10.0
CP5 (614 programs), assert/float_to_string corpus in
v3.11.0 CP6 (615 programs), and clone/json_del shapes in
v3.16.0 (618 programs). No
compiler code is touched by this directory.

## Files

- `oracle.py` — tree-walking interpreter written from README.md
  grammar/semantics and `examples/`; shares no code with
  `compiler/`. Shared-reference semantics: assignment, arguments,
  container storage, index reads and returns all alias; writes
  through one alias are visible through all others. `push` returns
  a grown copy with shared elements. i64 wrapping arithmetic,
  truncating division, C-sign remainder, div/mod-by-zero traps
  (signal exit 132/136, arch-dependent: x86_64 % is SIGFPE/136,
  ARM64 traps SIGILL/132 for both; the harness accepts either),
  index OOB prints
  `grass: index <i> out of bounds (array length <n>)` to stderr and
  exits 1, arrays print one level (`[1, 2]`). Maps (v2.1.0):
  string keys, insertion order, missing key prints
  `grass: key not found: "<key>"` to stderr and exits 1, maps print one
  level (`{"a": 1}`, keys quoted/escaped), `for k in m` is a live
  index walk (inserts visited, deleting the current key skips the
  next). Step limit (default 5,000,000) exits 124. Supports fn
  defs (`=>` and block, `return`, recursion), `main`,
  `:=`/`let`/`let mut`/assign/index-assign, if/else/else-if
  (statement and expression), while, for-in, break/continue,
  print, int/float/string/bool/array/map literals, indexing, `len`,
  `push`, `has`, `del`, arithmetic/comparison/`&&`/`||`/unary,
  `#` comments. JSON (v2.2.0): a `JsonVal` tree mirroring the
  runtime grammar, limits and error messages (integer and
  float number kinds, strict accessors, 128 nesting,
  duplicate keys last-wins); error byte
  positions assume ASCII at the error point.

  ```bash
  python3 harness/oracle.py examples/sieve.grass
  python3 harness/oracle.py harness/corpus/r11_sec1.grass   # [7]/[7]/[777]
  ```

- `enumerate.py` — generates the program list deterministically,
  computes expected stdout/exit with the oracle, compiles each
  program with a given `grassc` in a temp dir outside the repo,
  runs it (timeout, capped output), compares stdout + exit code
  and asserts stderr (empty on success; compile-error-expected
  negatives assert a diagnostic substring, empty stdout, and a
  clean nonzero exit — a compiler abort fails). Python stdlib only.

  ```bash
  python3 harness/enumerate.py --grassc compiler/target/debug/grassc
  python3 harness/enumerate.py --grassc <path> --corpus --leak \
      [--limit N] [--json out.json] [--allow-leak FILE] \
      [--leak-cap-kb KB] [--jobs N] [--list]
  ```

  Exit code is nonzero iff there are failures (allowed leaks
  excluded). Summary prints total/pass/fail and leak failures
  separately; each failure shows source, expected vs actual.
  Gate integrity (v2.1.2, audit RC-3): duplicate program names
  refuse the run; the full gate (`--corpus --leak`, no `--limit`)
  asserts exact counts per kind (476 enum + 18 negative + 74 corpus
  + 50 leak = 618), so deleting a corpus file or template row
  fails loudly instead of shrinking the gate; `--limit` prints a
  PARTIAL RUN warning and skips the count assertion — it is a dev
  loop, never the acceptance gate.

- `corpus/` — 74 programs: 44 audit shapes, rounds 4–11
  (`r<round>_<id>.grass`), 6 map shapes (`map_*.grass`, v2.1.0),
  2 v2.1-audit F1 shapes (`r212_f1*.grass`, v2.1.2), 4 JSON
  shapes (`json_*.grass`, v2.2.0), 4 usable-pack string
  shapes (`usable_*.grass`, v2.4.0), 2 usability shapes
  (v3.2.0), 1 string-equality shape (v3.3.0), plus 2
  string/path shapes (v3.4.0: substring/replace/path_join
  deterministic, UTF-8-split fatal; file_exists/mkdir/
  remove_file are host-dependent and stay out), plus 1
  format shape (v3.5.0: format_ms deterministic;
  append_file/read_stdin are host-dependent and stay out),
  plus 1 error-ergonomics shape (v3.6.0:
  is_error/error_message/with_context deterministic,
  expect_ok success path only — its fatal path is a Rust
  test), plus 1 JSON-construction shape (v3.7.0:
  constructors + functional json_set/json_push alias/copy
  semantics deterministic; depth/string caps and
  wrong-kind fatals are Rust tests), plus 2 data-structure
  shapes (v3.9.0 CP4), 2 float shapes (v3.10.0 CP5:
  `float_ops.grass`, `json_float.grass`), and 1
  assert/float_to_string shape (v3.11.0 CP6:
  `assert_float_string.grass`), and 1 clone/json_del shape
  (v3.16.0: `clone_json_del.grass`, deep copy with sharing
  preserved, functional key deletion; scalar-clone and
  wrong-kind errors are Rust tests); `exec` (v3.14) is
  host-dependent like file/HTTP and stays out —
  Rust tests cover argv/no-shell, caps and errors;
  expected output from the oracle, never hand-written.
  See `corpus/README.md` for sources and the
  compile-error-by-design shapes deliberately skipped.

- `V106-RESULTS.md` — the proof run against v1.0.6.
- `V200-RESULTS.md` — the acceptance run against v2.0.0 RC.

## Enumeration bound (what "exhaustive" means here)

476 generated programs (438 placement-grammar + 24 JSON +
14 float), plus 18 compile-error-expected negatives:

- **Producers** (15): element read, `first`, `id(elem)`,
  `[m[0]][0]`, `wrap(m[0])[0]`, `push([], m[0])[0]`, if-value
  (both branches), `pick`, and the depth-2 container forms
  `[m[0]]`, `wrap(m[0])`, `push([], m[0])`, `id([m[0]])`,
  `[[m[0]]][0]`, `first([m])` — helpers `id`, `first`, `wrap`,
  `pick`, `stash`, `sink`, `grow` (recursive push-wrapper),
  `pushw`.
- **Main placements** (12 per producer): decl store, decl +
  write-through, assign store, second local + reassign, container
  store, push value, push base, index-assign, call argument
  (borrowing), if-value store, for store-out, while-loop store.
- **Return escapes** (33 helper bodies): the suspect returned from
  `f(a)` and called with (a) a fresh temporary `f([[7]])` — the
  caller-temporary-must-survive case where rounds 9–11 died — and
  (b) a live caller variable `f(m)` with the original printed
  after; plus depth-3 variants.
- **Sentinel**: `e := [777]` allocated after the suspect and
  printed with original and suspect, so a use-after-free whose
  slot is reused is observable in stdout, not just under ASan.
- **Controls**: push-copy/shared-element, alias write, OOB
  (positive/negative), div/mod-by-zero, overflow wrap, div/mod
  sign, short-circuit, string/bool printing, recursion,
  break/continue, loop allocation.
- **Map producers** (8, v2.1.0): suspect `[7]` produced from
  `m := {"row": [7], "other": [8]}` by element read, `get_row`,
  `{"v": m["row"]}["v"]`, `wrap_map(m["row"])["v"]`, if-value, and
  the container forms `{"v": m["row"]}`, `wrap_map(m["row"])`,
  `[{"v": m["row"]}]`.
- **Map placements** (12 per producer): decl, decl + write-through,
  assign, second local, array container store, map literal value
  store, insert into `{}`, update replacing a counted value,
  delete from its map, push value, if-value, while-loop store.
  Plus 14 hand-written map shapes: for-keys store-out, loop-key
  escape after delete/drop, alias insert/delete, update with own
  value, growth under alias, delete-reinsert order, duplicate
  literal key, dynamic key from iteration, nested-map escape,
  delete through an array element, `stash_map`/`sink_map`.
- **Map return escapes** (12 bodies + 2 map-of-map): returned from
  `f(a)` called with a fresh temporary `f({"row": [7]})` and a
  live caller map, including a returned loop key whose temporary
  map dies at the call boundary.
- **Map controls** (14): printing (incl. escaped keys, empty,
  string/bool values), missing key, has/del, iteration order,
  dynamic key, alias write, mutate-during-iteration
  (insert visited, delete-current skips next), nested via index,
  growth sum, duplicate-key order.
- **For-name-reuse** (6, v2.1.2): a `for` variable of one kind
  followed by a same-name declaration of the other kind from an
  unknown-typed map get (map-element/array-element/key loops,
  nested shadowing, sequential loops, reuse inside a loop body) —
  audit F1, kind proofs are per-binding.
- **Foundation shapes** (8, v2.1.2): early return with heap locals
  live, break/continue with heap values, depth-4 escape and
  write-through, alias write-through, stash into a live container,
  returned element of a temporary.
- **Negatives** (8, v2.1.2): cycle rejection (`a[0] = a`, mutual,
  stash, map self/stash — load-bearing for RC), polymorphic
  container equality, and deep-nesting/flat-chain diagnostics
  (audit RC-1). Compile must fail cleanly with the named substring.
  Plus JSON mixing negatives and, since v3.10.0 CP5, float
  negatives: int/float mixing, non-finite/malformed float
  literals, polymorphic equality at float, float index.
- **Float shapes** (14, v3.10.0 CP5): literals, IEEE
  arithmetic/division-by-zero/NaN, fmod, comparisons,
  conversions, homogeneous arrays/maps, pinned/polymorphic
  functions, deterministic printing, JSON float kind and
  its strict-accessor runtime errors.

Bound statement: ≤2 helper functions + `main`, ≤~10 statements in
main, container depth ≤3, exactly one suspect value placed in exactly
one placement row per program, producers/placements from the fixed
lists above. The claim this supports is **"exhaustive to this
bound"** — every producer × placement cell, every return-escape
body × caller form — never unqualified proof of the compiler.
Programs with two interacting suspects, deeper nesting, or
placement compositions (container inside consumed argument inside
borrowing branch…) are outside the bound; the corpus and future
property tests (random programs from the same grammar, §4 item 5)
cover part of that space, and the placement-table audit (§4
item 1) is what covers the rest on paper.

Known evidence gaps, re-scoped explicitly (audit RC-3): there is
no instrumented-allocator/poison oracle (leak evidence is the
memory cap + sentinel stdout), string lifetime coverage is thin
(strings are literals/interned keys today), and the bound above
covers a fraction of the foundation §4.5 cell estimate — the
claim stays "exhaustive to this bound", with these gaps named,
not closed by assertion.

## Leak mode

`--leak` adds 48 loop-amplified variants (18 array + 8 map + 8 JSON incl. 2 >=16-key hash-index shapes + 4
deep-nesting past the old shape word's ~62-level overflow ceiling
(array/map/mixed/polymorphic depth 70, audit F2) + 1 F1
for-name-reuse leak shape + 2 error-ergonomics shapes
(v3.6.0) + 2 JSON-construction shapes (v3.7.0: both
json_set branches + json_push, and a >=16-key copy whose
rebuilt hash index must free exactly once) + 2 CP4
data-structure shapes (map hash index, push reuse) + 3 CP5
float shapes (float array/map, JSON float, float %/push)):
the suspect shape
repeated 4× per iteration (locals renamed per repeat — Grass
rejects redeclaration) for 200,000 iterations, run under
leak enforcement (default cap 16384 KB): `ulimit -v` (RLIMIT_AS)
where a trivial probe program can start under the cap, else —
Termux/Android, where bionic/Scudo VA reservations exceed the cap
before `main()` (v2.0.0 phone evidence: capped tests exit 2, empty
stdout) — peak-RSS-growth polling of `/proc/<pid>/status` VmRSS
with allowance cap/2, since leaked blocks are touched and grow
resident memory however much VA was pre-reserved. The harness
prints the chosen mode; `GRASS_LEAK_CAP_MODE=va|rss` forces one.
If neither can run, the leak program fails loudly, never silently.
Expected stdout is
oracle-derived: the oracle runs 1,000- and 2,000-iteration
versions, linearity of the printed total is verified, and the
total is scaled to 200,000 (the compiled program runs the full
loop; a Python oracle at 800k suspect allocations per program
would dominate harness runtime).

Calibration (v1.0.6, measured): the flat control
`leak_flat_literal` passes at a 6144 KB cap; the documented
nested-element leak `leak_nested_literal` fails
(`grass: out of memory`) at every cap up to 24576 KB and passes
at 32768 KB. 16384 KB sits inside that wide window: a program
leaking one small block per suspect allocation
(≈800k blocks) cannot pass, and a flat program has ~10 MB of
headroom. Leak failures are reported separately from correctness
failures. `--allow-leak FILE` (one program name per line, `#`
comments) marks named leak failures as allowed — that is where
the announced (b)(1) unproven-type-element corner goes if RC
retains it, so the allowance is explicit and reviewable, never a
silent skip. (RC as shipped needs no allowance: shape tagging is
exact, so the gate is 618/618 with zero allow-leak entries.)

## Integrating into the test suite

Integrated since v2.0.0: `scripts/test.sh` runs the harness after
the Go tests, against the release `grassc` it just built:

```bash
python3 harness/enumerate.py --grassc "$GRASS_GRASSC" --corpus --leak --jobs 2
```

A missing `python3` fails the suite loudly (Termux:
`pkg install python`), same rule as a skipped Go test. Full run is
~20–60 s on this VM (618 programs; compiles dominate). For a fast
inner loop use `--limit 60` (~5 s) or drop `--leak`/`--corpus`
(partial runs print a PARTIAL RUN banner and are not the gate).
Default `--jobs 2` (v2.1.3): at `--jobs 4` the deep-70 leak
shapes timed out under CPU contention (526–528/529 on a
1.5-CPU VM; the phone is slower), so the deep shapes also run
20k iterations instead of 200k — their per-iteration leak is
~70 blocks, still an order of magnitude past the cap if inner
blocks leak — and leak runs get a 60 s timeout. The harness
exit code is the gate: acceptance is 618/618 with no
`--allow-leak` entries. When a new audit round lands, add its
triggers to `corpus/` and, if it found a new placement composition,
a producer/placement row to `enumerate.py` — the bound statement
above must be updated in the same change.
