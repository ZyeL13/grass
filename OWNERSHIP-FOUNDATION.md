# Ownership Foundation Audit

Status: design record; IMPLEMENTED as v2.0.0 on 2026-12-16
(harness-first: `harness/V106-RESULTS.md` proves the gate against
v1.0.6, `harness/V200-RESULTS.md` records 334/334 under RC; §6
records the tagging deviation from stage (b)(1)). Maps added
v2.1.0 (§7); the first independent audit of RC+maps (v2.1 audit,
target v2.1.1) REJECTED on F1/RC-1/F2/RC-3, fixed in v2.1.2
(§8); its re-audit PASSED WITH WARNINGS and v2.1.3 (§9) is the
warnings fix round; its first phone test run sat 23+ minutes
with no output, v2.1.4 (BUILD-REPORT §36) bounds test.sh
against silent hangs, and its phone run pinpointed an RSS
pipe deadlock fixed in v2.1.5 (BUILD-REPORT §37), phone
v2.1.5 verified green 2026-12-18, its re-audit PASSED WITH
WARNINGS (test.sh interrupt path, recursion fallback on small
host stacks, quadratic deep-type repeated use), and v2.1.6
(BUILD-REPORT §38) fixes those three — re-audit and phone
v2.1.6 verification pending
(phone v2.1.1 verified 2026-12-18, harness 500/500 RSS; phone
v2.1.2 toolchain verified, suite not run). Sections 1–5
are the historical v1.0.6 audit verbatim: their semantics
(provenance, clones, declared leaks, dialog) were replaced, not
preserved, by §6. Written 2026-12-16 after
audit round 11 (REJECT, 3 execution-confirmed HIGHs), the seventh
consecutive REJECT (rounds 4–11; round 4 was v0.6.0). Directive:
stop patching triggers one by one; re-audit the model from the
foundation and prove the invariant before implementing.

Current state being audited: v1.0.6, `compiler/src/borrow.rs`
(3,666 lines), provenance tracking with risk/containment markers,
function summaries, boundary deep-clone / declared-leak, CloneFree,
joins. 201 tests green. Every round's headline shapes close; a HIGH
remains one boundary deeper, usually in the mechanism the previous
fix introduced.

## 1. Why the current model fails structurally

### 1.1 The state space it must track

The analysis must answer, for every array value at every program
point, "who frees this, and who else can observe it?" It encodes
the answer in the product of:

- **Position** (`Pos`, 7 variants): Owning, Borrowing, ReturnedArg,
  ReturnedBorrowed, BorrowedResultArg, BorrowingBranch, ForArray.
  Each was added by a specific audit round (M1/M2, SEC6-4, SEC7-2,
  SEC9-3). Position is not a property of the value; it is a property
  of the *context the value is travelling through*, and contexts
  compose: a value can be a container element inside a consumed
  argument inside a borrowing `if` branch inside a `for` array.
  The enum names 7 points in a space that is really a stack.
- **Provenance** (`Prov`, 5 variants): NonArray, Fresh, Var(name),
  Borrowed(sources), AliasVars(names) — where `sources`/`names` are
  unbounded vectors mixing three kinds of entries: plain variable
  names, `\0risk:<name>` markers (round 9), `\0borrow:<name>`
  markers (round 10), plus the `\0fresh-temp` sentinel (round 6).
  Provenance is a set-valued fact squeezed into a string list.
- **Per-variable state** (`VarState`, 10 fields): is_array, init,
  moved (3), own (3), moved_to, borrowed_from, exact_alias_of,
  exact_param, ty, leak_declared, risky_from. Joins must widen
  every field correctly; round 7 (SEC7-1) was one field
  (`exact_alias_of`) joined by union instead of intersection.
- **Function summaries**: per-parameter `Usage` (4 values, so
  4^params combinations) × `RetProv` (6 values: NonArray, Fresh,
  Borrowed, FreshBorrowed, AliasParams, AliasAny). FreshBorrowed
  was added in round 10 and is the round-11 HIGH (SEC11-1).
- **Boundaries** (~8 kinds): return, decl/assign store, consumed
  call argument, index-assign, push value, push base, container
  element, for-array — each with its own gate over
  position × provenance × type-provenness, deciding clone /
  declared-leak / move / borrow / free-temp / suppress-drop.
- **Type provenness**: whether the value's type is proven concrete
  (cloneable) — itself context-dependent, because HIR types freeze
  before unification pins them (SA8-2), so `effective_ty` must
  reconstruct proof from the value, its elements, or the target —
  and round 10 (SA10-1) showed it reconstructing proof from an
  *unrelated argument*, cloning a length out of a non-pointer.

`expr()` alone is ~1,000 lines of transfer rules over this product.
No human or model holds the whole product in mind; each audit
round samples it adversarially and finds an unhandled cell.

### 1.2 Where information is lost

Three loss points are structural, not bugs:

1. **Summaries are lossy by design.** A summary must compress
   everything a function does with a parameter into 4 usage values
   and everything about its result into 6 return values. Facts
   that do not fit are dropped, and every dropped fact has been a
   HIGH: "consumed argument stored *outside* the result"
   (SA11-3, `stash`), "returned variable contains risky elements"
   (SA11-2, `risky_from` preserved in state, lost in summary),
   "result is a borrowed element, not a fresh outer block"
   (SEC11-1, FreshBorrowed cannot distinguish `[a[0]]` from
   `[a[0]][0]`). The fix each time is a new summary value or
   marker; the new value then needs correct handling at every
   caller boundary kind, and one boundary kind gets it wrong.
2. **Containment launders.** Provenance describes the outer value.
   The moment a borrowed element is *contained* (`[a[0]]`,
   `wrap(a[0])`, `c[0] = a[0]`), the outer value is genuinely
   Fresh and the danger moves one level in, where provenance
   cannot see it. Rounds 9–11 are this single fact recurring:
   risk markers (9), containment markers (10), and then markers
   lost at summary/escape boundaries (11). A tree-shaped fact
   (which elements alias what, at what depth) is being tracked by
   a flat annotation on the root.
3. **Joins erase.** `join_prov`/`join_state`/`join_ret` must widen,
   and widening destroys exactly the distinctions the boundaries
   later need (exact alias vs element borrow, fresh outer vs
   borrowed element, owned vs ambiguous). Every widening is safe
   only if every consumer treats the widened value conservatively;
   the consumers are ~8 boundary gates × 7 positions, each
   written at a different round.

### 1.3 Why each fix introduces its own HIGH

