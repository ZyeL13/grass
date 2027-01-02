# Grass on Termux — exact steps

Target phone (verified 9 Dec 2026): **itel S23, Android 12, aarch64**,
kernel 5.4.254, 7.6 GB RAM (4.2 GB available), 8 cores, 19 GB free
storage, `PREFIX=/data/data/com.termux/files/usr`.

## 1. Install the toolchain (already done, 9 Dec 2026)

```bash
pkg install golang rust
```

Verified after install on this phone:

```text
go version go1.27.4 android/arm64
rustc 1.100.1 (20ddd0171 2026-11-25) (built from a source tarball)
cargo 1.100.1 (3acc79c0c 2026-11-05) (built from a source tarball)
```

`aarch64-linux-android` is in `rustc --print target-list`. `clang`,
`lld` and `llvm` 21.1.8 were already installed (they come with the
`rust` package). Do **not** use `rustup` on Termux — it refuses to
install because `aarch64-linux-android` is not a supported rustup
host triple; `pkg install rust` is the working route.

## 2. Get the repo on the phone

Clone it from GitHub (public repo) — this is the normal way now; a
zip transfer is only the fallback:

```bash
pkg install git   # if git is not installed yet
git clone https://github.com/ZyeL13/grass.git
cd grass
```

Update later with `git pull` (from inside `~/grass`), then re-run the
build script in §3. Incremental builds are fast (0.13s–17s on this
phone once the crates are cached, vs 10m 41s for the very first build).

## 3. Build + install + run (one script)

```bash
./scripts/build-termux.sh
```

What it does:

1. `cargo build --release` for `grassc`, with `CARGO_BUILD_JOBS=2`.
   Two jobs, not eight, on purpose: Android kills processes that use
   too much CPU/RAM (phantom-process killer), and cargo spawns one
   `rustc` per crate in parallel.
2. `go build` for the `grass` CLI.
3. Copies both binaries to `$PREFIX/bin` (`grass` and `grassc`).
4. Runs `grass run examples/hello.grass`.

Expected output (identity header, then the last lines):

```text
grass.
Native toolchain
------------------------------------
Growing something reliable.

[01/04] COMPILE
...
Hello, Grass

------------------------------------
RESULT: ALL CHECKS PASSED

Grass v3.10.0 | Termux ARM64
Toolchain ready.
```

The terminal identity (v3.1.0) is shared by the CLI, this
script, and `test.sh`: `grass.` wordmark, plain rule,
`[0x/04]` stages, calm green/sage/muted palette. Color only
on a tty; `NO_COLOR=1` or `TERM=dumb` turns it off, and
piped output stays plain with identical meaning.

## 4. Use it

```bash
grass run examples/hello.grass
grass build examples/hello.grass -o hello
./hello
grass check examples/hello.grass
grass version
```

`grass new` does not exist yet — write the `.grass` file by
hand for now (see `examples/hello.grass`).

## 5. If it fails — what to paste back

Paste the **full** output of the script, not just the last line, plus:

```bash
go version; rustc --version; cargo --version; free -h; nproc
```

Common failures:

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| Build dies halfway, no error, back at the prompt | Android killed it (phantom-process killer) or Termux was suspended when you switched apps | Re-run, stay in Termux, do not lock the phone; `CARGO_BUILD_JOBS=2` is already set |
| `cargo: command not found` / `go: command not found` | Toolchain not installed in this Termux session | `pkg install golang rust`, then re-run |
| Linker error mentioning `cc` | No C compiler | `pkg install clang` (normally already present via the rust package) |
| `grass: could not find 'grassc'` | Binaries not installed side by side | Re-run the script; or `GRASS_GRASSC=$PREFIX/bin/grassc grass run ...` |

## 6. Run the test suite on the phone (optional)

```bash
pkg install python   # proof harness (oracle + enumeration) is Python
./scripts/test.sh
```

`test.sh` is quiet by default (v2.1.1): stage headers, counts,
and failures in full; passing per-test lines are hidden.
`./scripts/test.sh --verbose` (or `GRASS_TEST_VERBOSE=1`) restores
the full output. It fails loudly if `python3` is missing — the harness is the
ownership proof gate, not an optional extra. Building and running
Grass itself does not need Python.

