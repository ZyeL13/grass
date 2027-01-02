# Builtin reference

Builtins are keywords: they can never be shadowed by a variable
or function of the same name. There are 101 lexer keywords in
total, control-flow words included; `as` and `pub` are
contextual and stay ordinary identifiers everywhere else.

Shapes below use `int`, `float`, `string`, `bool`, `array`,
`map`, and `json` for the Grass value types. "Error value" means
a JSON object `{"error": "msg"}`; "clean exit" means a message
on stderr and exit 1, never a crash. Bounds are part of the
contract. The narrative version is the
[language guide](../language-guide.md) and the
[automation guide](../automation-guide.md).

## Containers and values

| Builtin | Shape | Notes |
| --- | --- | --- |
| `len(x)` | array/map/string → int | Elements, entries, or string bytes. |
| `push(a, v)` | array, element → array | Returns a grown array; reassign to keep it. Amortized O(1) unaliased, O(n) copy aliased. |
| `has(m, k)` | map, string → bool | Key present. Average O(1) at 16+ entries. |
| `del(m, k)` | map, string → bool | Removes in place; true when it existed. O(n). |
| `clone(x)` | array/map/json → same | Deep copy preserving internal sharing. Scalar/string/bool is a compile error; polymorphic passes scalars through. |
| `print(x)` | value → — | One line, flushed. Arrays/maps print one level; JSON prints stringify form. Nested containers do not print — print the elements. |
| `assert(cond, msg)` | bool, string → bool | `true` on success; failure prints `grass: assertion failed at <file>:<line>: <msg>` and exits 1. |

## Numbers

| Builtin | Shape | Notes |
| --- | --- | --- |
| `to_float(n)` | int → float | Round to nearest; above 2^53 may lose precision. |
| `float_to_int(x)` | float → int | Truncate toward zero, saturating; NaN → 0. |
| `float_to_string(x)` | float → string | Shortest round-trip, byte-equal to `print`. Interned. |
| `to_string(n)` | int → string | Decimal text. |
| `to_int(s)` | string → json | `{"ok": true, "value": n}` or error value. Whitespace/sign allowed; fractions and out-of-range are errors, never truncation. |
| `pow(x, y)` | float, float → float | C `pow` / host `Math.pow` edges; `pow(0.0, 0.0)` is `1.0`. |
| `sqrt(x)` | float → float | Negative input is `nan`. |
| `log(x)` | float → float | Natural log; `log(0.0)` is `-inf`, negative is `nan`. |
| `exp(x)` | float → float | Overflow is `inf`. |
| `floor(x)` / `ceil(x)` | float → float | Preserve `-0.0`. |
| `round(x)` | float → float | Half away from zero (`round(-2.5)` is `-3.0`). |
| `abs(x)` | int → int, float → float | `abs` of i64::MIN wraps, like integer overflow. |
| `min(a, b)` / `max(a, b)` | same-type numbers → same | Mixing int/float is a compile error. Float NaN propagates; `-0.0`/`0.0` keep the signed zero rule of wasm `f64.min/max`. |
| `sin(x)` / `cos(x)` / `tan(x)` | float → float | Radians. |
| `atan2(y, x)` | float, float → float | Radians, -PI..PI. |
| `PI` / `E` | float constants | No parentheses. |

Math precision contract: `sqrt`/`floor`/`ceil`/`round`/`abs`/
`min`/`max` are exact on both targets. Transcendentals
(`pow`/`log`/`exp`/`sin`/`cos`/`tan`/`atan2`) are C libm
native and host `Math.*` on WASM: within a few ulp of the true
value, not guaranteed bit-identical across targets. NaN and
Infinity follow IEEE/libm, never a clean exit.