The pattern across rounds 4–11 is consistent: the fix adds a
mechanism (borrower sources, exact-alias tracking, declared-leak,
risk markers, containment markers, FreshBorrowed, CloneFree,
MoveNullIf), the mechanism is correct at the shapes that motivated
it, and it is wrong at an adjacent shape because its precondition
is a provenance fact that some other path does not establish.
CloneFree frees "ownerless" outers — ownerless-ness is a
provenance claim (SA10-2, SEC11-1). Declared-leak must suppress
frees *and* drops *and* caller temporaries — suppression is a
whole-program obligation discharged locally (SA8-2, SA9-3,
SEC10-2, SA11-2/3). The compiler is maintaining a distributed
invariant ("exactly one owner, freed exactly once, after last
use") through local annotations, with no single place where the
invariant is stated in a checkable form. That is the structural
failure. More markers will not fix it; they enlarge the product.

A secondary structural cost: announcement honesty. "Announced,
never silent, no shape exceptions" has been broader than the
artifact every round since round 8, because enumerating every
leak/clone site is the same product-space problem.

## 2. Candidate models

Common ground: arrays are heap blocks `[length][elem…]`, elements
are uniform i64 words (int / bool / string pointer / array
pointer), functions are compiled once (polymorphic, untyped),
types are Hindley–Milner with occurs check. One fact matters for
several candidates and was verified against v1.0.6: **reference
cycles are impossible**. `a[0] = a`, mutual `a[0]=b; b[0]=a`, and
the polymorphic `stash(a, a)` are all type errors, because a
cycle needs a type `T = Array<T>` and the occurs check rejects
infinite types. Every array value is a finite tree of blocks
(possibly with shared subtrees — a DAG, never a cycle).

### a. Clone-on-store / value semantics

Every store, return, and argument pass of an array deep-clones it
(or copy-on-write over a shared block). No provenance tracking;
aliasing is never observable except through the variable itself.

- **Invariant:** no two variables, elements, or temporaries ever
  point into the same block; every block has exactly one
  reference, freed when that reference dies. Falsifiable by any
  write-through observation.
- **Must prove:** every store-like operation clones (a syntactic
  checklist over HIR node kinds — small), and the clone is deep
  (by type depth).
- **Proof method:** exhaustive small-program enumeration against
  a value-semantics oracle interpreter; the checklist is finite
  and auditable by inspection.
- **Semantics impact:** large and visible. Write-through dies:
  `row := m[0]; row[0] = 99` no longer changes `m`;
  `dialog.grass` prints `[1]/[5]` unconditionally (the clone
  strategy becomes the only semantics); `stash(c, v)` becomes a
  no-op on the caller's `c`. Programs that mutate through an
  alias — a normal scripting idiom — silently change meaning.
  This is a language change, not a compiler change.
- **The unknown-type problem:** deep clone needs the element
  type. For polymorphic values (`fn id(x) => x` stored at an
  unknown type) the compiler cannot clone what it cannot prove
  is an array — today this is exactly where declared-leak
  lives. Clone-on-store must either leak-and-alias those
  (invariant false, semantics inconsistent by type provenness —
  the current disease in miniature), tag values at runtime, or
  monomorphize. COW additionally needs a refcount header, at
  which point it is candidate (b) with extra steps.
- **Size/perf/leaks:** borrow.rs mostly deleted; clone codegen
  exists. Perf worst of the candidates: every argument pass of
  a large array copies it, on a phone, in automation loops.
  Leaks: none if the unknown-type problem is solved; unsolved,
  it leaks precisely the polymorphic escapes.

### b. Reference counting

Every array block carries a header `[refcount][length][depth]`
(depth = nesting depth of array elements, 0 for scalar elements;
strings are static and never counted). Retain when a reference
is created (store into variable/element, return, argument pass
that keeps it), release when a reference dies (reassignment,
scope end, element replacement, temporary end). Release
decrements; at zero, release elements (if depth > 0) and free.
No provenance, no summaries, no positions: the rule is local to
each reference-creating/destroying operation.

- **Invariant:** at every program point, each live block's
  refcount equals the number of live references to it (variable
  slots + array elements + in-flight temporaries), and a block
  is freed exactly when that count reaches zero. Falsifiable by
  a debug build that audits counts against a shadow reference
  census, and by any UAF/double-free under ASan.
- **Must prove:** (i) retain/release placement is balanced on
  every path — a per-operation checklist, not a per-shape
  analysis; (ii) cycles cannot form, so counts reach zero —
  already guaranteed by the type system (verified above), but
  this becomes a load-bearing language guarantee that must be
  documented and regression-tested; (iii) element release is
  sound: depth in the header, not static type, decides whether
  elements are arrays, so polymorphic containers release
  correctly without type proof.
- **The unknown-type problem, honestly:** retain/release can
  only be emitted where the value is *proven* to be an array;
  retaining an integer as a pointer is the SA10-1 crash. For
  values of unproven type (polymorphic parameter stored,
  unknown-typed return), the compiler must not retain — and
  then must not release either. Two sound options:
  (1) *Declared leak, shrunk:* an unproven value stored into a
  container marks that container's elements as not-counted
  (a header flag); releasing the container frees the outer
  block only, elements leak, announced once. The leak surface
  shrinks from "every boundary shape" to "polymorphic values
  stored into containers" — one rule, one announcement site.
  (2) *Monomorphization:* compile each function per concrete
  instantiation type; then every value's type is proven
  everywhere and RC is exact, no leaks at all. Instantiation
  set is finite (a recursive call at a strictly larger type
  would need an infinite type). Cost: a real change to
  types.rs/codegen, code size growth, and new failure modes
  (instantiation explosion on adversarial programs needs a cap
  and a fallback). This is the clean end-state; (1) is the
  shippable first step and (2) can replace it later without
  semantic change.
- **Semantics impact:** none observable. Aliasing, write-through,
  `stash`, dialog example under leak strategy (`[5]/[5]`) — all
  preserved exactly. Use-after-move errors disappear as a
  concept: `b := a; print(a)` becomes legal and prints the
  array (a relaxation; previously-rejected programs compile —
  see §5). Borrowed elements stay valid because the element
  reference is counted, not because nested freeing is absent —
  the load-bearing leak is retired, nested arrays are freed
  fully and recursively.
- **Size/perf/leaks:** borrow.rs (3,666 lines) is replaced by a
  placement pass an order of magnitude smaller (retain/release
  at syntactic sites + scope-end releases; no summaries, no
  joins, no fixpoint). Codegen: header grows by two words,
  retain/release are inline increment/decrement + conditional
  recursive release (a runtime helper emitted per depth or one
  recursive helper using the header depth). Perf on phone:
  a few instructions per reference operation; no copying;
  strictly cheaper than today's boundary clones. Leaks: zero
  under monomorphization; under option (1), only unproven-type
  elements stored into containers, announced.

### c. Arena / leak-all, drop only proven locals

Never free anything that escapes its function; free only locals
proven non-escaping. Documented bounded leak.

- **Invariant:** a block is freed only if no reference to it can
  outlive the freeing scope. Falsifiable by UAF under ASan.
- **Must prove:** the escape analysis — which is provenance
  tracking again, smaller but the same species: "proven
  non-escaping" through calls needs summaries, and summaries
  are where rounds 9–11 died. The degenerate form (free
  nothing at all) proves trivially and leaks everything.
- **Semantics/perf/leaks:** semantics preserved; perf best;
  leaks unbounded in loops that allocate escaping arrays —
  `while` building a result per iteration, the core automation
  shape, grows memory until the phone kills the process.
  "Bounded" is false for exactly the programs Grass exists for.
  Rejected except as the fallback inside (b)(1).

### d. Keep provenance, prove it

Formalize borrow.rs as abstract interpretation: define the
lattice (Prov × VarState × Summary), prove transfer functions
monotone and sound w.r.t. a concrete semantics.

- **Invariant:** the abstract state over-approximates ownership
  on every path; drops are inserted only where the abstraction
  proves unique ownership. Falsifiable in principle by a
  counterexample program — which is what audit rounds keep
  producing.
- **Feasibility, honestly:** the lattice is not currently a
  lattice — Prov source lists mix names and markers with ad-hoc
  join rules, summaries are computed by widening from a seed
  with no stated concretization, and the transfer function is
  1,000 lines of context-sensitive rewriting (it inserts clones,
  strips temps, suppresses drops — it is a program
  transformation, not just an analysis). Proving this sound is
  a research-grade formalization (concrete semantics for Grass,
  simulation relation, mechanized or paper proof over every
  transfer rule), and every future feature re-opens it. For a
  solo builder shipping through AI, the proof would be written
  by the same process that wrote the bugs. Not feasible as the
  foundation; the enumeration harness in §4 applied to the
  current model would just be audit round 12 with better tools.

### e. Other options considered

- **Tracing GC:** invariant and proof burden similar to RC but
  strictly larger implementation (roots, stack scanning,
  pauses); cycles don't exist so tracing buys nothing over RC.
  Rejected.
- **Region/arena per function call:** return values must escape
  the region — copying at return is clone-on-store for returns
  only; same unknown-type problem. Rejected.
- **Rust-style borrow checker with lifetimes:** changes the
  language surface (annotations or inference failures users must
  debug), contradicts "as easy as Go", and the checker itself
  is the same class of analysis that is failing. Rejected.
- **Monomorphization + ownership (no RC):** exact types make
  clone-on-store and provenance both easier, but ownership
  still needs the product-space analysis. Monomorphization's
  value is as RC's exactness upgrade, (b)(2). 

### Comparison

| | invariant locality | semantics change | unknown-type | leaks | impl. size |
|---|---|---|---|---|---|
| a clone-on-store | syntactic | **yes, write-through dies** | unsolved | none if solved | small |
| b RC | syntactic | none | shrunk leak, or exact via monomorphization | none / announced corner | small–medium |
| c arena | analysis | none | n/a | **unbounded in loops** | tiny |
| d prove provenance | whole-program | none | current | current | research-grade |

## 3. Recommendation

**Reference counting (b), staged: (b)(1) first — header
`[refcount][length][depth]`, retain/release at syntactic sites,
unproven-type elements stored into containers leak announced via
a header flag — with monomorphization (b)(2) as a later,
semantics-preserving exactness upgrade if the announced corner
ever matters in practice.**

Reasoning, tied to Grass's identity:

- *Compiled scripting for automation/agentic workflow on
  Android:* automation code mutates through aliases (`stash`
  shapes, building a result array and filling it through helper
  functions) and runs loops for a long time on a phone. RC is
  the only candidate that preserves the first and bounds the
  second. Clone-on-store breaks the idiom; arena leaks the loop.
- *"A language that asks before it assumes":* under RC there is
  no ambiguous-ownership trade-off to ask about — sharing is
  always safe and always the semantics. The dialog's three
  strategies (clone/leak/reject) collapse into one correct
  behavior. **The decision system retires:** `--interactive` /
  `--strict` / `grass.policy` become accepted-but-inert (with a
  one-time note) for compatibility, or are removed in the same
  major bump (§5); `boundary-clone` and `declared-leak`
  decisions mostly disappear, leaving at most the (b)(1)
  unproven-element announcement. This is a real loss of a
  signature feature and should be stated as such: the compiler
  stops asking because there is nothing left to assume. If
  "asks before it assumes" is to survive, it should move to
  decisions that are genuinely the user's (cost limits, effect
  permissions for the agent arc), not memory safety — human
  confirmation never replaces the safety proof, and under RC
  the proof no longer needs the human.
