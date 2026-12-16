# Harness vs v1.0.6 — results (2026-12-16)

Purpose (OWNERSHIP-FOUNDATION.md §4): prove the harness catches the
current model's known failures before it is trusted to bless RC.
**It does.** Every round-11 HIGH shape fails; rounds 4–10 corpus
programs all pass (their fixes are real at headline shapes).

## Run

```bash
export PATH="$HOME/.cargo/bin:$HOME/workspace/.local/go/bin:$PATH"
cargo build --manifest-path compiler/Cargo.toml   # grassc 1.0.6, debug
python3 harness/enumerate.py --grassc compiler/target/debug/grassc \
    --corpus --leak --json /tmp/v106-full.json
# programs: 334  pass: 272  fail: 48  leak-fail: 14  leak-allowed: 0  (28.1s)
#   corpus: 32/44 pass   enum: 236/272 pass   leak: 4/18 pass
# exit code 1
```

Enumeration bound: 272 generated programs (15 producers × 12 main
placements + 33 return-escape bodies × {fresh-temp, live-var} +
depth-3 variants + stash/sink + controls); ≤2 helpers + main,
array depth ≤3, one suspect per program, sentinel `[777]` after the
suspect. Plus 44 corpus programs and 18 leak variants. See
`harness/README.md` for the exact bound and claim.

## Failures caught, by class

### 1. Round-11 HIGHs — corpus 12/12 fail (sentinel UAF / crash)

All `r11_*` corpus programs fail on v1.0.6, exactly as the round-11
report describes:

- SEC11-1 (`[a[0]][0]` laundering): `r11_sec1`, `r11_sec1_wrap`,
  `r11_sec1_push`, `r11_sec1_local`, `r11_sec1_borrowing`,
  `r11_sec1_indexassign`, `r11_sec1_pushbase` print
  `[777]/[7]/[777]` (or `1/[777]/[777]`) instead of `[7]/[7]/[777]`
  — the freed element's slot is reused by the sentinel.
  `r11_sec1_depth3` segfaults (exit 139).
- SA11-2: `r11_sa2`, `r11_sa2_alias` print `[777]/[777]`.
- SA11-3: `r11_sa3a` prints `[777]/[777]`; `r11_sa3b` (silent,
  borrowing position) prints `1/[777]/[777]`.

Rounds 4–10 corpus: 32/32 pass.

### 2. Enumeration return-escape UAFs (same roots, generated shapes)

- Sentinel UAF (exit 0, wrong stdout): `ret_contain_index_live`,
  `ret_wrap_index_live`, `ret_push_index_live`,
  `ret_id_contain_index_live`, `ret_local_contain_index_live`,
  `ret_second_local_live`, `ret_index_assign_local_temp` (SA11-2
  shape), `ret_stash_return_container_temp` (SA11-3A),
  `ret_stash_borrowing_temp` (SA11-3B).
- Crashes: the fresh-temporary forms `ret_*_temp` of the
  contain-index family abort with glibc double-free (exit 134);
  depth-3 `ret3_contain_index_live` / `ret3_wrap_index_live`
  segfault (139), their `_temp` forms double-free (134).

### 3. Boundary-clone semantic divergence (11) — expected under RC

`main_*_decl_write` for producers first/contain_index/wrap_index/
push_index/pick_elem/container/wrap/push_val/id_container/
contain2_index/first_container: oracle (shared references) expects
write-through `[99]/[99]/[777]`; v1.0.6 boundary-clones, prints
`[7]/[99]/[777]`. These are not memory bugs; they are the
observable semantics RC restores. They must pass under RC and fail
under any clone-on-store variant — that is their job in the suite.

### 4. Use-after-move compile errors (6) — expected relaxation

`ctl_alias_write` (`b := a; print(a)`), `stash_main_write`,
`sink_main_write`, `ret_grow_direct_live`, `ret_grow_push_live`,
`ret_sink_return_container_live`: v1.0.6 rejects with move errors;
oracle/RC accept. Counted as failures against v1.0.6, must compile
and pass under RC.

### 5. Leak mode — 14/18 fail under the cap

Cap 16384 KB (`ulimit -v`), 200,000 iterations × 4 suspect
allocations. Flat controls pass (`leak_flat_literal`,
`leak_first_temp`, `leak_contain_index_temp`, `leak_for_store`).
Failing with `grass: out of memory` (the documented nested-element
leak and its containment forms): `leak_nested_literal`,
`leak_wrap_elem`, `leak_container_elem`, `leak_push_val`,
`leak_push_base`, `leak_if_value`, `leak_ret_container`,
`leak_ret_wrap`, `leak_ret_first_push`, `leak_stash`, `leak_grow`,
`leak_pick`, `leak_borrowing_len`. `leak_ret_contain_index`
double-frees (134) — the SEC11-1 root, not a leak.

Calibration: `leak_flat_literal` passes even at a 6144 KB cap;
`leak_nested_literal` fails at every cap up to 24576 KB and passes
at 32768 KB. The 16384 KB default sits inside a wide separation
window, so the verdict is not cap-sensitive. Under RC every leak
shape must pass except any explicitly `--allow-leak`-listed
(b)(1) unproven-element corner.

## Verdict

The harness is proven against the known-bad compiler: it catches
all three round-11 HIGHs in corpus and generated forms, the
clone-semantics divergence, the move-error surface RC relaxes, and
the nested-element leak — while passing everything rounds 4–10
fixed. It is fit to gate the RC implementation: RC acceptance is
334/334 (minus any documented `--allow-leak` entries), not a subset.