Leak tests on the phone (v2.0.1): the capped leak shapes cannot use
the desktop mechanism (`ulimit -v` / RLIMIT_AS, 48 MB in the Rust
tests, 16 MB in the harness) — bionic/Scudo virtual-address
reservations exceed those caps before `main()` runs, so under
v2.0.0 all 12 capped Rust tests failed on the phone with exit 2 and
empty stdout while every other test passed. Since v2.0.1 the leak
helpers probe first: if a trivial allocating program cannot start
under the VA cap, they fall back to polling peak RSS growth
(`/proc/<pid>/status` VmRSS, allowance = cap/2) and fail if resident
memory grows past it. The harness prints which mode it chose
(`leak enforcement: va|rss`). `GRASS_LEAK_CAP_MODE=va|rss` forces a
mode. If neither mechanism can run, the test fails loudly — it
never passes silently.

Maps (v2.1.0): `grass run examples/maps.grass` after rebuilding.
Phone v2.1.1 was verified 18 Dec 2026 (197 Rust + 21 Go, harness
500/500, leak enforcement `rss`). Phone v2.1.2 toolchain was
verified (build + Hello World); its suite was not run. Phone
v2.1.3 test.sh hung/sat 23+ minutes with no output on
2026-12-18 (two concurrent runs, debug suite, quiet capture);
v2.1.4's phone run timed out at the 1200s stage bound with
174/204 Rust tests done and `audit212_f1_for_name_reuse`
pinpointed: the RSS leak runner deadlocked on that test's
200k-line stdout (pipe read only after exit). v2.1.5 fixes
that (file capture + bounded waits everywhere); phone v2.1.5
was verified green 2026-12-18 (Rust 205, Go 21, harness
529/529 `rss`, ~3 minutes). v2.1.6's phone gate went red
206/207 (screenshot 2026-12-19): the recursion-fallback test's
`ulimit -v 65536` prevents `exec` itself under bionic/Scudo —
a test-portability defect, the v2.0.0 trap again, not a product
defect. Phone v2.2.0 verified green 2026-12-19 (Rust 212,
Go 21, harness 567/567 `rss`; JSON runs on bionic) — but
green-but-skip-void: the recursion-fallback test probe-skipped
silently under bionic, counted as passed, so the fallback on
bionic stayed UNVERIFIED. v2.2.1 forces the inline fallback
portably (`GRASS_NO_DEDICATED_STACK=1`, no `ulimit -v`, no
skip; test.sh fails the gate on any SKIP line) and fixes the
remaining audit warnings. Phone v2.2.1 gate went red
217/218 (2026-12-19): the forced-inline fallback test died
by signal with no output at `ulimit -s 32` under bionic.
v2.2.2 budgets an eighth of RLIMIT_STACK (more headroom
below the trip point) and the test probes a trivial program
at each stack size: it asserts the clean exit wherever the
probe starts, and prints a loud OUT-OF-CLAIM line where
even the probe cannot start (below bionic's startup floor,
outside the claim — not a silent skip). Phone v2.2.2
verified green 2026-12-19 (Rust 218, Go 21, harness
567/567 `rss`; fallback genuine at 512/1024 KiB). Its
re-audit found the JSON hash-index slots leak, bare-main
big-frame segfault, and quiet-silent OUT-OF-CLAIM;
v2.2.3 fixes those (index one allocation, wrapper/guard
unconditional, OUT-OF-CLAIM + asserted count in the
quiet summary). Phone v2.2.3 gate went red 221/222
(2026-12-19 21:14 WIB screenshot):
`audit223_plain_deep_repeated_use_fast` timed full compile
at 17.63s against a 10s bound — codegen + cc link noise on
phone hardware, not a product defect; v2.2.4 times
lex+parse+typecheck in-process instead. Phone v2.2.4 was
never run. Its re-audit found the v2.2.3 occurs cache was
dead code (fresh cache key per call; plain deep types
still O(depth) per use) and the timing gate's slack masked
it; v2.2.5 fixes the identity and recalibrates the gate
(20000x20000, deep < 3x shallow + 100ms, fails at v2.2.4).
Near the startup floor a passing trivial probe does not
guarantee the deep run (nondeterministic band, measured at
32 KiB with a large environment) — the clean-trip claim
covers sizes comfortably above the floor, and the test
assertion fails loudly inside the band. Phone v2.2.5
gate GREEN (screenshot 2026-12-19 23:46 WIB): banner
v2.2.5, Rust 222/0/0, Go 21, harness RSS 569/569,
OUT-OF-CLAIM at 32 KiB in quiet output, fallback
asserted 2/3 (512/64 KiB). v2.2.6 fixes the two sibling
quadratics its re-audit confirmed (var-terminal
repeated use, each-level-once ascending) via suffix +
terminal-variable occurs caching, cache bounded at
262,144 entries. Phone v2.2.6 gate GREEN (reported
2026-12-20: banner v2.2.6, Rust 224, Go 21, harness RSS
569/569, OUT-OF-CLAIM at 32 KiB, fallback asserted 2/3);
its re-audit passed with warnings (three LOWs, fixed in
v2.3.0). v2.3.0 adds HTTP (`http_get`/`http_post_json`,
https only, system OpenSSL): first run
`pkg install openssl ca-certificates` on the phone —
the HTTP tests compile a loopback TLS server and link
`-lssl -lcrypto`, and verification uses the
ca-certificates bundle. Phone v2.3.0 gate was RED
(230/231: http leak test RSS growth 9620 KB vs 8192 KB
allowance — bounded TLS-init plateau + per-fetch CA
reparse, fixed in v2.3.1 by a shared per-process TLS
context; BUILD-REPORT §47). Phone v2.3.1 gate GREEN
(2026-12-20 screenshot: banner v2.3.1, Rust 231/0/0,
Go 21, harness RSS 569/569, OUT-OF-CLAIM at 32 KiB,
fallback asserted 2/3); its re-audit passed with
warnings (seven HTTP LOWs, fixed in v2.3.2 — strict
response parsing, header cap counting status/interim/
trailers, RSS-enforced HTTP leak test, env trust-anchor
surface documented; BUILD-REPORT §48). Phone v2.3.2 gate
GREEN (2026-12-20 screenshot: banner v2.3.2, Rust 232/0/0,
Go 21, harness RSS 569/569, asserted 2/3); its re-audit
passed with warnings (residual parser LOWs, closed in
v2.4.0 with the usable pack — args/env/file/sleep/string
builtins + custom HTTP headers; BUILD-REPORT §50). Phone
v2.4.0 gate GREEN (2026-12-21 screenshot: banner v2.4.0,
Rust 238/0/0, Go 21, harness RSS 573/573, asserted 2/3);
its audit passed with warnings (two file MEDIUMs + LOWs,
fixed in v2.4.1 with the test-speed package; BUILD-REPORT
§51). Phone v2.4.1 gate RED (2026-12-21 screenshot: Rust
242/243, fallback near-floor flake at 32 KiB under default
threads=4 — probe started once, deep run died by signal).
v3.0.0 declares the usable-pack surface stable (breaking
changes only as a new major; honest limits unchanged) and
makes that probe consistency-based. The v3.0.0 re-audit was
sent by the user on 2026-12-21; phone v3.0.0 GREEN recorded
(green screenshot on record). v3.1.0 adds the terminal identity
(presentation only); phone v3.1.0 GREEN recorded. v3.2.0
adds the usability builtins
(exit_code/eprint/now_ms/to_string/split/join/list_dir) and
examples/monitor.grass (phone v3.2.0 never run). v3.3.0
adds string `==`/`!=` (exact byte equality; ordering on
strings still an error, and a polymorphic operand known
only at a call site is still refused). Phone v3.3.0 GREEN
scoped (2026-12-21 09:52 WIB screenshot: Rust 248, Go 24,
harness `rss` 576/576, asserted 2/3). v3.3.1 fixes audit
LOWs (fatal messages to stderr, TE `=value` required,
isatty). v3.4.0 fixes the v3.3.1 audit LOWs (merged-pipe
ordering: print flushes, fatal paths flush stdout before
stderr; clippy `--all-targets` clean; v3.0.0 phone GREEN
recorded) and adds substring/replace/path_join/file_exists/
mkdir/remove_file. Phone v3.4.0 NOT VERIFIED. v3.5.0
fixes the v3.4.0 audit LOW (16 MiB cap on early-return
branches, trim/substring/split siblings included) and
adds append_file/read_stdin/format_ms. Phone v3.5.0 NOT
VERIFIED. v3.6.0 is CP1 error ergonomics
(is_error/error_message/with_context/expect_ok). Phone
v3.6.0 NOT VERIFIED. v3.7.0 is CP2 JSON construction
(json_obj/json_arr/json_null/json_from_*/functional
json_set/json_push). Phone v3.7.0 NOT VERIFIED. v3.8.0
is CP3 local modules (import "lib.grass"). Phone v3.8.0
NOT VERIFIED. v3.8.1 is the CP3 audit fix (bounded
regular-file reads everywhere). Phone v3.8.1 NOT
VERIFIED. v3.9.0 is CP4 data-structure cost (map hash
index, push capacity/reuse; BUILD-REPORT §66). Phone
v3.9.0 NOT VERIFIED. v3.10.0 is CP5 numbers (f64 float
scalar, explicit conversions, JSON float kind;
BUILD-REPORT §67). Phone v3.10.0 NOT VERIFIED.
v3.11.0 is CP6 testing/debugging (assert, grass test,
BUILD-REPORT §68), phone NOT VERIFIED. v3.12.0 is CP7
tooling (fmt multi-target/stdin, editors/ highlighting,
BUILD-REPORT §69). Phone v3.12.0 NOT VERIFIED. v3.13.0
fixes the CP7 fmt atomic-write MEDIUM and is CP8
ecosystem (grass lock/verify, BUILD-REPORT §70). Phone
v3.13.0 GREEN (2026-12-25: Rust 296, Go 33, harness
615/615 rss). v3.13.1 fixes the CP8 audit LOWs and
closes the CP0–CP8 roadmap (BUILD-REPORT §71). Phone
v3.13.1 NOT VERIFIED. v3.14.0 fixes the final-audit
fmt dotdot-symlink LOW and adds exec(cmd, args)
(argv only, no shell) plus the tree + sprout
terminal style (BUILD-REPORT §72). Phone v3.14.0
GREEN (2026-12-26: Rust 298, Go 36, harness 615/615
rss). v3.14.1 fixes the v3.14 audit LOWs (example
compile gate, exec cap classification, dumb/pretty
precedence, fmt expansion tree rows; BUILD-REPORT
§73). Phone v3.14.1 NOT VERIFIED. v3.15.0 adds
skip-unchanged grass test (Blood-inspired): passes
cached by sha256 closure hash in
.grass-test-cache.json, corrupt cache reruns,
--no-cache bypasses (BUILD-REPORT §74). v3.15.1 fixes
the cache audit MEDIUMs (compile inputs hashed, deps
failure evicts, concurrent merge under lock;
BUILD-REPORT §75). v3.16.0 adds clone(x) deep copy
(arrays/maps/JSON, sharing preserved) and functional
json_del (BUILD-REPORT §76). Phone v3.16.0 NOT VERIFIED.
v3.17.0 adds LSP-lite (`grass lsp` stdio diagnostics/
hover/completion over read-only `grassc diagnose`;
BUILD-REPORT §77). Phone v3.17.0 NOT VERIFIED.
v3.18.0 adds the contract verifier (`grass
verify-contract`: offline read-only EVM call preview,
never signs or sends; BUILD-REPORT §78). Phone
v3.18.0 GREEN scoped (2026-12-27: Rust 303, Go 51,
harness 618/618 `rss`).
v1.3.0 (BUILD-REPORT §108) adds the WASM FFI: pub fn exports,
ABI version + manifest, string/json buffers, last-error.
Phone v1.3.0 NOT VERIFIED (429 tests + 618-program harness;
expect banner v1.3.0, Rust 342, Go 87, harness 618/618
`rss`). v1.3.1 (BUILD-REPORT §109) closes the release/FFI/
env-gate audit findings; the npm wrapper now requires the
archive hash pinned in the package and a bound cache marker.
Phone v1.3.1 GREEN scoped (screenshot 2027-01-02: Rust
342, Go 87, harness 618/618 `rss`, fallback 2/3, 32 KiB
and hardlink OUT-OF-CLAIM visible). v1.3.2 (BUILD-REPORT
§110) pins both binary hashes in the npm package (an
informed cache plant is refused), gates npm publish on a
complete pin set, and closes the env-gate attribute/
alias/glob/raw-ident siblings. Phone v1.3.2 NOT VERIFIED.
v1.3.3 (BUILD-REPORT §111) closes the decoy-enum glob
MEDIUM and the publish-gate/sparse-cache/TOCTOU LOWs.
Phone v1.3.3 NOT VERIFIED.
v1.4.0 (BUILD-REPORT §112) adds the explicit-seed
deterministic RNG with native/WASM golden replay. Phone
v1.4.0 NOT VERIFIED (431 tests + 618-program harness;
expect banner v1.4.0, Rust 344, Go 87, harness 618/618
`rss`). v3.18.1 fixes the v3.18
audit MEDIUM + LOWs (empty-CC cache normalization,
driver environment hashed, bounded cache lock,
stale README count; BUILD-REPORT §79). Phone
v3.18.1 NOT VERIFIED
(356 tests + 618-program harness; expect banner v3.18.1,
Rust 303, Go 53, harness 618/618). v3.18.2 fixes the
v3.18.1 audit LOW (DEPENDENCIES_OUTPUT/
SUNPRO_DEPENDENCIES hashed, machinery env namespaces
hashed by prefix; BUILD-REPORT §80). Phone v3.18.2
NOT VERIFIED (357 tests + 618-program harness; expect
banner v3.18.2, Rust 303, Go 54, harness 618/618).
v3.19.0 adds the local-first package registry
(`grass add`/`grass list`, exact name@version pins in
`grass.lock` v2, `import "name"` via the pin only, no
network fetch; BUILD-REPORT §81). Phone v3.19.0 NOT
VERIFIED (363 tests + 618-program harness; expect
banner v3.19.0, Rust 306, Go 57, harness 618/618).
v3.20.0 adds the WebAssembly target
(`grass build --target wasm32`, core subset only:
int/bool/float/string, functions, if/while, print and
ten builtins; arrays/maps/JSON/HTTP and other builtins
are compile errors naming the construct; no cc or new
dependency to build a .wasm on the phone, running one
needs a host such as Node — `examples/wasm-host.mjs`;
BUILD-REPORT §82). Phone v3.20.0 NOT VERIFIED
(368 tests + 618-program harness; expect banner
v3.20.0, Rust 309, Go 59, harness 618/618;
leak enforcement
should print `rss`; expect a
heartbeat line every 30s per stage and a total under
~10 minutes; Ctrl-C during a stage should stop it and exit
130, not orphan it). v3.21.0 adds the REPL (`grass repl`:
session chunks compiled whole through grassc in a temp dir,
bare expressions echo via print, :help/:show/:clear/:quit;
statement chunks replay earlier statements with output
suppressed but side effects repeated, stated in :help;
BUILD-REPORT §83). Phone v3.21.0 NOT VERIFIED
(374 tests + 618-program harness; expect banner
v3.21.0, Rust 309, Go 65, harness 618/618 `rss`).
v3.22.0 adds watch mode (`grass watch [--interval
ms] <file.grass>`: poll-based, no new dependency;
entry + transitive imports from the `grassc deps`
closure hashed by content each poll, 300ms debounce,
compile errors reported while watching continues,
deleted/restored files handled, a still-running
program killed by process group before recompiling,
program stdin /dev/null, Ctrl-C exits 0;
BUILD-REPORT §84). Phone v3.22.0 NOT VERIFIED
(380 tests + 618-program harness; expect banner
v3.22.0, Rust 309, Go 71, harness 618/618 `rss`).
v3.23.0 adds a declarative VS Code extension
(`editors/vscode/`: TextMate grammar for all 81
lexer keywords/builtins, `#` comments, brackets,
snippets; no extension code or dependencies, not
Marketplace-published, install via `vsce package`
or by copying the folder; LSP-lite needs a generic
LSP client, stated in `editors/vscode/README.md`;
BUILD-REPORT §85). Nothing changes on the phone
itself. Phone v3.23.0 NOT VERIFIED
(382 tests + 618-program harness; expect banner
v3.23.0, Rust 309, Go 73, harness 618/618 `rss`).
v3.24.0 adds namespace modules (`import "lib.grass"
as lib`, `lib.fn(...)`, also for pinned packages;
flat imports unchanged; BUILD-REPORT §86). Nothing
changes on the phone itself. Phone v3.24.0 NOT
VERIFIED (395 tests + 618-program harness; expect
banner v3.24.0, Rust 320, Go 75, harness 618/618
`rss`).
v3.25.0 adds the doc generator (`grass doc`:
Markdown API docs over the deps closure, read-only;
BUILD-REPORT §87), closing the post-v3.18 queue.
Nothing changes on the phone itself. Phone v3.25.0
NOT VERIFIED (398 tests + 618-program harness;
expect banner v3.25.0, Rust 320, Go 78, harness
618/618 `rss`).
v3.25.1 is an audit-fix release (BUILD-REPORT §88),
including the doc test fixture umask fix that blocked
the suite on Termux (umask 077 made the fixture 0600
where the test wanted 0640 preserved; the product was
correct, the fixture now chmods). Also: exec()
children stay in the program's process group so
watch/REPL kills reach them, watch sees import
symlink repoints, doc/build refuse to overwrite a
source. Phone v3.25.1 NOT VERIFIED (405 tests +
618-program harness; expect banner v3.25.1,
Rust 321, Go 84, harness 618/618 `rss`).
v3.25.2 is an audit-fix release (BUILD-REPORT §89):
watch group kills escalate until the group is empty
(a SIGTERM-trapping depth-2 grandchild is SIGKILLed,
not orphaned), plus doc title/param-comment and
case-variant duplicate-JSON-key LOWs. Phone v3.25.2
NOT VERIFIED (406 tests + 618-program harness;
expect banner v3.25.2, Rust 321, Go 85, harness
618/618 `rss`).
v3.26.0 adds the C runtime object cache
(BUILD-REPORT §90): the embedded json/http/sys/
float/clone runtimes compile once and are reused
from `~/.cache/grass/runtime-objects-v1` (0700)
only while source, compiler identity, driver
environment, and every header read are unchanged;
corruption recompiles, never a wrong link. Nothing
to install; `GRASS_RUNTIME_CACHE=off` disables it,
deleting the directory is always safe. First build
of a runtime-using program populates the cache, so
the phone suite's first compiles pay the old cost
and later ones skip the C compile. Phone v3.26.0
NOT VERIFIED (414 tests + 618-program harness;
expect banner v3.26.0, Rust 329, Go 85, harness
618/618 `rss`).
v3.27.0 adds visibility modules (BUILD-REPORT §92):
`pub fn` exports from its file, a file with no `pub`
exports everything as before, private functions stay
inside their file. Nothing to install. Phone v3.27.0
NOT VERIFIED (418 tests + 618-program harness;
expect banner v3.27.0, Rust 332, Go 86, harness
618/618 `rss`). Phone v3.27.0 was RED (Rust 330/332);
v3.27.1 fixes the two phone-only failures (BUILD-REPORT
§93): the HTTP leak gate retries a transient loopback
transport error a bounded number of times, and the
hardlink sub-cases are OUT-OF-CLAIM where Android
denies link() — expect an OUT-OF-CLAIM line for those
on the phone, not a failure and not a skip. Phone
v3.27.1 GREEN scoped (419 tests, Rust 333, Go 86,
harness 618/618 `rss`). v3.27.2 fixes flat import
followed by `pub fn` and makes Go OUT-OF-CLAIM lines
visible in the quiet gate (BUILD-REPORT §94). Phone
v3.27.2 NOT VERIFIED (420 tests + 618-program harness;
expect banner v3.27.2, Rust 334, Go 86, harness
618/618 `rss`). v3.28.0 adds the VS Code LSP client
(BUILD-REPORT §96); nothing to install on the phone.
Phone v3.28.0 NOT VERIFIED (421 tests + 618-program
harness; expect banner v3.28.0, Rust 334, Go 87,
harness 618/618 `rss`). v3.29.0 brings the wasm32
target to full parity (BUILD-REPORT §97): building a
.wasm on the phone still needs no clang/cc (the runtime
is an embedded blob merged by the encoder); running one
needs a host such as Node. Phone v3.29.0 NOT VERIFIED
(424 tests + 618-program harness; expect banner
v3.29.0, Rust 337, Go 87, harness 618/618 `rss`).
v3.29.1 fixes a CI-only test flake (BUILD-REPORT §99):
process-global env mutation in a parallel test changed
the runtime-cache key between builds; child-only env
now, plus a gate. Phone v3.29.1 NOT VERIFIED (425 tests
+ 618-program harness; expect banner v3.29.1, Rust 338,
Go 87, harness 618/618 `rss`). v3.29.2 closes the
v3.29.1 audit findings (BUILD-REPORT §100): env gate by
mutation name however reached, LSP broken-pipe survival
(server + VS Code client), strict initialize, one-line
wasm trap report in the Node host. Phone v3.29.2 NOT
VERIFIED (425 tests + 618-program harness; expect
banner v3.29.2, Rust 338, Go 87, harness 618/618
`rss`). v3.29.3 closes the v3.29.2 residual
findings (BUILD-REPORT §101): env gate by primitive,
LSP usage/UTF-8/initialize strictness, wasm host
failure labels. Phone v3.29.3 GREEN scoped (Rust
338, Go 87, harness 618/618 `rss`). v3.29.4 closes
the v3.29.3 fix-round findings (BUILD-REPORT §102):
env-gate siblings (nested target scan, comment
stripping, macro delimiters, sibling primitives, C
stripped scan), LSP capability depth, wasm
stack-overflow trap label, CLI closed-pipe exit.
Phone v3.29.4 NOT VERIFIED (425 tests + 618-program
harness; expect banner v3.29.4, Rust 338, Go 87,
harness 618/618 `rss`). Docs site (no bump,
BUILD-REPORT §103): structured guide in `docs/`,
Docsify-rendered for GitHub Pages (`main` + `/docs`);
the phone steps above are unchanged. v3.29.5 closes
the v3.29.4 fix-round findings (BUILD-REPORT §104):
env gate as a class property (macro/attribute
allowlists, unsafe/foreign keywords banned, manifest
allowlist), LSP notebookDocument capability checked.
Phone v3.29.5 NOT VERIFIED (425 tests + 618-program
harness; expect banner v3.29.5, Rust 338, Go 87,
harness 618/618 `rss`).
v1.0.0 restarts the public release line at the same surface
(BUILD-REPORT §105) and adds the npm route: with
`pkg install nodejs clang`, `npx grass-lang run hello.grass`
downloads the android-arm64 pair from the GitHub release,
verifies its SHA256, and caches it under
`~/.cache/grass-lang/1.0.0/android-arm64`. The from-source
steps above are unchanged. Phone v1.0.0 NOT VERIFIED (425
tests + 618-program harness; expect banner v1.0.0, Rust
338, Go 87, harness 618/618 `rss`). v1.1.0 (BUILD-REPORT
§106) replaces the WASM bump allocator with a free-list
allocator + arena mark/reset + memory stats. Phone v1.1.0
NOT VERIFIED (426 tests + 618-program harness; expect
banner v1.1.0, Rust 339, Go 87, harness 618/618 `rss`).
v1.2.0 (BUILD-REPORT §107) adds the math builtins
(pow/sqrt/log/exp/floor/ceil/round/abs/min/max/sin/cos/tan/
atan2 + PI/E). Phone v1.2.0 NOT VERIFIED (428 tests +
618-program harness; expect banner v1.2.0, Rust 341, Go 87,
harness 618/618 `rss`).
Note every program runs
`main` on a dedicated-stack pthread — if that misbehaves on
bionic, recursion past the inline budget (derived from the
host stack limit) stops with `grass: recursion too deep` on
stderr instead of crashing; the forced-inline tests in the
suite now confirm that path on the phone itself.

## What Grass does NOT need on the phone

No Docker, no root, no laptop, no LLVM install beyond what `pkg
install rust` already pulled in, no network at compile time (cargo
needs the network once, to download Cranelift; after that the build
is offline — `cargo build --offline` works once the crates are cached).