- *Compiler shows the cost:* RC cost is uniform and statable in
  one README paragraph (header words, retain/release per
  reference operation, recursive release). Today's cost story —
  boundary clones here, declared leaks there, announced when
  the enumeration is complete — has been falsified seven
  rounds running. A cost that fits in a paragraph is a cost
  that can be kept honest.
- *Trust before agency:* the invariant is local and mechanically
  checkable (§4). An agent generating Grass code cannot produce
  a program that dangles, because there is no ownership
  discipline for generated code to violate — use-after-move,
  the error an agent would hit constantly, ceases to exist.

## 4. Proof plan, before implementation

"Proven" here cannot mean formal proof of the compiler; no
candidate offers that at this scale, and claiming it would
repeat the README overclaim pattern. The strongest honest claim
available: **the invariant is stated in one sentence, the
placement rules are a finite syntactic checklist, and both are
verified by exhaustive enumeration over a bounded program
fragment plus property testing over generated programs, with an
oracle that does not share code with the compiler.** Dynamic
detection (ASan/Valgrind/fuzz) is evidence, not proof; the
enumeration is what turns evidence into a bounded guarantee.

Artifacts, in order, before any implementation:

1. **Invariant + placement table.** One page: the invariant
   (§2b), the header layout, and a table of every HIR node kind
   × {creates reference, destroys reference, neither} with the
   retain/release emitted. The table is the spec; implementation
   is transcription. Any HIR node not in the table is a spec
   bug found on paper.
