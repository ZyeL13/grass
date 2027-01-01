# CLI reference

`grass` is the Go shell; `grassc` is the Rust compiler core. The
CLI invokes `grassc` as a plain subprocess once per compile — no
daemon, no service, nothing to keep alive on a phone. The CLI
never parses Grass code to decide validity; every diagnostic is
the compiler's.

`grassc` lookup order: `$GRASS_GRASSC`, next to the `grass`
binary, on `PATH`, `../compiler/target/release/grassc` (fresh
checkout), then `./grassc`.

## Commands

| Command | What happens |
| --- | --- |
| `grass run <file>` | Compile to a temp dir, run the binary, stream its output, exit with its exit code. No binary left behind. |
| `grass repl` | Interactive session: statements, bare expressions echo, `:help`/`:show`/`:clear`/`:quit`. Piped stdin works with no prompts. |
| `grass watch [--interval <ms>] <file>` | Compile and run; poll the file + transitive imports by content hash and rerun on change. Ctrl-C stops, exit 0. |
| `grass build <file> [-o out]` | Compile to `out` (default: file name without `.grass`). Prints `Built <path>`. |
| `grass build --target wasm32 <file> [-o out.wasm]` | Compile the whole language to a WebAssembly module (default: file name with `.wasm`). |
| `grass check <file>` | Compile to a temp dir and discard it. Prints `OK: <file> compiles` or diagnostics. |
| `grass version` | Versions of `grass` and `grassc`, plus platform and compiler path. |
| `grass --help` | Welcome/identity frame, commands, grammar sketch. |
| `grass fmt [--check] <file-or-dir>...` | Conservative formatter; directories expand non-recursively, `--check` reports every unformatted file without writing, `grass fmt -` formats stdin to stdout. |
| `grass test [--no-cache] [file-or-dir]` | Run `*_test.grass` (non-recursive, sorted, cap 256). PASS/FAIL/CACHED per file + summary; unchanged passes skip via `.grass-test-cache.json`. |
| `grass lock <file>` | Pin the entry file + every transitive import by sha256 in `grass.lock` next to the entry (paths relative to it). |
| `grass verify <file>` | Read-only: recompute the pins and report changed/added/removed drift vs `grass.lock`; writes, compiles, and runs nothing. |
| `grass add [--registry <dir>] <name>@<version> [entry]` | Pin an exact package from a local registry index into `grass.lock` (sha256 verified against the index; no network, `--fetch` rejected). |
| `grass list [--registry <dir>]` | List `name@version` entries in a local registry index (default `./registry` or `$GRASS_REGISTRY`). |
| `grass doc <file> [-o out.md]` | Markdown API docs for the file + transitive imports; read-only, nothing runs. |
| `grass lsp` | Language Server Protocol over stdio (LSP-lite): full-sync diagnostics from `grassc diagnose` on the unsaved buffer, hover, completion. No arguments; stdout is protocol-only. |
| `grass verify-contract [--yes] <preview.json>` | Offline, read-only preview of a proposed EVM contract call. Never signs, never sends, no wallet/RPC/network. |

`run` / `build` / `check` accept `--interactive` and `--strict`
for compatibility; both are inert since v2.0.0 (one-line note),
as is a `grass.policy` file next to the source (validated, then
ignored). `--target native` is the default native executable;
`run`/`check` reject `--target` rather than silently using
native.

## Exit codes

Exit codes never change for styling, and each command keeps its
own contract:

- `grass run` exits with the program's exit code.
- `grass check` / `grass build` exit nonzero on diagnostics; a
  rejected or unwritable build leaves any existing output
  byte-identical.
- `grass test` exits 1 when any test fails (a broken or
  non-regular symlinked test is a loud SKIP that fails the run),
  2 for usage errors and no tests found.
- `grass verify` exits 1 on drift, 0 when the tree matches the
  pins. It is point-in-time; it proves nothing about the next
  second.
- `grass verify-contract` exits 0 acknowledged, 1 verification
  failed/refused, 2 usage.
- `grass watch` exits 0 on Ctrl-C, 143 on SIGTERM, after
  cleaning up the running program the same way.
- Usage errors exit 2. A diagnostic with file + line + column is
  the compiler working as designed: fix the exact token it
  points at.

## Terminal style

Report commands (`test`, `fmt`, `lock`, `verify`, `build`,
`check`) render a tree on a terminal under a one-per-invocation
sprout header:

```text
  \ | /
 -- 🌱 --  grass 3.29.5
  / | \   growing something reliable

grass test
├─ a_test.grass ✓ 0.12s
└─ b_test.grass ✗
   └─ assertion failed at b_test.grass:2

1/2 passed · 1 failed
```

Piped output is byte-identical to the plain form (no sprout, no
ANSI, no tree glyphs) unless `--pretty` forces the styled form —
and even then ANSI color never enters a pipe. `--quiet`
suppresses header and summary and keeps failures. `NO_COLOR`
keeps the sprout and tree, drops color; `TERM=dumb` drops the
header. Styling writes only to stdout: errors keep their current
channel, byte-identical, and exit codes never change.
`grass run` renders nothing of its own — program output is never
decorated. Decoration is never information: ✓/✗ carry the
meaning without color.

## Environment

| Variable | Effect |
| --- | --- |
| `GRASS_GRASSC` | Path to `grassc`; overrides the search order. |
| `GRASS_REGISTRY` | Default local registry directory for `grass list` / `grass add`. |
| `GRASS_RUNTIME_CACHE_DIR` | Where compiled C runtime objects are cached; empty disables. |
| `GRASS_RUNTIME_CACHE=off` | Disable the runtime-object cache. |
| `GRASS_NO_DEDICATED_STACK=1` | Force the inline-stack path (recursion budget from the host stack limit). |
| `NO_COLOR` | Drop color, keep structure. |
| `TERM=dumb` | Drop the sprout header. |
| `CC` | The C compiler used at link time. Present-but-empty is not absent; the test cache hashes it as named and resolved. |

Grass programs themselves cannot set environment variables, and
no error message echoes an env value. See
[Architecture](../architecture.md) for the runtime-object cache
key and its stated trust limit.

## See also

- [Tooling](../tooling.md) — formatter, tests, lockfile,
  registry, doc generator, LSP, watch, REPL, WASM, contract
  verifier in depth
- [Builtin reference](builtins.md) — the language surface the
  CLI compiles
- [Grammar reference](grammar.md) — exact syntax
