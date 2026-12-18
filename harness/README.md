# Grass RC proof harness

Artifacts 3–6 of OWNERSHIP-FOUNDATION.md §4: an independent oracle
interpreter, an exhaustive-to-a-bound small-program enumeration, a
leak mode, and the audit-round regression corpus. Built and proven
against v1.0.6 **before** any RC implementation exists — see
`V106-RESULTS.md` (it catches all round-11 HIGHs). Extended with
map shapes in v2.1.0 (500 programs). No compiler code is touched
by this directory.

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
  `grass: index <i> out of bounds (array length <n>)` to stdout and
  exits 1, arrays print one level (`[1, 2]`). Maps (v2.1.0):
  string keys, insertion order, missing key prints
  `grass: key not found: "<key>"` and exits 1, maps print one
  level (`{"a": 1}`, keys quoted/escaped), `for k in m` is a live
  index walk (inserts visited, deleting the current key skips the
  next). Step limit (default 5,000,000) exits 124. Supports fn
  defs (`=>` and block, `return`, recursion), `main`,
  `:=`/`let`/`let mut`/assign/index-assign, if/else/else-if
  (statement and expression), while, for-in, break/continue,
  print, int/string/bool/array/map literals, indexing, `len`,
  `push`, `has`, `del`, arithmetic/comparison/`&&`/`||`/unary,
  `#` comments.

  ```bash
  python3 harness/oracle.py examples/sieve.grass
  python3 harness/oracle.py harness/corpus/r11_sec1.grass   # [7]/[7]/[777]
  ```

- `enumerate.py` — generates the program list deterministically,
  computes expected stdout/exit with the oracle, compiles each
  program with a given `grassc` in a temp dir outside the repo,
  runs it (timeout, capped output), compares stdout + exit code.
  Python stdlib only.

  ```bash
  python3 harness/enumerate.py --grassc compiler/target/debug/grassc
  python3 harness/enumerate.py --grassc <path> --corpus --leak \
      [--limit N] [--json out.json] [--allow-leak FILE] \
      [--leak-cap-kb KB] [--jobs N] [--list]
  ```

  Exit code is nonzero iff there are failures (allowed leaks
  excluded). Summary prints total/pass/fail and leak failures
  separately; each failure shows source, expected vs actual.

- `corpus/` — 50 trigger programs: 44 audit shapes, rounds 4–11
  (`r<round>_<id>.grass`), plus 6 map shapes (`map_*.grass`,
  v2.1.0); expected output from the oracle, never hand-written.
  See `corpus/README.md` for sources and the
  compile-error-by-design shapes deliberately skipped.

- `V106-RESULTS.md` — the proof run against v1.0.6.
- `V200-RESULTS.md` — the acceptance run against v2.0.0 RC.

## Enumeration bound (what "exhaustive" means here)

424 generated programs, from a template grammar covering every
reference-placement row:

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

## Leak mode

`--leak` adds 26 loop-amplified variants (18 array + 8 map): the suspect shape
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
exact, so the gate is 500/500 with zero allow-leak entries.)

## Integrating into the test suite

Integrated since v2.0.0: `scripts/test.sh` runs the harness after
the Go tests, against the release `grassc` it just built:

```bash
python3 harness/enumerate.py --grassc "$GRASS_GRASSC" --corpus --leak --jobs 4
```

A missing `python3` fails the suite loudly (Termux:
`pkg install python`), same rule as a skipped Go test. Full run is
~20–50 s on this VM (500 programs; compiles dominate). For a fast
inner loop use `--limit 60` (~5 s) or drop `--leak`. The harness
exit code is the gate: acceptance is 500/500 with no
`--allow-leak` entries. When a new audit round lands, add its
triggers to `corpus/` and, if it found a new placement composition,
a producer/placement row to `enumerate.py` — the bound statement
above must be updated in the same change.