2. **Cycle-impossibility regression tests.** The three verified
   shapes (`a[0]=a`, mutual, `stash(a,a)`) plus generated
   variants, locked as type-error tests — the type system's
   occurs check is now load-bearing for memory safety and must
   be defended as such.
3. **Oracle interpreter.** A tree-walking interpreter for Grass
   with plain shared-reference semantics (Python-hosted is
   fine), written from the README, sharing no code with
   borrow.rs/codegen. It defines observable semantics:
   stdout, exit code, write-through behavior.
4. **Exhaustive small-program enumeration.** Generate all
   programs up to a small bound (e.g. ≤6 statements, ≤2
   functions, array depth ≤3, from a template grammar covering
   every placement-table row: decl, assign, index-assign,
   container, push, call in every position, return, if-value,
   for, while with bounded iterations). For each: compile, run
   under ASan (or a debug runtime that poisons freed blocks and
   audits refcounts against a shadow census at exit — every
   block freed exactly once, count never negative, no live
   block unreachable-but-unfreed except announced (b)(1)
   corners), compare stdout/exit against the oracle. The
   enumeration bound and program count are reported with the
   result; the claim is "exhaustive to bound N", never
   "proven" unqualified.
5. **Property tests over generated programs.** Random programs
   from the same template grammar at larger sizes, same oracle
   + audit checks, in the permanent suite (replacing the
   sentinel-shape tests, which are leak-blind and shape-bound).
6. **Audit-shape regression corpus.** Every trigger program
   from rounds 4–11, run against the new model, expected
   output from the oracle. These become ordinary tests, not
   the design driver.

Acceptance gate for implementation: artifacts 1–3 exist and are
reviewed; 4–6 are built against the *spec* (they fail against
v1.0.6 in known ways) before the placement pass is written, so
the harness is proven to catch the current model's failures
before it is trusted to bless the new one.

## 5. Migration

- **Grammar:** unchanged. The v1.0 grammar freeze holds; no new
  syntax. What changes is semantics of ownership, which the
  freeze did not promise — but README's stability claim ("what
  exists is tested, known limits are leaks") must be rewritten,
  and honesty requires a **major version bump (v2.0.0)**: a
  memory-model change that retires the dialog is not a patch,
  even though every currently-compiling program keeps its
  observable behavior (modulo the dialog example, below).
- **What breaks:**
  - `examples/dialog.grass`: prints `[5]/[5]` always (today's
    leak strategy); clone-strategy output `[1]/[5]` is no
    longer obtainable. Example rewritten or retired.
  - `examples/ownership.grass`: move semantics narration is
    wrong under RC; `b := a` shares, `a` stays usable. Rewrite
    as the RC proof program (aliasing, write-through, loop
    allocation freed per iteration — now including nested).
  - Use-after-move compile errors disappear: programs rejected
    today compile. Golden diagnostics for move errors are
    deleted; this is a relaxation, but any test or doc promising
    the error must change.
  - `grass.policy`, `--interactive`, `--strict`: inert or
    removed (decision needed; inert-with-note is kinder to
    existing projects, removal is cleaner at a major bump).
    Decision JSON kinds `ambiguous-ownership`, `boundary-clone`
    disappear; `declared-leak` survives only for the (b)(1)
    corner, if at all.
  - README ownership/dialog/limits sections and ROADMAP stage 5
    rewritten; BUILD-REPORT gains the foundation section with
    enumeration bound and counts.
- **Test suite reuse:** lexer/parser/types/codegen tests carry
  over unchanged. borrow.rs tests (the audit-shape corpus) are
  replaced by §4 artifacts 4–6, with round 4–11 triggers kept
  as regression programs. Go CLI tests shrink with the dialog.
  The 201-test count will drop before it rises; report the new
  count plainly, not as a regression or a triumph.
- **Phone:** header growth and retain/release are plain integer
  ops; no new dependencies, no runtime library. build-termux
  unchanged. Phone verification still required before claiming
  the new model runs on Termux — as with v1.0.6, not verified
  until a screenshot says so.

## 6. Implementation design (v2.0.0, decided 2026-12-16)

> Encoding note (added v2.2.5): the depth encoding in this
> section (`[refcount][length][depth]`, tag `-1`/`>= 0` =
> array depth) is **superseded** — §7 generalized depth to a
> shape word for maps, and §8 bounded that shape to 0..=3
> (kind bit + counted-children bit; JSON later took shapes
> 4/5, §11). The invariant, store rule, and placement table
> below stand; read "depth" as the historical v2.0.0 form of
> the shape/tag mechanism, not the current encoding.

Deviation from §3 stage (b)(1), recorded honestly: the header-flag
declared leak is **not** sound as stated, because an unproven value
can escape to a counted consumer more than once (`b := a[0]` then
`use(b); use(b)` where `use` takes a proven array): each counted
consumer releases the one protecting reference, so the second
release underflows. Announcing the leak does not fix the count.
The shipped design therefore closes the corner exactly instead of
leaking it:

- Header `[refcount][length][depth]` as §2b. Depth decides element
  release; no flag, no declared leak.
- Values whose type is not proven (polymorphic parameter/local/
  return/element) travel with a **runtime depth tag** beside the
  word: `-1` = scalar/string (not counted), `>= 0` = array of that
  depth. Tag slots/arguments/returns exist only for unproven
  values; proven arrays and scalars stay one word.
- Retain/release of an unproven value is conditional on its tag.
  Every escape retains again, so duplicate escapes are exact.
- Container depth is set at construction: statically when the
  element type is proven, from the element tag when it is not
  (`[x]`, `push(a, x)`, `c[i] = x` update depth from the tag).
- Invariant (§2b) holds with no leak corner: refcount equals live
  references (slots + elements + temporaries + in-flight
  arguments/returns), free exactly at zero. Monomorphization
  (§2b option 2) is no longer needed for exactness; the tag is
  the exactness mechanism, at the cost of one extra word in
  flight for polymorphic values only.

Placement table (HIR node × reference effect). "Store" means
decl/assign slot, container element, push value, index-assign
value, call argument, return value — one rule for all stores:
owned transfers, borrowed retains (conditional on tag if
unproven), scalar does nothing.

