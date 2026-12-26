# Trigger regression corpus (audit rounds 4–11 + maps + v2.1 audit + JSON + usable pack + clone)

Each `.grass` file is a self-contained trigger program from an audit
round, named `r<round>_<id>.grass`. Expected stdout/exit is **not**
hand-written: it is computed by `harness/oracle.py` (shared-reference
semantics) at harness run time. Run with:

```bash
python3 harness/enumerate.py --grassc <path> --corpus
```

Sources:

- Rounds 8–11: headline HIGH triggers from the audit reports
  (round 8 = v1.0.3, round 9 = v1.0.4, round 10 = v1.0.5,
  round 11 = v1.0.6), including the reviewer-executed variants where
  the static headline shape did not compile (see skipped list below).
- Rounds 4–7: the `audit*` regression tests in `compiler/src/main.rs`
  and BUILD-REPORT.md §17, §23–§25, reduced to the headline shape per
  finding (the full variant matrices live in the enumeration
  templates in `harness/enumerate.py`).

V2.1 audit shapes (v2.1.2, `r212_f1*.grass`): the F1 headline
(container `for` variable poisoning a later same-name scalar
declaration — segfaulted at v2.1.1) and its leak-variant shape
(scalar loop-key proof, later same-name container declaration;
loop-amplified as `leak_for_reuse_key_container`).

JSON shapes (v2.2.0, `json_*.grass`): parse/access/stringify
roundtrip, child escape from a released parent, JSON in
arrays/maps and through a polymorphic helper, and a clean
parse error (float overflow, v3.10) with exit 1.

Map shapes (v2.1.0, `map_*.grass`): alias delete/insert,
update replacing a counted value (and update with own value),
value escaped from a temporary map, map-in-array/array-in-map
release, loop-key escape after delete/drop, insert growth under
an alias. These are not audit triggers; they pin the map RC
shapes the enumeration bound does not compose.

Round 11 coverage (the currently-open HIGHs): `r11_sec1*` (SEC11-1,
`[a[0]][0]` laundering through wrap/push/local/index-assign/push-base/
borrowing/depth-3), `r11_sa2*` (SA11-2), `r11_sa3a`/`r11_sa3b`
(SA11-3 triggers A and B).

## Skipped triggers (compile errors by design)

These audit shapes are rejected by the type/move checker itself, so
they cannot be oracle programs; they belong in compiler unit tests
(cycle-impossibility / type-error regression tests), not here:

- SA8-2 headline `fn f(x) { b := [x]; for e in [[x]] { b = e } … }`
  — use-after-move compile error; reviewer variant is `r8_sa2`.
- SA9-3 headline `return [if c { a } else { x }]` with `x := [a]`
  — infinite-type compile error; variant is `r9_sa3`.
- SA10-2 headline recursive `grow(e, 0)` at the wrong element type
  — type error; reviewer variant is `r10_sa2`.
- Round-4 H1 polymorphic equality on arrays/strings — must stay a
  compile error; no oracle program.
- Cycle shapes `a[0] = a`, mutual `a[0] = b; b[0] = a`, `stash(a, a)`
  — infinite-type errors; load-bearing for RC (no cycles). Since
  v2.1.2 these are harness negatives (`neg_cycle_*` in
  `enumerate.py`), not corpus programs: compilation must fail
  cleanly with the named diagnostic.
- Leak-only findings (SEC8-1, SEC9-4, SEC10-3, SEC11-2, SA9-4,
  SA10-5, SA11-4/5) have no stdout signature; their shapes are
  represented in leak mode (`--leak`) instead of as corpus programs.
- Announcement/decision-reporting findings (SEC8-2, SA9-7, SEC11-4)
  are CLI/JSON behaviour, not program semantics; not in this corpus.

Usable-pack shapes (v2.4.0, `usable_*.grass`): deterministic
string builtins (`concat`/`contains`/`starts_with`/`trim`),
`to_int` ok/error values, string results in containers and
through helpers, `sleep_ms` clamp returns. `args`/`env`/
`read_file`/`write_file`/HTTP headers depend on the host and
are covered by Rust tests instead, not the harness bound.

String/path shapes (v3.4.0, `string_path_ops.grass`,
`substring_utf8_fatal.grass`): substring clamp/byte indices,
replace non-overlap, path_join slash rules, and the UTF-8
split fatal (stderr exact). `file_exists`/`mkdir`/
`remove_file` depend on the host and are covered by Rust
tests instead, not the harness bound.

Format shape (v3.5.0, `format_ms.grass`): ISO-8601 UTC
formatting at epoch/known/negative/leap/year-boundary
values, oracle-modelled. `append_file`/`read_stdin`
depend on the host and are covered by Rust tests instead,
not the harness bound.

Error-ergonomics shape (v3.6.0, `error_ergonomics.grass`):
is_error/error_message/with_context over error values
(chaining, empty context, non-string error entry,
passthrough), expect_ok on its success path only; the
expect_ok fatal path and the with_context 16 MiB cap are
covered by Rust tests instead, not the harness bound.

JSON-construction shape (v3.7.0, `json_construct.grass`):
json_obj/json_arr/json_null/json_from_* constructors and
functional json_set/json_push (shallow copy, alias
unchanged, existing-key position kept, nested rebuild,
self-store as DAG, >=16-key object); the depth-128 and
16 MiB caps and wrong-kind fatals are covered by Rust
tests instead, not the harness bound.

Float shapes (v3.10.0, CP5, `float_ops.grass` /
`json_float.grass`): float literals and deterministic
printing, IEEE division-by-zero/NaN, fmod, homogeneous
float arrays/maps, conversions, and the JSON float kind
(parse/access/stringify kind preservation). Int/float
mixing compile errors are harness negatives
(`neg_float_*` in `enumerate.py`), not corpus programs.