| `rng_seed(seed)` | int → int | Seed the deterministic RNG; returns the previous state (save/restore). |
| `rng_next()` | → int | Next draw, full i64 range. |
| `rng_range(bound)` | int → int | Draw in `[0, bound)`, equiprobable (rejection sampling). Non-positive bound is a clean exit. |
| `rng_float()` | → float | Draw in `[0, 1)`, top 53 bits scaled by 2^-53. |

Deterministic execution contract (v1.4): the RNG is
splitmix64 over defined 64-bit unsigned arithmetic, so the
same seed and the same sequence of draws produce the same
values on native and WASM, bit for bit. The state starts at
0 — deterministic, never clock-seeded — and `rng_seed`
returns the previous state, so a simulation can save,
replay from an initial state plus a sequence of actions,
and restore. Golden tests pin the seed-42 sequence and a
10,000-tick economy/combat replay identically on both
targets. This is a simulation RNG, not a cryptographic
one: the sequence is predictable from the seed by design.
Host-dependent builtins (`now_ms`, `env`, files, HTTP,
`exec`) are outside the contract; a deterministic program
seeds explicitly and keeps them out of the replayed path.

Integers and floats never mix implicitly; these conversions are
the explicit crossing. Integer overflow wraps; integer division
or remainder by zero traps. Float division by zero is IEEE
`inf`/`nan`.

## Strings

String results are interned, bounded by the distinct strings the
program produces. The 16 MiB cap below is a clean exit naming
the builtin — a string has no error-value channel.

| Builtin | Shape | Notes |
| --- | --- | --- |
| `concat(a, b)` | string, string → string | Over 16 MiB is a clean exit. Loop concat is O(n²), stated. |
| `contains(a, b)` | string, string → bool | Substring test. |
| `starts_with(a, b)` | string, string → bool | Prefix test. |
| `trim(s)` | string → string | ASCII whitespace. |
| `substring(s, start, end)` | string, int, int → string | Byte indices, end exclusive, clamped. Splitting a multi-byte character is a clean exit. |
| `replace(s, from, to)` | string ×3 → string | Non-overlapping, left to right. Empty `from` is a clean exit. |
| `split(s, sep)` | string, string → array | Empty pieces kept; `""` splits to one empty piece. Empty separator, over 1,000,000 pieces, or a piece over 16 MiB is a clean exit. |
| `join(parts, sep)` | array, string → string | Over 16 MiB is a clean exit. |
| `path_join(a, b)` | string, string → string | Exactly one `/`; absolute `b` replaces `a`; no other normalization. |

## JSON

One dynamic type. Numbers keep their kind (int vs float);
accessors are strict by kind. Parse nesting is capped at 128,
duplicate keys are last-wins at first position, `\u0000` is
rejected, and wrong-kind access, a missing key, or an
out-of-range index is a clean exit naming the builtin.

| Builtin | Shape | Notes |
| --- | --- | --- |
| `json_parse(s)` | string → json | Errors carry the byte position; beyond-i64 integers and overflowing floats are parse errors. |
| `json_stringify(v)` | json → string | Compact form; each number kind round-trips. Refuses non-finite floats. |
| `json_kind(v)` | json → string | `"null"`/`"bool"`/`"int"`/`"float"`/`"string"`/`"array"`/`"object"`. |
| `json_get(v, k)` | json, string → json | Object member. |
| `json_at(v, i)` | json, int → json | Array element. |
| `json_len(v)` | json → int | Array/object/string length by kind. |
| `json_has(v, k)` | json, string → bool | Object key present. |
| `json_as_int(v)` | json → int | Strict: a float kind is a clean exit naming the fix. |
| `json_as_float(v)` | json → float | Strict: an int kind is a clean exit naming the fix. |
| `json_as_string(v)` | json → string | Interned. |
| `json_as_bool(v)` | json → bool | |
| `json_is_null(v)` | json → bool | |
| `json_obj()` / `json_arr()` / `json_null()` | → json | Empty object/array, null. |
| `json_from_string(s)` | string → json | Leaf constructors; `json_from_float` refuses non-finite. |
| `json_from_int(n)` | int → json | |
| `json_from_float(x)` | float → json | |
| `json_from_bool(b)` | bool → json | |
| `json_set(o, k, v)` | json, string, json → json | Functional shallow copy; existing key keeps position. Depth cap 128, key cap 16 MiB. |
| `json_push(a, v)` | json, json → json | Functional shallow copy. Repeated building is O(n²), stated. |
| `json_del(o, k)` | json, string → json | Functional copy without the entry; missing key is still a copy. |