| node | creates | destroys |
|---|---|---|
| array literal / push | block rc=1 (owned); elements stored; push copies retain elements if depth>0 | push base temporary after copy |
| variable / index read | borrowed reference (tag from slot / container depth) | — |
| call | result owned (tag if return unproven); arguments stored into parameters | argument temporaries after call |
| if value | materialised owned temporary; branches stored into it | branch temporaries inside branch |
| decl / assign | new value stored | old slot value released (conditional on old tag) after new is retained |
| index-assign | value stored into element; depth updated | old element released if depth>0, after bounds check and new retain |
| for | array retained into hidden slot; element stored into loop var each iteration | previous element, then loop var + hidden array after loop (and on return) |
| while / if condition, print, len, index base, push base | transient use | owned temporary released after use (conditional on tag) |
| return / function exit | return value stored to caller | all locals + parameters released (conditional on tags) after return value retained |
| main exit | — | all locals released |

Dialog/policy retire (§3): `--interactive` / `--strict` /
`grass.policy` are accepted but inert with a note; decision JSON
is always empty. Use-after-move errors disappear. Grammar
unchanged; major bump v2.0.0.

## 7. Maps extension (v2.1.0, decided 2026-12-18)

> Encoding note (added v2.2.5): the exponential shape
> encoding in this section (`2 * (child_tag + 1) + kind`) is
> **superseded** by §8's bounded shape 0..=3 — it wrapped
> i64 at ~62 nesting levels and leaked silently (F2). The
> exactness argument below (kind bit + counted-children bit
> are the load-bearing facts; release recurses through child
> headers) is what §8 kept; the deeper bits and the
> `shape / 2 - 1` child-tag derivation are historical.

Maps were built before the independent audit of §6, by the owner's
choice; the audit covers this section too. The design goal was to
change the invariant's *vocabulary* as little as possible: one
store rule, one tag mechanism, one release helper, now over two
container kinds.

- **Shape word replaces depth.** The header's third word and the
  runtime tag of an unproven value now hold a *shape*:
  `-1` = scalar/string (not counted); a container shape is
  `2 * (child_tag + 1) + kind`, kind 0 = array, 1 = map
  (`Array(Int)` = 0, `Map(Int)` = 1, `Array(Map(Int))` = 4, …).
  Children are counted references iff `shape >= 2`; the child tag
  is `shape / 2 - 1`. One recursive `grass.release` therefore walks
  arrays and maps nested in any order, deciding per block from
  that block's own header.
