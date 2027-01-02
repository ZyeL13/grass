# Examples

Every program in [`examples/`](https://github.com/ZyeL13/grass/tree/main/examples) is a proof program:
it compiles under the test gate, and the small ones below run
exactly as shown. Run any of them with `grass run <file>` once
Grass is built (see [Getting started](getting-started.md)), or
build a standalone executable with `grass build <file>`.

Outputs shown are the first lines; several examples print more.
Examples that need the network, a key, or arguments say so —
they are not run for you here.

## First programs

| Example | Shows | First output |
| --- | --- | --- |
| `examples/hello.grass` | The smallest program | `Hello, Grass` |
| `examples/fib.grass` | Untyped functions, recursion, inference | `55`, `610` |
| `examples/fizzbuzz.grass` | Loops, branches, string/int printing | `1`, `2`, `Fizz`, … |
| `examples/calc.grass` | Arithmetic and comparisons | `7`, `9`, `3`, … |
| `examples/functions.grass` | `=>` functions, calls, booleans | `49`, `42`, `true`, … |
| `examples/blockfn.grass` | Block functions, `return`, every path returns | `negative`, `zero`, `positive`, … |
| `examples/letmut.grass` | `let`, `let mut`, `:=` | `2`, `20`, `42` |
| `examples/sieve.grass` | A larger loop program (primes) | `[2, 3, 5, 7, …]`, `15`, `328` |

```bash
grass run examples/fib.grass
# 55
# 610
```

## Data

| Example | Shows | First output |
| --- | --- | --- |
| `examples/arrays.grass` | Array literals, `push`, indexing, `len` | `[5, 2, 8, 1, 9, 3]`, `6`, `28`, … |
| `examples/collections.grass` | Building arrays in loops | `[0, 1, 4, 9, 16]`, `21` |
| `examples/maps.grass` | String keys, insertion order, `has`/`del`, aliasing | `{"ana": 10, "budi": 8, "citra": 12}`, … |
| `examples/ownership.grass` | Sharing is the semantics; writes through aliases | `[9, 2, 3]`, … |
| `examples/clone.grass` | `clone` deep copy preserving sharing; functional `json_del` | `1`, `9`, `8`, `7`, … |
| `examples/dialog.grass` | The retired dialog surface, inert since v2.0.0 | `[5]`, `[5]` |
| `examples/floats.grass` | f64 literals, explicit conversion, IEEE edges | `[1.5, 2.25, 0.75]`, `1.5`, `0.30000000000000004`, … |
| `examples/rng.grass` | Deterministic RNG (v1.4): explicit seed, save/restore, 10,000-tick economy/combat replay | `0`, `-4767286540954276203`, … |
| `examples/math.grass` | Math builtins (v1.2): pow/sqrt/log/exp, floor/ceil/round, abs/min/max, trig, PI/E, NaN/-inf edges | `8.0`, `4.0`, `2.302585092994046`, … |
| `examples/json.grass` | Parse, accessors, construction, functional `json_set`/`json_push` | `object`, `zyel`, `31`, … |

The language guide walks through each of these shapes:
[arrays](language-guide.md#arrays), [maps](language-guide.md#maps),
[sharing](language-guide.md#sharing-is-the-semantics),
[floats](language-guide.md#floats-explicitly),
[JSON](language-guide.md#json-is-a-value-not-a-string-trick).

## Modules and packages

| Example | Shows | Run |
| --- | --- | --- |
| `examples/modules/` | Flat imports: `import "lib.grass"` merges into one namespace | `grass run examples/modules/main.grass` → `hello, grass`, `42` |
| `examples/modules-namespaced/` | `import "math.grass" as math`, `pub` visibility, a legacy module beside it | `grass run examples/modules-namespaced/main.grass` |
| `examples/packages/` | Local-first registry, exact pin, sha256-verified `grass.lock` | `grass list --registry examples/packages/registry`, then run `examples/packages/app/main.grass` |

Private functions in a `pub` file are invisible to importers and
never collide; a file with no `pub` exports everything, as
before. See [Modules](language-guide.md#modules) and
[Packages](tooling.md#packages-local-first).

## Automation

| Example | Shows | Needs |
| --- | --- | --- |
| `examples/http.grass` | HTTPS GET, status/body JSON, error values | Network; OpenSSL (`pkg install openssl ca-certificates` on Termux) |
| `examples/usable.grass` | Env key, custom `Authorization` header, atomic state write, `args()` | Network and an API key in the environment; read it before running |
| `examples/exec.grass` | `exec` by argv array; metacharacters are literal | Nothing; prints `hello; $(not a shell)` and `0` |
| `examples/monitor.grass` | The complete CLI: flags, JSON config, HTTPS with env key, atomic state, summary, nonzero exit | A config file and network; `--help` prints usage |

`examples/monitor.grass` is the one to copy. Its header states
the caveat plainly: the full response is stored in the state
file, so if an API echoes your key in its body, the key lands in
state too. Treat the state file as sensitive. The
[automation guide](automation-guide.md) explains each piece.

## Testing

`examples/sample_test.grass` is a `grass test` file: `assert`
with source location in the failure message.

```bash
grass test examples/sample_test.grass
```

Unchanged passes are reported `CACHED` and skipped by content
hash; `--no-cache` forces a rerun. A test that reads files, env,
the network, the clock, or `exec` output belongs under
`--no-cache` — the hash covers source, not the world. See
[Tooling](tooling.md#testing).

## WebAssembly

`examples/wasm.grass` compiles to a `.wasm` module with the
whole language, and `examples/wasm-host.mjs` is a Node host
implementing the full host contract for real:

```bash
grass build --target wasm32 examples/wasm.grass
node examples/wasm-host.mjs wasm.wasm one two
# 610
# grass-wasm
# 3.75
# true
# [3, 1, 2, 4]
# ana=10
# budi=7
# {"tags":["wasm","grass"],"n":2}
# [3, 1, 2]
# [a, b, c]
# [one, two]
```

`examples/wasm-ffi.grass` + `examples/wasm-ffi-host.mjs` show
the FFI (v1.3): entry-file `pub fn`s exported under bare
names, ABI version + JSON manifest discovery, int/float/
bool/string/json conversion, arena mark/reset per call.

```bash
grass build --target wasm32 examples/wasm-ffi.grass
node examples/wasm-ffi-host.mjs wasm-ffi.wasm
```

Building a `.wasm` needs no clang or `cc`, on the phone either.
The host contract and its stated bounds are in
[Tooling](tooling.md#webassembly-target).

## Contract preview

`examples/contract-preview.json` is the gated example for
`grass verify-contract`: an offline, read-only preview of a
proposed EVM contract call. It never signs, never sends, and has
no wallet/RPC/network code path. See
[Tooling](tooling.md#contract-verifier).
