# Tooling

The CLI is part of the language's trust story: a short,
checkable loop between drafting a program and knowing whether it
is safe to run. Commands are listed in the
[CLI reference](reference/cli.md); this page is how each tool
behaves and where it stops.

## Formatter

`grass fmt` is conservative: reindent by brace depth, trim,
collapse blank lines. It takes several files and directories
(`grass fmt .` formats every `.grass` in a directory,
non-recursive, cap 256), `--check` reports **every**
unformatted file instead of stopping at the first, and
`grass fmt -` formats stdin to stdout — the editor
format-on-save hook.

Unchanged files are not rewritten. A rewrite never follows a
symlink — leaf, directory, any parent component of the named
path, or a symlink named before a `..`; `--check` reads through
all of them and its advice names the real file. A file the
process cannot write under its applicable permission class is
refused, not replaced through a writable directory. Writes are
atomic (temp file + fsync + rename, mode preserved): a failed
write leaves the original byte-identical and stops the batch; a
SIGKILL/power loss mid-write may leave a `.grass-tmp-*` temp
file behind, with the original untouched until the rename
lands. Atomic rename breaks hardlinks and drops xattrs/ownership
(the mode, setuid bits included, is preserved) — the same
trade-off `write_file` states.

## Testing

`grass test [--no-cache] [file-or-dir]` runs `*_test.grass`
files: directory mode is non-recursive, sorted, at most 256
files; each test gets a 30s timeout and 64 KiB captured output.
It prints PASS/FAIL per file plus a summary and exits 1 when any
test fails, 2 for usage errors and no tests. A symlinked test
file pointing at a regular file is followed and run; a broken
or non-regular one is a loud SKIP that fails the run, never
silently ignored. `assert(cond, msg)` is the assertion builtin;
its failure message names the file and line the assert was
written in, imports included. See `examples/sample_test.grass`.

Unchanged passes skip: a test that passed is reported `CACHED`
and not recompiled or rerun while the test file, every
transitive import, the Grass version, the `grass` and `grassc`
binaries, the compile environment, the platform, and the working
directory are unchanged. Passes are recorded by sha256 closure
hash in `.grass-test-cache.json`; only passes are recorded, any
failure evicts the entry, concurrent runs merge their deltas
under a bounded-wait lock, and a missing or corrupt cache reruns
everything. `--no-cache` neither reads nor writes it.

The honest limit: the hash covers source and machinery inputs,
not the world. A test that reads files, env, the network, the
clock, or `exec` output belongs under `--no-cache`, and anyone
who can write the cache can forge a pass, so delete it in
directories that are not yours.

## Lockfile

`grass lock <file>` pins the entry file and every transitive
import by sha256 plus byte count in `grass.lock` next to the
entry, with paths relative to the lock directory so a checkout
can move as a tree. The file list comes from the compiler's own
loader (`grassc deps`), so the lock cannot disagree with what
would compile. Writing is atomic and a symlinked lockfile is
refused.

`grass verify <file>` recomputes the pins and reports
changed/added/removed drift, exit 1 on drift. It writes nothing,
compiles nothing, and runs nothing. A malformed lockfile —
unknown field, wrong version, duplicate path, malformed sha256,
trailing garbage, a second JSON value — is a clean error, not a
pass. Verify is point-in-time; it proves nothing about the next
second.

## Packages (local-first)

A registry is a local directory holding a `registry.json` index
plus the `.grass` files it names. `grass list [--registry <dir>]`
lists it (default `./registry`, or `$GRASS_REGISTRY`);
`grass add [--registry <dir>] math@1.0.0 [entry.grass]` resolves
that exact name@version locally, verifies the file against the
index sha256, and pins name, version, path, and sha256 in
`grass.lock`. Source imports by name — `import "math"` or
`import "math@1.0.0"` — and the compiler resolves only through
the nearest `grass.lock` pin at or above the importing file,
verifying the hash before merging; a changed package file is a
compile error, not a silent substitution.

