# Language guide

Grass has braces, not indentation; comments start with `#`;
semicolons are optional. There are no type annotations — the
compiler infers — and no garbage collector: ownership is exact
reference counting. This page is the tour. Exact syntax is in the
[grammar reference](reference/grammar.md), every builtin is in
the [builtin reference](reference/builtins.md), and the edges
are collected in [Honest limits](limits.md).

## Programs and functions

A program is imports first, then function definitions. `fn main()`
is the entry point: no parameters, a block body, and it cannot
return a value or be called.

```grass
fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }

fn main() {
    print(fib(10))   # 55
}
```

Functions carry no type annotations. A parameter's type is
pinned by the body and by the call sites — `x * x` forces `x` to
be a number, `f(42)` forces `f`'s parameter to be a number. A
parameter nothing constrains stays flexible: `fn id(x) => x`
works with a number, a string, or true/false, and each call's
type comes from its own argument. What the body pins down, every
call must respect — `square("a")` is a compile error pointing at
the call, not a crash at runtime.

Block-bodied functions sit alongside the one-line `=>` form:

```grass
fn classify(n) {
    if n < 0 {
        return "negative"
    } else if n == 0 {
        return "zero"
    }
    return "positive"
}

fn main() {
    print(classify(0 - 3))
    print(classify(0))
    print(classify(9))
}
```

Every path through a block function must return (checked),
parameters are mutable, and recursion, mutual recursion, and
forward references all work. Duplicate functions and duplicate
parameters are errors. Variables and functions live in separate
namespaces.

## Bindings: immutable by default

```grass
fn main() {
    let c = 42
    print(c)
}
```

`let x = ...` cannot be assigned to afterwards; `let mut x = ...`
can; `x := ...` is the shorthand for `let mut`. Assigning to an
immutable binding is a compile error that points at the exact
assignment, with the source line and a caret under the column.
Diagnostics always name the variable or operator involved.

Scope is function-wide. There is no ordinary shadowing — the
`for` variable is the exception, and nested loops may reuse the
same name. A variable declared inside a branch or loop and used
after it is a compile error (`may not be initialized here`):
definite assignment is checked, because reading it could load an
empty slot.

## Values

Grass values are:

- 64-bit **integers** (`42`)
- IEEE-754 **floats** (`1.5`, `1e3`, `1.5e-3`)
- **strings** (double-quoted; escapes `\"`, `\\`, `\n`, `\t`)
- **booleans** (`true`, `false`)
- **arrays** — homogeneous, nested arrays included
- **maps** — string keys, one homogeneous value type per map
- **JSON values** — one dynamic type, taken apart explicitly