## Error values

| Builtin | Shape | Notes |
| --- | --- | --- |
| `is_error(v)` | json → bool | True exactly for an object whose `"error"` entry is a string. |
| `error_message(v)` | json → string | The message, or `""`. Interned. |
| `with_context(v, ctx)` | json, string → json | New `{"error": "ctx: msg"}`; passthrough otherwise. Message cap 16 MiB. |
| `expect_ok(v, ctx)` | json, string → json | Passthrough, or flush + `grass: <ctx>: <msg>` to stderr + exit 1. |

## Outside world

Failure here is an error value, never an exit, unless the table
says clean exit. No error message echoes a path, content, header
value, or env value. There is no path sandbox and no process
sandbox: the program runs with your own permissions.

| Builtin | Shape | Notes |
| --- | --- | --- |
| `args()` | → array | Program arguments, fresh array; non-UTF-8 reads as `""`. |
| `env(name)` | string → string | `""` when unset or non-UTF-8. Cannot set variables. |
| `read_file(path)` | string → json | `{"ok": true, "content": ...}` or error. 4 MiB cap, UTF-8/no NUL, non-regular refused. |
| `write_file(path, s)` | string, string → json | Atomic temp+fsync+rename, 16 MiB cap, new files 0600, symlink replaced not followed. |
| `append_file(path, s)` | string, string → json | `O_APPEND`+fsync, 16 MiB cap, symlink refused. Not atomic. |
| `read_stdin()` | → json | All of stdin to EOF, 4 MiB cap, UTF-8/no NUL. Second call reads `""`. |
| `list_dir(path)` | string → json | Sorted names only; over 10,000 entries is an error. |
| `file_exists(path)` | string → bool | Symlinks followed; dangling is `false`. |
| `mkdir(path)` | string → json | Single level; existing directory is ok. |
| `remove_file(path)` | string → json | Refuses directories; missing is an error. |
| `sleep_ms(n)` | int → int | Clamps to 0..=60000, returns the clamped value. |
| `now_ms()` | → int | Wall-clock epoch milliseconds; can step backwards. |
| `format_ms(ms)` | int → string | ISO-8601 UTC; year outside 0000–9999 is a clean exit. Interned. |
| `eprint(s)` | string → int | One line to stderr; returns `len(s)`. |
| `exit_code(n)` | int → never | Clamps to 0..=255, flushes, never returns. |
| `exec(cmd, args)` | string, array → json | Argv only, never a shell. `{"ok": true, "code", "stdout", "stderr"}` or error. 30s deadline, 4 MiB per stream, 1024 args / 1 MiB argv, UTF-8 output. |

## HTTP

All four return `{"status": n, "body": s}` for any server answer
or `{"error": "..."}` for a network/protocol failure. HTTPS
only, certificate verification always on and impossible to
disable from Grass, 30s total deadline, 4 MiB body cap, 64 KiB
header cap, at most 5 redirects, downgrade refused. See the
[automation guide](../automation-guide.md#https) for the full
contract.

| Builtin | Shape | Notes |
| --- | --- | --- |
| `http_get(url)` | string → json | |
| `http_post_json(url, body)` | string, string → json | Body sent as JSON. |
| `http_get_h(url, headers)` | string, map → json | Headers a map of strings; validated before connecting. |
| `http_post_json_h(url, body, headers)` | string, string, map → json | `Authorization` stripped cross-origin; other credential headers are caller responsibility. |