Versions are exact `x.y.z` (optional `-pre`/`+build`): no
ranges, no `latest`, one pinned version per name. There is no
network path: a URL registry is rejected and `--fetch` is parsed
only to be rejected clearly — copy packages into a local
registry instead. Example: `examples/packages/`.

## Doc generator

`grass doc <file.grass>` prints Markdown API documentation for
the entry file and every transitive import; `-o out.md` writes
it atomically instead. The file list comes from `grassc deps`,
so the documented set is exactly the set that would compile.
Nothing is compiled to a binary and nothing runs.

Extraction is lexical and stated as such: imports (flat and
`as alias`), function signatures as written (untyped), `main`
marked as the entry point, and the contiguous `#` comment block
directly above a function as its documentation — Grass has no
doc-comment syntax, so that block is the convention. A `pub`
file documents only its exported surface. An output that is a
source in the documented closure — entry, import, or hardlink —
is refused, and comment text, paths, and import strings are
escaped so they render as text, never markup.

## Editors and LSP

Syntax highlighting for vim and nano (the editors that exist in
Termux) lives in `editors/` with install steps. The VS Code
extension in `editors/vscode/` adds a TextMate grammar,
language configuration, snippets, and an LSP client that wires
`grass lsp` diagnostics, hover, and completion into the editor.
The client is dependency-free plain CommonJS with a hand-rolled
JSON-RPC layer — no `vscode-languageclient`, no TypeScript, no
build step — and it only starts the server in a trusted
workspace, because the command comes from settings. The
extension is **not published to the Marketplace**: package it
with `vsce` or copy the folder into `~/.vscode/extensions/`
(steps in `editors/vscode/README.md`). Live VS Code behaviour is
not claimed as tested beyond the manifest/wiring gates.

`grass lsp` speaks the Language Server Protocol over stdio —
diagnostics, hover, and completion, nothing else advertised.
Diagnostics come from read-only `grassc diagnose` on the unsaved
buffer: lex, parse, merge, typecheck, JSON diagnostics out — no
codegen, no link, no execution, no file written. Full-sync
documents only, `file://` URIs only, bounds stated: 4 MiB
messages, 1 MiB documents, 32 open documents, 100 diagnostics
per round, 128 completion items, a 15s diagnose deadline.
Definition, references, rename, formatting, code actions,
workspace symbols, incremental sync, and untitled buffers are
rejected scope, stated in `editors/README.md`. Keyword lists in
every editor file mirror the lexer and are gated both ways, so a
stale or missing keyword fails the suite.

## Watch

`grass watch [--interval <ms>] <file.grass>` compiles and runs
the program, then reruns it whenever the source changes. It is
poll-based on purpose: no filesystem-notification dependency, no
daemon, the same code path on Linux and Termux. The watched set
is the entry file plus its transitive imports — the exact
closure `grassc deps` reports, including import symlink
spellings, so repointing a symlink reruns instead of leaving the
stale program up — plus `grass.policy` and `grass.lock` beside
the entry. Every poll (default 500ms, bounds 50..60000ms) hashes
contents with sha256: touching a file does not rerun, a
same-size same-mtime edit does. A change must stay stable for a
300ms debounce before it reruns.

Compile errors are reported and watch keeps polling; fixing the
file reruns. A still-running program is killed on the next
change, before recompiling: SIGTERM to its process group
(`exec()` children included), a 2s grace, then SIGKILL, with a
bounded final wait. What is running therefore always matches
the last successful compile of the current source; a broken edit
leaves nothing running. The program's stdin is `/dev/null` and
`args()` is empty. Environment changes are not watched; restart
watch for those.

## REPL

`grass repl` is an interactive session over the same compiler:
statements, `fn` definitions, imports, and bare expressions
that echo their value. Multi-line input continues while
brackets are unbalanced. Commands: `:help`, `:show` (the
generated program the session compiles to), `:clear`,
`:quit`/`:exit`. Piped stdin is a script: no banner, no prompts,
exit 1 if any chunk failed.