There are no custom types, no type annotations, no NUL bytes in
string literals, and no string indexing. Integer overflow wraps
silently (two's-complement i64); division or remainder by zero
traps at runtime with no Grass-level message — check the divisor
if that matters. Lines already printed survive the trap.

### Operators

Arithmetic `+ - * / %`, unary `-`, comparisons
`== != < <= > >=`, and short-circuit `&&` / `||`. There are no
chained comparisons (`a < b < c` is an error). String `==`/`!=`
is exact byte equality; ordering on strings and array/map/JSON
equality are compile errors, as is a string comparison whose
operand type is only known at a call site. `if` is also an
expression, and it always needs its `else`:

```grass
fn main() {
    n := 7
    label := if n % 2 == 0 { "even" } else { "odd" }
    print(label)
    print(n > 0 && n < 10)
}
```

## Control flow

`if` / `else if` / `else`, `while`, and `for x in ...` over
arrays and maps. `break` and `continue` work in both loops.

```grass
fn main() {
    total := 0
    for n in [5, 2, 8, 1] {
        if n == 2 {
            continue
        }
        total = total + n
    }
    print(total)   # 14

    i := 0
    while i < 3 {
        print(i)
        i = i + 1
    }
}
```

## Arrays

```grass
fn sum_from(a, i) => if i >= len(a) { 0 } else { a[i] + sum_from(a, i + 1) }

fn main() {
    a := [5, 2, 8, 1]
    print(a)              # [5, 2, 8, 1]
    print(sum_from(a, 0)) # 16
    a[0] = 99
    print(a)              # [99, 2, 8, 1]
    a = push(a, 7)
    print(a)              # [99, 2, 8, 1, 7]
}
```

Arrays are homogeneous and heap-allocated. Indexing is
bounds-checked: an out-of-range index prints
`grass: index 5 out of bounds (array length 3)` to stderr and
exits 1 — it never reads arbitrary memory. `len(a)` counts
elements; `len(s)` counts string bytes.

`push(a, v)` returns a grown array; write `a = push(a, v)`. The
cost is stated, not hidden: repeated `a = push(a, v)` with no
alias appends in place in spare capacity and is amortized O(1)
per append, while pushing onto a shared/aliased array copies
O(n) words per push, because the alias must not see the append.
Capacity is at most about twice the length.

## Maps

```grass
fn main() {
    scores := {"ana": 10, "budi": 7}
    scores["citra"] = 12
    print(scores)               # {"ana": 10, "budi": 7, "citra": 12}
    print(has(scores, "citra")) # true
    for name in scores {
        print(name)             # ana, budi, citra — insertion order
    }
}
```

Mixed value types are a compile error that says so —
heterogeneous data is the JSON value type below. The empty map
`{}` takes its value type from context, like `[]`. Keys are any
string expression, not only literals. A missing key prints
`grass: key not found: "ana"` and exits 1, like an out-of-bounds
index. `len(m)` counts entries; `has(m, "ana")` tests a key and
`del(m, "ana")` removes one, returning whether it existed.

Entries keep **insertion order**: updating keeps position,
delete-then-reinsert appends, a duplicate literal key updates in
place. Lookup, insert, update, and `has` are a linear scan below
16 entries and use a seeded-hash index at or above 16 — average
O(1), worst case still linear under crafted keys, and delete is
O(n). Mutating a map during `for` iteration is defined (a live
index walk) but don't.

## Sharing is the semantics

```grass
fn main() {
    a := [1, 2, 3]
    b := a
    b[0] = 9
    print(a)   # [9, 2, 3] — b shares a; the write is visible
}
```

`b := a` *shares* the array or map. Both names stay usable, a
write through one is visible through the other, and there are no
moves and no use-after-move errors. Passing a container to a
function, storing a call result, taking an element out of a
container — all share, all alias truthfully. Numbers, strings,
and booleans copy freely.

This is **reference counting**, and it is exact: the invariant
is **refcount equals live references**, freed exactly at zero,
nested elements and map key copies included. Reference cycles
cannot be constructed — the type checker's occurs check rejects
infinite types (`a[0] = a` is a type error) — so counting needs
no cycle collector. Immutability is binding-level, not
value-level: an alias can still mutate a shared array or map,
and the write is visible through the immutable name.

When independence is what you want, `clone(x)` deep-copies an
array, a map, or a JSON value: no part of the copy aliases the
original, while sharing *inside* the value is preserved — a
child shared twice in the original is one shared child in the
copy. Cloning a number, string, or bool is a compile error
naming why; a polymorphic helper (`fn dup(x) => clone(x)`)
clones containers and passes scalars through. See
`examples/clone.grass`.

## Floats, explicitly

```grass
fn average(xs) {
    total := 0.0
    for x in xs { total = total + x }
    return total / to_float(len(xs))
}

fn main() {
    prices := [1.5, 2.25, 0.75]
    print(prices)              # [1.5, 2.25, 0.75]
    print(average(prices))     # 1.5
    print(0.1 + 0.2)           # 0.30000000000000004
    print(1.0 / 0.0)           # inf
}
```

Float literals carry a fraction and/or an exponent; `1.` and
`.5` are clean errors naming the fix, and a literal that
overflows f64 (`1e999`) is rejected rather than rounded to
infinity. Arithmetic and comparisons on two floats follow IEEE
semantics: division by zero is `inf`/`-inf`/`nan`, never a trap;
every NaN comparison is false except `!=`; `-0.0 == 0.0`; `%`
is the truncated remainder with the sign of the dividend.

**Integers and floats never mix implicitly.** `1 + 1.5`,
`[1.5, 2]`, and a float array index are compile errors that name
the explicit conversions: `to_float(n)` and `float_to_int(x)`
(truncate toward zero, saturating: NaN becomes 0, overflow
becomes the i64 bound). No silent precision loss, no silent
truncation. Inference follows the same rule: an unpinned numeric
function (`fn f(x) => x + x`) stays an integer function, so
`f(1.5)` is the mixing error; pin a float with a float literal
or a conversion.

Printing is deterministic shortest round-trip — `2.0`, `100.0`,
`0.0001`, `1e+16`, `inf`, `-inf`, `nan` — and
`float_to_string(x)` is byte-equal to `print(x)` without the
newline. See `examples/floats.grass`.

## Strings

Strings are byte strings with UTF-8 discipline where it matters.
`len(s)` counts bytes. There is no string indexing and no
ordering comparison; equality is exact bytes. The string
builtins are `concat`, `contains`, `starts_with`, `trim`
(ASCII whitespace), `substring` (byte indices, end exclusive,
clamped; a boundary inside a multi-byte character is a clean
exit, never a split sequence), `replace` (non-overlapping),
`split` / `join`, `path_join`, `to_string`, and `to_int`
(returning an ok/error JSON value, never truncation). Caps are
stated per builtin in the [builtin reference](reference/builtins.md);
the one to remember is that building a string by repeated
`concat` in a loop is O(n²) in total length, and Grass says so
rather than hiding it.

```grass
fn main() {
    parts := split("ana,budi,citra", ",")
    print(parts)
    print(join(parts, " + "))
    print(trim("  done  "))
    print(substring("grass", 0, 3))
}
```

## JSON is a value, not a string trick

```grass
fn main() {
    v := json_parse("{\"name\": \"zyel\", \"age\": 30}")
    print(json_as_string(json_get(v, "name")))  # zyel
    print(json_as_int(json_get(v, "age")) + 1)  # 31
    print(v)  # {"name":"zyel","age":30}
}
```

JSON is one dynamic type, created by `json_parse(string)`, by
the constructors, or by the host builtins (HTTP, file, stdin,
`to_int`), and consumed through keyword accessors:
`json_stringify`, `json_kind`, `json_get`, `json_at`,
`json_len`, `json_has`, `json_as_int` / `json_as_float` /
`json_as_string` / `json_as_bool`, and `json_is_null`.
`print(v)` prints the compact stringify form. Mixing a JSON
value with numbers, strings, arrays, or maps is a compile error
naming the fix; extraction is always explicit.

Numbers keep their kind: no fraction/exponent is a 64-bit
integer, a fraction or exponent is a distinct float kind, so
`2` and `2.0` are different values and `json_stringify`
round-trips each kind. The accessors are strict by kind —
converting silently would truncate or lose precision. An integer
beyond i64 and a float overflowing f64 are clean parse errors,
never a silent conversion. Parse errors carry the byte position;
nesting is limited to 128; duplicate object keys are last-wins
keeping the first position; `\u0000` is rejected because Grass
strings cannot hold NUL. Wrong-kind access, a missing key, and
an out-of-range index are clean runtime errors with exit 1,
never a crash.

Construction is functional, like `push`:

```grass
fn main() {
    o := json_set(json_obj(), "name", json_from_string("zyel"))
    o = json_set(o, "tags", json_push(json_arr(), json_null()))
    print(o)  # {"name":"zyel","tags":[null]}
    print(json_del(o, "name"))
    print(o)
}
```

`json_set` / `json_push` / `json_del` each return a shallow
copy, so the base and every alias of it are unchanged — reassign
the result to keep it. There is no in-place JSON mutation and no
array-element deletion: alias-visible writes would let a value
store itself and form exactly the cycle reference counting
cannot reclaim, while the copy makes that a DAG. Each copy is
O(children), so building by repeated `json_push`/`json_set` is
O(n²) in the final size, stated plainly. See
`examples/json.grass`.

## Errors are values

Failure from the outside world — HTTP, files, stdin, `to_int` —
comes back as `{"error": "msg"}`, and the program keeps running.
Four builtins work over that shape; no new syntax, no new type:

- `is_error(v)` — true exactly when `v` is an object whose
  `"error"` entry is a string.
- `error_message(v)` — the message, or `""` when `v` is not an
  error value.
- `with_context(v, ctx)` — a new `{"error": "ctx: msg"}` for an
  error value, `v` unchanged otherwise. Chaining nests
  outermost-first.
- `expect_ok(v, ctx)` — `v` unchanged when it is not an error
  value; on an error value it flushes stdout, prints exactly
  `grass: <ctx>: <msg>` to stderr, and exits 1. Propagation stays
  a value until the caller chooses this stop, in the open.

```grass
fn load() => with_context(read_file("config.json"), "loading config")

fn main() {
    cfg := expect_ok(load(), "monitor")
    print(json_as_string(json_get(cfg, "content")))
}
```

There are no exceptions, no result type, and no error codes.
Programmer errors that cannot be values — an out-of-bounds
index, a missing map key, a wrong-kind JSON access — are clean
runtime errors on stderr with exit 1. `assert(cond, msg)`
returns `true` when the condition holds and otherwise prints
`grass: assertion failed at <file>:<line>: <msg>` and exits 1;
it is the backbone of `grass test` (see [Tooling](tooling.md)).

## Modules

Imports sit at the top of a file, before the first `fn`. Local
`.grass` files merge into one flat namespace by default:

```grass
import "lib.grass"

fn main() {
    print(greet("grass"))
}
```

The entry file is the sole owner of `fn main`; a module defining
`main` is a clean error. Imports are transitive, diamonds merge
once by canonical path, cycles produce a clean diagnostic with
the chain, and duplicate exported functions across files name
both files. Bounds: depth 16, 64 files, 32 MiB per file,
64 MiB total. See `examples/modules/`.

Namespace form keeps a module's names out of the flat namespace:

```grass
import "math.grass" as math

fn main() {
    print(math.double(21))
}
```

`lib.fn(...)` is the only way in; the alias is not a value.
Inside a namespaced module, unqualified calls resolve to its own
functions. `as` is contextual — it stays an ordinary identifier
everywhere else.

Visibility: `pub fn` exports a function from its file. A file
with any `pub fn` exports only those; the rest are private —
callable inside the file, invisible to flat imports and alias
members, and never colliding with another file's functions. A
file with no `pub` at all is legacy and exports everything,
exactly as before, so existing modules need no changes. `pub`
is contextual like `as`, and `pub fn main` is rejected. See
`examples/modules-namespaced/`, where `math.grass` uses `pub`
and `text.grass` stays legacy.

Pinned packages come from a local-first registry: no network
fetch, exact versions, sha256-verified pins in `grass.lock`.
That workflow is in [Tooling](tooling.md#packages-local-first).

## What to read next

- [Automation guide](automation-guide.md) — the outside world:
  args, env, files, HTTPS, `exec`
- [Builtin reference](reference/builtins.md) — every builtin,
  its shape, and its bounds
- [Honest limits](limits.md) — inference edges, costs, and the
  things Grass will not do