- **Exactness argument.** Two bits of every header must be exact,
  and are: the kind bit (this block is an array or a map — known
  statically at every construction) and the child-counted bit
  (`shape >= 2` — set from the proven child type, or from the
  stored value's runtime tag when the child type is unproven).
  Deeper shape bits may *understate* nesting when a child type was
  unproven at construction; that is harmless because release
  recurses through each child's own header, never through the
  parent's deeper bits. The tag a reader derives from a container
  (`shape / 2 - 1`) may likewise understate, and is only ever used
  for conditional retain/release of that child value itself, where
  the counted/not-counted distinction is the exact part.
- **Shape-from-value replaces max-depth.** v2.0.0 index-assign and
  push took `max(old depth, value depth)`. v2.1.0 sets the header
  shape from the stored value alone. Sound because every other
  element/entry shares the value's type instantiation — if the
  value's tag says its children are counted, so are theirs; if it
  says scalar, theirs are scalar too — and an empty container has
  no elements to disagree. The harness's update/insert/delete
  shapes are the check on this reasoning.
- **Map layout.** Header block
  `[refcount][length][shape][capacity][entries_ptr]` (length and
  shape at the array offsets, so `len` and tag derivation are
  shared code) plus a separate entries buffer of
  `[key_ptr][value]` pairs in insertion order. The buffer is
  separate so insert growth (doubling) reallocates entries without
  moving the header aliases point at — write-through insert is
  safe. Lookup/insert/delete/has are a linear scan with `strcmp`:
  O(n), stated, no hash table yet.
- **Key ownership.** Keys are copied into map-owned storage on
  insert (any string expression may be a key; the copy never
  dangles), kept on update, freed on delete and on map drop. Key
  copies are not references and are not counted. Iterated keys are
  the one escape hazard: a `for k in m` key pointing into the
  map's copy would dangle if stored and the map then mutated or
  dropped, and strings are otherwise static/non-RC. Loop keys are
  therefore **interned**: `grass.intern` returns a deduplicated
  process-lifetime copy, so a stored/returned key is always safe.
  The intern table is never freed; its bound today is the distinct
  string literals in the program, because strings originate only
  from literals and map keys derived from them — there is no
  string construction or input yet. When dynamic strings/JSON
  arrive, that bound breaks and this must be revisited (RC strings
  or another ownership design); it is a stated limitation, not a
  hidden leak.
- **Cycles stay impossible.** `T = Map<T>` is rejected by the same
  occurs check as `T = Array<T>`, directly, mutually, and through
  a polymorphic stash (tested). No cycle collector.
- **Evaluation order.** A map get materialises immediately into a
  retained temporary: the missing-key error fires at the right
  point, and a later subexpression deleting the entry cannot free
  the value being used. `has`/`del` likewise materialise at once,
  so `del`'s side effect cannot drift after later subexpressions.
  Literal entries evaluate key-then-value, left to right; a
  duplicate key is an update (old counted value released exactly
  once, first position kept).

Placement rows added to the §6 table (same store rule):

| node | creates | destroys |
|---|---|---|
| map literal | header+entries rc=1 (owned); values stored per entry (duplicate key releases the replaced value) | — |
| map get `m[k]` | owned temporary (retained if counted; missing key exits 1) | temporary after use / on store transfer |
| map put `m[k] = v` | value stored; key copied on insert; shape set from value | old value released if counted, after new retain |
| `has` / `del` | bool temporary; del removes in place | deleted key copy freed, counted value released |
| for over map | map retained into hidden slot; interned key stored into loop var | loop var + hidden map after loop (and on return); interned keys never freed (bounded, above) |
| map drop (rc=0) | — | key copies freed, counted values released recursively, entries + header freed |

Evidence: the §4 harness extended with map producers × placements,
return escapes from temporary maps, alias/update/delete/iterate
shapes, a map corpus, and map leak shapes — 500/500, leak-allowed
0, on top of the 334-program array gate. Exhaustive-to-the-bound,
not formal proof, same as §6. (Superseded by §8: the independent
audit ran and rejected v2.1.1; v2.1.2 is the fix round.)

## 8. v2.1 audit fix round (v2.1.2, 2026-12-18)

The v2.1 audit (target v2.1.1 `b911098`) verified the harness and
maps sound at probed shapes but REJECTED on a finite list. The
invariant itself survived; three mechanisms under it did not:

- **F1 HIGH — kind proofs were name-global.** Proof accumulation
  keyed by variable name per function, so a `for` variable's
  container proof poisoned a later same-name scalar declaration
  (released as a container: segfault) and a scalar loop-key proof
  leaked a later same-name container. Fix: proofs and declared
  types are **per-binding** — binding ids allocated in scan order
  (params, then each Decl/For), scope mirroring the typechecker
  (decls persist, `for` shadows/restores), lowering allocating ids
  in the same order. Rule going forward: kind/shape proofs are
  per-binding/per-value, never name-global across redeclaration.
- **F2 MEDIUM — shape word overflow.** The §7 encoding
  `2 * (child_tag + 1) + kind` is exponential in depth and wrapped
  i64 at ~62 levels; the signed counted-children gate then leaked
  inner blocks silently. Fix: **bounded shape** 0..=3 (kind bit +
  counted-children bit). Release only needs those two facts per
  block because it recurses through child headers — the deeper
  bits were never load-bearing. Exact at every depth; no depth
  ceiling on values.
- **RC-1 HIGH — compiler totality.** Deep literals were
  superlinear and depth-10000 shapes / 10000-term flat chains
  aborted the compiler with no diagnostic. Fix: parser nesting
  limit **256** (expressions, blocks, else-if chains, and flat
  operator/index chains counted together) with a clean
  `nested too deep` diagnostic naming the limit; compilation runs
  on a large-stack thread so the limit, not the stack, decides.
  Runtime-built containers deeper than any literal (loop-built)
  still release recursively — depth there is bounded by the
  program's own construction, stated as a limitation.
- **RC-3 MEDIUM — harness evidence.** Gate now asserts exact
  counts per kind (438 enum + 8 negative + 52 corpus + 31 leak =
  529), refuses duplicate names, asserts stderr, includes
  compile-error negatives (cycles, deep nesting), F1
  for-name-reuse templates, depth-70 leak shapes, early-return /
  break / continue heap and depth-4 shapes. Remaining gaps named,
  not closed: no instrumented-allocator/poison oracle, thin
  string-lifetime coverage, bound is a fraction of §4.5's cells.
- **LOWs:** silent-default arms in shape/release placement now
  fail loudly on invariant break (empty-literal shape stays exact
  scalar-children, rewritten on first store); raw NUL bytes in
  string literals are a diagnostic (keys compare via strcmp);
  `cargo fmt` clean; docs scoped to evidence (nesting limit, trap
  contract, binding-level immutability, empty-map print).

Evidence: tests-first, every new test/shape proven failing at
`b911098` (list in BUILD-REPORT §34 and the local v2.1.2 commit
body `841f492`; GitHub snapshot-push commits are title-only, so
the body is not on GitHub — BUILD-REPORT is the in-repo record);
harness 529/529, leak-allowed 0. Exhaustive-to-the-bound, not
formal proof. Re-audit passed with warnings; see §9.

## 9. v2.1.2 re-audit warnings fix round (v2.1.3, 2026-12-18)

The re-audit of v2.1.2 (`1accd7f`) closed both HIGHs and F2 by
execution and PASSED WITH WARNINGS. The invariant was not in
question; the residuals were totality/evidence around it:

- **Compile-time polynomial via statement-chained type depth.**
  `x1 := [x0]`, `x2 := [x1]`, ... bypasses the 256 literal limit
  (each statement is shallow) and compiled in cubic time (800
  decls ~18 s release, 2,000 timeout): types were deep-cloned
  per node and per unify step. Fix is algorithmic, no new cap:
  container types share by `Rc`, unify/occurs/substitute walk by
  reference, diagnostics cap described depth, and the type
  stored per HIR node is capped at three container levels
  (every consumer — kind proof, shape, one-level print, index
  element kind — reads at most two; the full type stays in the
  checker). 800-chain ~0.26 s, 5,000-chain ~1.2 s release.
- **Unguarded recursion.** `f(1000000)` segfaulted (139) with no
  diagnostic. Fix: `main` runs on a dedicated 64 MiB-stack
  thread when user functions exist, and every function entry
  checks its frame address against a 56 MiB budget below
  main's frame, stopping with `grass: recursion too deep ...`
  + exit 1. A byte budget, not a call count, so large frames
  trip sooner. Inline fallback (thread creation failure) uses
  a conservative 7.5 MiB budget. `f(100000)` and `f(500000)`
  run; `f(1000000)` and mutual recursion stop cleanly.
- **Load-flaky harness gate.** Deep-70 leak shapes timed out
  under `--jobs 4` contention (526–528/529). Fix: deep shapes
  run 20k iterations instead of 200k (per-iteration leak is
  ~70 blocks, so a leak still overshoots the cap by an order
  of magnitude), leak runs get a 60 s timeout, default jobs
  4 → 2 in the harness and `scripts/test.sh`.
- **D1 docs false pointer.** Docs cited the fail-at-base list
  "in the commit body", but GitHub snapshot-push commits are
  title-only. Docs now point at BUILD-REPORT sections + local
  commit hashes and state the snapshot limitation.
- **Cheap LOWs:** binding-id agreement assertion between the
  kind-proof scan and lowering; partial-run banner when
  `--corpus`/`--leak` flags are dropped (not just `--limit`).

Evidence: tests-first (`audit213_*` proven failing at
`1accd7f`: chained-depth compile 29.83 s debug vs the 10 s
bound; recursion died by signal), harness 529/529,
leak-allowed 0, contended gate runs green. Detail:
BUILD-REPORT §35. Re-audit and phone verification pending.

## 10. v2.1.5 re-audit warnings fix round (v2.1.6, 2026-12-19)

The v2.1.5 re-audit (target `37e9efb`, phone verified green)
PASSED WITH WARNINGS. The three MEDIUM residuals sit outside
the ownership invariant but inside totality (I-19): test.sh
Ctrl-C/TERM did not stop the stage (cleanup-only trap, lock
removed, setsid stage orphaned); the recursion inline
fallback assumed an 8 MiB host stack and segfaulted when
pthread_create failed on a smaller one; repeated use of a
deep-typed variable compiled quadratically via full-clone
type resolution. v2.1.6 fixes all three by mechanism:
interrupt kills and reaps the stage group before the lock is
released (exit 130/143); the inline budget derives from
getrlimit(RLIMIT_STACK), with the diagnostic on stderr and
pthread_join checked; type checking resolves only type heads
(O(1) shallow copy, element shared by `Rc`). Tests-first
(`audit215_*` proven failing at `37e9efb`), harness 529/529
unchanged. Detail: BUILD-REPORT §38. Re-audit and phone
verification pending; JSON remains parked behind that audit.

## 11. JSON dynamic value (v2.2.0, 2026-12-19)

The v2.1.6 re-audit passed with warnings (no HIGH); the owner
chose JSON next, MEDIUMs deferred except the phone-gate test
portability fix. JSON is a tree type: the parser builds it, no
mutation API exists, so cycles are impossible by construction
and RC needs no collector — the same invariant, one more node
kind. Node layout extends the bounded shape word: shape 4 =
JSON branch (array/object, counted children), shape 5 = JSON
leaf (null/bool/int/string; a string leaf owns its payload copy).
Release dispatches shape >= 4 to the JSON walk before the
array/map kind-bit logic; `json_get`/`json_at` retain the child
before returning it, so a child outlives a released parent.
Arrays/maps of JSON are ordinary counted-children containers
(shapes 2/3). Strings returned to Grass (`json_stringify`,
`json_as_string`) are interned copies — Grass strings are never
freed, so a fresh allocation per call would leak per call; the
table is bounded by distinct returned strings, the same stated
trade-off as interned loop keys. Parser/stringifier/accessors
are an embedded C runtime linked only when a program uses JSON
(the system `cc` link step already exists); nesting is bounded
at 128 so adversarial input errors cleanly. Numbers are i64
integers only: fractions/exponents and out-of-range integers
are clean parse errors. Harness: 567 programs (462 enum incl.
24 JSON + 12 negative + 56 corpus + 37 leak incl. 6 JSON),
leak-allowed 0. Detail: BUILD-REPORT §39.

## 12. Warnings fix round (v2.2.1, 2026-12-19)

The v2.2.0 re-audit passed with warnings: phone gate
green-but-skip-void (A1: the recursion-fallback test
probe-skipped silently on bionic, counted as passed), JSON
object parse/intern/get quadratics (J1), invalid UTF-8
accepted by the C parser (F3), and the five deferred v2.1.6
MEDIUMs. The owner chose fixing all of them before HTTP.
Mechanisms: the inline fallback is forced portably with
`GRASS_NO_DEDICATED_STACK=1` so its assertions run on the
phone (no probe, no skip; test.sh fails the gate on any
SKIP line or ignored test in quiet and verbose, and rejects
`00`/overflow env values before any stage runs); JSON
objects carry a seeded hash index in the payload word
(freed with the node by the release helper; small objects
stay linear), the intern table is hashed, and the parser
rejects invalid UTF-8 cleanly; the inline budget is a
quarter of RLIMIT_STACK with no floor (half still segfaulted
at a 32 KiB host stack under dash exec, measured), the
guard runs before slot zeroing, callers pre-check the
callee's estimated frame, and the wrapper/thread pre-checks
main's frame, so big frames trip cleanly instead of
faulting; deep polymorphic signatures compress to
`Ty::Nest` at generalization, making instantiation O(1).
Tests-first (`audit221_*` proven failing at `61883b3`),
harness 567/567 unchanged. Detail: BUILD-REPORT §40.
Re-audit and phone verification pending; HTTP next after
that audit.

## 13. Phone gate red fix (v2.2.2, 2026-12-19)

Phone v2.2.1 red 217/218: forced-inline fallback test
died by signal, no output, at a 32 KiB host stack under
bionic (512/64 KiB passed). Inline budget quarter ->
eighth of RLIMIT_STACK (helper headroom); test probes a
trivial program per stack size and asserts wherever the
probe starts, OUT-OF-CLAIM loudly where it cannot.
Claim scoped to stack sizes where a trivial program can
start; below the platform startup floor is outside it.
Detail: BUILD-REPORT §41. Phone v2.2.2 verified green
2026-12-19 (Rust 218, Go 21, harness 567/567 RSS;
fallback genuine at 512/1024 KiB, 32 KiB branch
indistinguishable in quiet output); re-audit PASS WITH
WARNINGS.

## 14. Audit v2.2.2 warnings fix (v2.2.3, 2026-12-19)

The J1 hash index leaked its slots array on every release
of a >=16-key object (two allocations, release freed the
payload pointer only; 50-key parse/drop x40k measured
82,236 KB maxrss by the reviewer). The index is now one
allocation (header + slots contiguous), so freeing the
payload frees the whole index; harness gains flat +
nested >=16-key leak shapes (39 leak, 569 total). A bare
`main` with a huge frame was unguarded (`has_calls` gated
the wrapper); the wrapper/guard is now unconditional.
OUT-OF-CLAIM and the asserted-count line print in the
quiet gate summary. Near the startup floor a passing
trivial probe does not guarantee the deep run
(nondeterministic, measured) — claim scoped to sizes
comfortably above the floor, assertion fails loudly in
that band. Plain deep concrete chains were meant to cache
their occurs-check result (immutable chain, Weak-guarded
pointer key) — that cache turned out to be dead code; see
§15. Detail: BUILD-REPORT §42. Phone v2.2.3 gate went red
221/222 (2026-12-19 21:14 WIB screenshot:
`audit223_plain_deep_repeated_use_fast` full compile
17.63s vs a 10s bound on the phone); v2.2.4 moved the
deep-type timing tests to lex+parse+typecheck in-process
(BUILD-REPORT §43). Phone v2.2.4 was never run.

## 15. Plain-deep quadratic + gate calibration (v2.2.5, 2026-12-19)

The v2.2.4 re-audit passed with warnings, no HIGH: warnings
1-4 of §14 closed by execution (JSON index leak flat at
8,512 KB vs 8,484 KB control; bare main guarded;
OUT-OF-CLAIM quiet-visible; near-floor claim scoped), but
warning 5 was open — the §14 occurs cache could never hit.
`try_unify` reconstructed the other type's head
(`Array(Rc::new(rest))`) before calling `occurs`, minting a
fresh element Rc per call, so the cache key (element-Rc
pointer) differed every time and the max-var branch was
dead too; disabling the cache changed nothing. The
v2.2.4 timing gate (10000x10000, deep < 4x shallow + 2s)
masked it: the slack alone was ~6x the deep time.

Fix: `try_unify` binds the variable to the original other
type (var-to-var alias when that type is itself a bound
variable — every consumer resolves through bindings), so
clones of a binding's type share the element Rc and the
cache key is identity-stable; the cache now stores only
concrete chains (Weak-guarded pointer, no max-var branch).
Gate recalibrated at 20000-deep x 20000 calls, min-of-3,
deep < 3x shallow + 100ms: fails at v2.2.4 (deep 3.00s vs
shallow 174ms, bound 622ms), passes fixed (deep ~130ms vs
shallow ~114ms); disabling the cache lookup in a scratch
copy measured deep 5.30s vs shallow 310ms, proving the
cache is load-bearing. Compile-time only; the ownership
invariant is untouched. Detail: BUILD-REPORT §44.

## 16. Sibling quadratics + cache bound (v2.2.6, 2026-12-20)

Phone v2.2.5 gate GREEN (screenshot 2026-12-19 23:46
WIB): banner v2.2.5, Rust 222/0/0, Go 21, harness RSS
569/569, OUT-OF-CLAIM at 32 KiB visible in quiet output,
fallback asserted 2/3 (512/64 KiB; Linux 3/3). The
v2.2.5 re-audit passed with warnings, no HIGH: headline
quadratic fixed and gate separation confirmed both ways,
but two siblings remained — var-terminal chains
(`a0 := []`) were never cached (concrete-only insert;
delta +726.7ms at 10000x10000), and each-level-once
ascending `id(a_i)` was O(n^2) (each level a distinct
key never re-hit; delta +817.8ms at n=20000) — plus
occurs-cache growth linear in distinct types, unbounded.

Fix: a plain chain is linear containers ending in one
terminal, so the cache now stores (Weak, terminal
variable or None for concrete) for EVERY suffix visited
during a walk. A hit answers occurs in O(1): found iff
terminal == queried variable. Var-terminal entries are
valid only while the terminal is still unbound (checked
per hit; once bound the entry is re-walked and
overwritten, so a grown chain can never stale-answer);
concrete entries never stale. Suffix entries make
ascending id(a_i) O(1) amortized per level (the inner
suffix was cached by the previous call). Cache bounded
at 262,144 entries, cleared when full (a chain deeper
than the bound is not cached); growth before the bound
is linear in distinct container-element allocations.
Gates (20000 scale, deep < 3x shallow + 100ms, min-of-3)
fail at v2.2.5: var-terminal 2.16s vs shallow 144ms,
ascending 1.16s vs 105ms; cache-lookup ablation fails
both again. Infinite-type rejection stays exact,
including after cache priming and terminal binding.
Compile-time only; ownership invariant untouched.
Detail: BUILD-REPORT §45. Phone v2.2.6 + re-audit
pending; HTTP after that audit.

## 17. HTTP result ownership (v2.3.0, 2026-12-20)

Phone v2.2.6 GREEN (reported 2026-12-20; 224/21/569,
asserted 2/3); re-audit PASS WITH WARNINGS (3 LOWs
fixed in v2.3.0, incl. the strengthened stale-guard
test). HTTP results are ordinary JSON trees: fresh
owned reference (+1) from the C runtime, body string
owned by the tree (not interned — the intern-table
revisit the maps/JSON notes promised: a fetch loop
frees each body with its tree; only explicit
json_as_string extraction interns, bounded by distinct
strings). No new shape, no cycles (runtime-built tree,
no mutation API), invariant untouched. Detail:
BUILD-REPORT §46. Phone v2.3.0 gate RED (see §18).

## 18. Shared TLS context (v2.3.1, 2026-12-20)

Phone v2.3.0 gate RED: http_repeated_fetch_does_not_leak
RSS growth 9620 KB vs 8192 KB allowance (230/231). Root
cause is not the ownership invariant: the RSS baseline is
sampled at exec, before OpenSSL loads, so one-time TLS
init + CA store + allocator arenas register as growth — a
bounded plateau (Linux probe: flat 8312 -> 8316 KB from
fetch 100 to 1000 with a per-fetch context; exactly flat
to 5000 shared). The real defect was rebuilding the
SSL_CTX per fetch, re-parsing the whole CA bundle every
call (~70ms/fetch; phone-shape test >35s at base vs 2.7s
fixed). v2.3.1 builds one context per process
(pthread_once, never freed like the intern table, session
cache bounded to 32); per-connection SSL objects are
still freed per fetch, bodies still freed with their
trees. Leak-test cap resized to the measured plateau
(32768 KB cap / 16 MB allowance vs 64 MB leak signal).
Detail: BUILD-REPORT §47. Phone v2.3.1 gate GREEN
(2026-12-20: Rust 231/0/0, Go 21, harness RSS 569/569,
asserted 2/3); first HTTP-surface re-audit PASS WITH
WARNINGS, no HIGH/MEDIUM, seven LOWs fixed in v2.3.2
(strict response parsing, cumulative header cap,
case-insensitive scheme, RSS-enforced HTTP leak test,
env trust-anchor surface documented; BUILD-REPORT §48).
No ownership-shape change: bodies still freed with
their trees, ctx still process-lifetime bounded.

## 19. Usable pack (v2.4.0, 2026-12-20)

Phone v2.3.2 gate GREEN (2026-12-20: Rust 232/0/0, Go 21,
harness RSS 569/569, asserted 2/3); its re-audit PASS WITH
WARNINGS, no HIGH/MEDIUM, residual parser LOWs (NUL
header-cap bypass, Content-Length wraparound) closed in
v2.4.0 alongside the usable pack. Ownership shapes: args()
is a fresh shape-0 array of interned strings per call;
read_file content and to_int/write_file results are JSON
trees freed with their refcount (content not interned);
env/concat/trim strings are interned scalars bounded by
distinct strings; the headers map is only read by the
HTTP runtime. Invariant untouched. Detail: BUILD-REPORT
§50. Phone v2.4.0 GREEN (2026-12-21: Rust 238/0/0, Go 21,
harness RSS 573/573, asserted 2/3); audit PASS WITH
WARNINGS, two file MEDIUMs + LOWs fixed in v2.4.1
(special-file refusal, env/args UTF-8 ingress,
Proxy-Authorization stripping, TE parameter validation)
plus the phone-measured test-speed package. No
ownership-shape change. Detail: BUILD-REPORT §51.
Phone v2.4.1 gate RED (2026-12-21: Rust 242/243, fallback
near-floor probe flake at 32 KiB under default threads=4).
v3.0.0: probe-consistency fix in the fallback test plus its
unit test, and a stable-usable declaration over the v2.4.0
surface (breaking changes only as a new major). No
ownership-shape change. Detail: BUILD-REPORT §52.
Phone v3.0.0 NOT VERIFIED.