How it works, honestly: Grass is compiled and the CLI has no
interpreter, so the session is source chunks recompiled whole
through `grassc` on every chunk. Running a statement **replays**
every earlier statement: their output is suppressed, but their
side effects repeat — `write_file`, HTTP, `exec`, and `sleep_ms`
in an earlier chunk happen again on every later statement chunk.
That is the stated cost of a compiled REPL with no hidden
interpreter; keep side-effecting chunks for last, or use
`grass run` on a file. A chunk joins the session only after it
compiles and exits 0, so a failed chunk never poisons the
session — but side effects it already made are not undone.

## WebAssembly target

`grass build --target wasm32 <file.grass>` compiles the whole
language to a `.wasm` module: arrays, maps, JSON, clone, string
builtins, and the host-dependent builtins through the `env`
host contract. Type errors are identical on both targets (shared
typechecker): wasm accepts nothing native rejects. Building a
`.wasm` needs no clang or `cc`, on the phone either — the
runtime is compiled offline, embedded as base64 text, and
tree-shaken at build time to the entry points the program uses.

The module exports `memory`, `main`, the FFI ABI accessors
(`grass_abi_version`, `grass_abi_manifest_ptr/len`; entry-file
`pub fn`s export under their bare names with int/float/bool/
string/json crossing, `grass_init` and
`grass_last_error_ptr/len` when any exist), and the memory
controls (`grass_alloc`/`grass_free`/`grass_arena_mark`/
`grass_arena_reset`/`grass_memory_*`), and imports only what
the program uses, from module `env`: print/eprint, assert,
exit, float formatting/parsing, a `fatal` import that mirrors
native clean fatals instead of bare traps, and `host_call` for
the host-dependent builtins, with the native
`{"ok": ...}` / `{"error": ...}` / `{"status": n, "body": s}`
shapes. There is no WASI; files/env/args/clock/network come from
the host contract. `examples/wasm-host.mjs` is a Node host
implementing the whole contract for real; its stated limits are
in that file's header.

Bounds, stated: allocation is a boundary-tag free-list
allocator with arena watermarks; runtime temporaries are freed
and reused, and resetting to a watermark between frames/calls
bounds repeated allocation by the live set plus fragmentation.
Grass values are arena-owned, so copy out anything kept across
a reset. Clone nesting is capped at 8192
levels; user recursion depth is the host's stack, so overflow
traps instead of native's clean recursion message; integer
division/remainder by zero traps, as native, and wasm also
traps `i64::MIN / -1` where ARM64 native wraps; the hash index
seed is fixed for deterministic output, so crafted keys can
degrade map/JSON lookups toward quadratic — correctness and
insertion order unaffected. A function over 500 parameters or
over 50000 locals is a named compile error. The host needs
WebAssembly 2.0 (Node, current browsers, wasmtime). Output is
deterministic: same source, same bytes.

## Contract verifier

`grass verify-contract <preview.json>` previews a proposed EVM
contract call offline and read-only. One strict JSON object
(unknown/duplicate fields and trailing data refused;
secret-looking fields — private key, seed, password — refused
loudly, because this tool never handles them): `chain_id`, `to`
(mixed-case must carry a valid EIP-55 checksum; the zero address
is refused), `value_wei` as a canonical decimal string,
`function` + `args` and/or raw `calldata` (when both are given
they must agree byte-for-byte; supplied calldata is decoded
canonical-only), optional `gas_limit` checked against the
intrinsic minimum, optional `expected_codehash` vs supplied
`deployed_code`, compared locally. ABI subset: address, bool,
uintN, intN, bytesN, bytes, string, one-dimensional arrays of
static types; tuples and nested/dynamic arrays are refused,
never guessed.

The preview always prints in full; the verdict needs
acknowledgement — type the last 6 hex of the calldata hash on a
terminal, or explicit `--yes` for scripts; a non-terminal
without `--yes` is refused. Exit 0 acknowledged, 1 verification
failed/refused, 2 usage. It **never signs and never sends**: no
wallet, no RPC, no network code path. Example:
`examples/contract-preview.json`.
