# Grammar reference

The grammar was frozen at v1.0.0 and has grown only by minor
additions since: maps (v2.1.0), JSON builtins (v2.2.0), HTTP
builtins (v2.3.0), usable-pack builtins and header forms
(v2.4.0), modules (v3.8.0), float literals and conversions
(v3.10.0), `exec` (v3.14.0), `clone`/`json_del` (v3.16.0),
namespace modules (v3.24.0), visibility (v3.27.0). Breaking
changes ship only as a new major version.

Comments start with `#`. Semicolons are optional after a
statement. Braces, not indentation — the lexer will not be made
indentation-sensitive; that was an explicit decision, not an
omission.

## Grammar

```text
program     := import* fn_def+
import      := "import" string ["as" ident]  # local .grass file, merged flat;
                                             # pinned package name[@version];
                                             # "as" namespaces it (alias.fn(...)),
                                             # "as" is contextual
fn_def      := ["pub"] "fn" "main" "(" ")" "{" statement+ "}"
             | ["pub"] "fn" ident "(" [ident ("," ident)*] ")"
               ("=>" expr | "{" statement* "}")
statement   := declaration | assignment | index_assignment
             | if_stmt | while_stmt | for_stmt | "break" | "continue"
             | "return" expr
             | print_stmt
declaration := ident ":=" expr | "let" ["mut"] ident "=" expr
assignment  := ident "=" expr
index_assignment := ident "[" expr "]" "=" expr   # a[0] = v, m["k"] = v
if_stmt     := "if" expr "{" statement* "}" ["else" ("if" ... | "{" statement* "}")]
while_stmt  := "while" expr "{" statement* "}"
for_stmt    := "for" ident "in" expr "{" statement* "}"
print_stmt  := "print" "(" expr ")" [";"]
expr        := if_expr | or_expr
or_expr     := and_expr ("||" and_expr)*
and_expr    := comparison ("&&" comparison)*
if_expr     := "if" expr "{" expr "}" "else" ("if" ... | "{" expr "}")
comparison  := additive (("==" | "!=" | "<" | "<=" | ">" | ">=") additive)?
additive    := multiplicative (("+" | "-") multiplicative)*
multiplicative := unary (("*" | "/" | "%") unary)*
unary       := "-" unary | postfix
postfix     := primary ("[" expr "]")*
primary     := integer | float | string | "true" | "false" | ident | call
             | ident "." ident "(" [expr ("," expr)*] ")"  # qualified module call
             | array_literal | map_literal | builtin_call
             | "(" expr ")"
array_literal := "[" [expr ("," expr)*] "]"
map_literal := "{" [expr ":" expr ("," expr ":" expr)*] "}"
call        := ident "(" [expr ("," expr)*] ")"
builtin_call := builtin_name "(" [expr ("," expr)*] ")"
```

Notes on the sketch:

- `pub` is contextual like `as`: `fn pub()` and a variable named
  `pub` still work, the keyword count stays 81, and `pub fn main`
  is rejected. A file with any `pub fn` exports only those; a
  file with none exports everything.
- `comparison` takes at most one operator: there are no chained
  comparisons.
- There is no unary `!`; write the comparison you mean.
- `print` is a statement, not an expression. There are no bare
  expression statements: a call for its effect is bound, as in
  `removed := del(m, "k")` or `done := exit_code(1)`, so a
  discarded value is always visible in the source.
- Builtin names are keywords and cannot be shadowed. The full
  list with shapes and bounds is the
  [builtin reference](builtins.md).

## Literals

- **Integers** are 64-bit. `i64::MIN` is writable. Overflow
  wraps; there is no big-integer type, and a JSON integer beyond
  i64 is a parse error, never a rounded value.
- **Floats** carry a fraction and/or an exponent (`1.5`, `1e3`,
  `1.5e-3`). `1.` and `.5` are clean errors naming the fix. A
  literal that overflows f64 (`1e999`) is rejected rather than
  rounded to infinity; underflow to a subnormal or zero is
  accepted.
- **Strings** are double-quoted. The escapes are `\"`, `\\`,
  `\n`, and `\t`; any other escape is an error. A raw NUL in a
  string literal is a diagnostic — Grass strings cannot hold NUL.
- **Arrays** are homogeneous; **maps** have string keys and one
  homogeneous value type. `[]` and `{}` take their type from
  context; an unpinned empty container is a compile error to
  print, because there is nothing honest to print.

## Names and scope

- Functions are untyped; types are inferred from bodies and call
  sites. A parameter nothing constrains stays polymorphic.
- Scope is function-wide. No ordinary shadowing, except the
  `for` variable; nested loops may reuse the same name.
- Definite assignment is checked: a variable declared in a
  branch or loop and used after it is a compile error.
- Duplicate functions and duplicate parameters are errors.
  Variables and functions use separate namespaces.
- Nesting is limited to 256 levels — expressions, blocks,
  `else if` chains, and flat operator/index chains counted
  together. Past it the compiler reports `nested too deep` with
  the limit instead of recursing until it aborts.

## Modules in grammar terms

Imports must precede the first `fn`. A local import names a
`.grass` file relative to the importing file (absolute local
paths are allowed); `://` is rejected with the fix named, because
there is no network import. A package import names a pinned
package (`import "math"` or `import "math@1.0.0"`), resolved
only through the nearest `grass.lock` pin and hash-verified
before merging. Bounds: import depth 16, 64 files, 32 MiB per
file, 64 MiB total; cycles are a clean diagnostic with the
canonical chain. Semantics are in the
[language guide](../language-guide.md#modules); the registry
workflow is in [Tooling](../tooling.md#packages-local-first).
