# Harness vs v2.0.0 (RC) — acceptance results (2026-12-16)

Purpose (OWNERSHIP-FOUNDATION.md §4): the same harness that caught
v1.0.6's failures (`V106-RESULTS.md`: 272/334, all round-11 HIGHs)
is the acceptance gate for the reference-counting implementation.
**It passes 334/334, with zero leak allowances.**

## Run

```bash
export PATH="$HOME/.cargo/bin:$HOME/workspace/.local/go/bin:$PATH"
./scripts/test.sh
# Rust: 186 passed; Go: 21 passed, 0 skipped
# == Proof harness (oracle + enumeration + corpus + leak) ==
# grassc: .../compiler/target/release/grassc
# programs: 334  pass: 334  fail: 0  leak-fail: 0  leak-allowed: 0  (24.4s)
#   corpus: 44/44 pass
#   enum: 272/272 pass
#   leak: 18/18 pass
# == All tests passed ==
```

Enumeration bound unchanged from `V106-RESULTS.md`: 272 generated
programs (15 producers × 12 main placements + 33 return-escape
bodies × {fresh-temp, live-var} + depth-3 variants + stash/sink +
controls), ≤2 helpers + main, array depth ≤3, one suspect per
program, sentinel `[777]` after the suspect; plus 44 corpus
programs (rounds 4–11) and 18 leak variants under a 16384 KB
`ulimit -v` cap. Expected stdout/exit come from the independent
oracle (`oracle.py`), never from the compiler.

## What flipped vs v1.0.6

- Round-11 corpus: 12/12 fail → 12/12 pass. Rounds 4–10 corpus
  stays 32/32.
- Enumeration return-escape UAFs/crashes: gone (272/272).
- Boundary-clone semantic divergences (11): now write-through
  `[99]/[99]/[777]` as the oracle expects — sharing is the
  semantics, containment no longer clones.
- Use-after-move compile errors (6): now compile and pass — the
  relaxation is deliberate and documented.
- Leak mode: 14/18 fail → 18/18 pass. Nested elements are freed
  recursively; no `--allow-leak` entries. The stage-(b)(1)
  announced-leak corner does not exist as shipped: unproven values
  carry a runtime depth tag and are counted exactly
  (OWNERSHIP-FOUNDATION.md §6), so there is nothing to allow.

## Claim, honestly bounded

Exhaustive to the bound above, not a formal proof. Programs with
two interacting suspects, deeper nesting, or placement
compositions outside the producer/placement lists are outside the
bound; the corpus, property sentinels, and capped-loop unit tests
cover part of that space. Phone (Termux) v2.0.0 NOT VERIFIED.
