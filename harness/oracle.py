#!/usr/bin/env python3
"""Oracle interpreter for Grass — the semantic reference for the RC harness.

Written from README.md (grammar + stated semantics) and examples/*.grass.
Shares no code with compiler/ (borrow.rs / codegen.rs / types.rs).

Semantics defined here (the observable contract RC v2.0.0 must preserve):
  * Shared references: arrays and maps are heap objects; assignment,
    argument passing, container storage, index reads and returns all
    alias the same object. Writes through one alias are visible
    through every other alias (write-through). There is no move
    semantics and no use-after-move in the oracle: `b := a; print(a)`
    prints the array.
  * Maps (v2.1.0): string keys, one homogeneous value type (the
    compiler enforces it; the oracle just stores values). Literal
    {"a": 1}, empty {} filled by index-assign, m["a"] reads,
    m["a"] = v inserts or updates, len(m), has(m, "a"), del(m, "a")
    returning whether an entry was removed. Entries keep insertion
    order: update keeps position, delete-then-reinsert appends, a
    duplicate literal key updates in place. `for k in m` walks keys
    in insertion order, live by index like the compiled loop:
    inserting during iteration appends keys that will be visited,
    deleting the current key shifts later keys left and skips the
    next one. Missing-key read prints, to stdout,
        grass: key not found: "<key>" (stderr)
    and exits 1.
  * push(a, v) returns a NEW outer array (grown copy) whose elements
    are the same objects as a's elements plus v; `a` itself is
    unchanged in length.
  * Integers are signed 64-bit, wrapping on overflow (+, -, *, unary -).
    Division truncates toward zero; % takes the sign of the dividend
    (C semantics, as in the compiled programs).
  * Floats (v3.10, CP5) are IEEE f64: literals 1.5 / 1e3 (a
    non-finite literal is a compile error), + - * / % (fmod,
    sign of the dividend), comparisons and unary - are IEEE
    (x / 0.0 is inf/nan, NaN comparisons false except !=,
    -0.0 == 0.0). Integers and floats never mix implicitly;
    to_float(n) rounds to nearest, float_to_int(x) truncates
    toward zero and saturates (NaN -> 0, overflow -> i64
    bounds). Print is the deterministic shortest-round-trip
    form shared with the C runtimes (2.0, 100.0, 1e+16,
    0.0001, inf/-inf/nan).
  * Division / remainder by zero traps: the program exits nonzero
    with no extra output. The trap signal is arch-dependent:
    x86_64 gives 132 (128 + SIGILL) for / and 136 (128 + SIGFPE)
    for %; ARM64 gives 132 for both. The oracle emits the x86_64
    codes; harness/enumerate.py accepts either signal exit.
  * Index out of bounds prints, to stdout,
        grass: index <i> out of bounds (array length <n>)
    and exits 1. This applies to reads and index-assignments.
  * print: ints decimal, bools `true`/`false`, strings raw, arrays
    one level: [1, 2] / [true, false] / [a, b] (elements separated by
    ", "), maps one level: {"a": 1, "b": hi} (keys quoted, escaping
    quote/backslash/newline/tab; string values raw like array
    elements; {} when empty). Nested containers are not printable in
    Grass (compile error in the compiler); the oracle renders a
    nested element recursively so it never crashes on such a program,
    but harness programs must not rely on that rendering.
  * len works on arrays, maps, and strings. && / || short-circuit.
  * JSON values (v2.2): one dynamic type from json_parse, consumed
    by json_stringify/json_kind/json_get/json_at/json_len/json_has/
    json_as_int/json_as_float/json_as_string/json_as_bool/
    json_is_null, plus
    the v3.6 error-ergonomics builtins is_error/error_message/
    with_context/expect_ok over {"error": "msg"} values, plus
    v3.7 construction: json_obj/json_arr/json_null/
    json_from_string/json_from_int/json_from_float/
    json_from_bool and the
    functional json_set/json_push/json_del (each returns a
    shallow copy; aliases never see the change, no cycles;
    result
    depth capped at 128 edges, string leaf/key at 16 MiB; a
    non-finite json_from_float is a clean fatal). Numbers: no
    fraction/exponent is a 64-bit integer kind, a fraction or
    exponent a distinct float kind (2 and 2.0 differ; stringify
    preserves the kind); accessors are strict by kind with the
    fix named; integer overflow and float overflow are clean
    parse errors with byte position. Invalid UTF-8 in strings is
    likewise rejected, nesting limit 128, duplicate
    object keys last-wins keeping first position, print(json) is
    the compact stringify form. Wrong-kind/missing-key/out-of-range
    print a grass: json ... message to stdout and exit 1.
  * A step limit (default 5,000,000 statement/expression steps) stops
    runaway programs; exceeding it exits 124 with a note on stderr.

CLI:  python3 harness/oracle.py file.grass
stdout is the program's stdout; the exit code mirrors the program.
Parse/runtime type errors (programs the compiler would reject) exit 2
with the message on stderr — the harness treats those as oracle errors,
not as expected program behaviour.
"""
import math
import struct
import sys

sys.setrecursionlimit(100000)

I64_MIN = -(1 << 63)
MASK = (1 << 64) - 1


def wrap(n):
    n &= MASK
    return n - (1 << 64) if n >= (1 << 63) else n


class GrassError(Exception):
    """Parse error or oracle-side type error (compiler would reject)."""


class Trap(Exception):
    def __init__(self, code):
        self.code = code


class ReturnExc(Exception):
    def __init__(self, value):
        self.value = value


class BreakExc(Exception):
    pass


class ContinueExc(Exception):
    pass


# ---------------------------------------------------------------- lexer
KEYWORDS = {
    "fn", "let", "mut", "if", "else", "while", "for", "in",
    "break", "continue", "return", "print", "len", "push",
    "has", "del", "true", "false",
    "json_parse", "json_stringify", "json_kind", "json_get",
    "json_at", "json_len", "json_has", "json_as_int",
    "json_as_float", "json_as_string", "json_as_bool",
    "json_is_null",
    # Usable pack (v2.4): only the deterministic builtins are
    # oracle-modelled; args/env/file/http depend on the host
    # and stay out of the harness bound (stated in README).
    "concat", "contains", "starts_with", "trim", "to_int",
    "sleep_ms", "split", "join", "to_string",
    # v3.4 deterministic string/path builtins; file_exists /
    # mkdir / remove_file depend on the host and stay out.
    "substring", "replace", "path_join",
    # v3.5 deterministic format_ms; append_file / read_stdin
    # depend on the host and stay out.
    "format_ms",
    # v3.6 error ergonomics (CP1): deterministic over JSON
    # error values; expect_ok's fatal path is modelled too,
    # but corpus programs use its success path only (the
    # fatal path is covered by Rust tests).
    "is_error", "error_message", "with_context", "expect_ok",
    # v3.7 JSON construction (CP2): deterministic; json_set/
    # json_push are functional shallow copies.
    "json_obj", "json_arr", "json_null", "json_from_string",
    "json_from_int", "json_from_float", "json_from_bool",
    "json_set", "json_push",
    # v3.10 float conversions (CP5): deterministic fcvt.
    "to_float", "float_to_int",
    # v3.11 CP6: assert success path + float_to_string;
    # assert failure location is Rust-test covered.
    "assert", "float_to_string",
    # v3.16 clone/json_del: deterministic deep copy with
    # sharing preserved; functional object key deletion.
    "clone", "json_del",
}
SYS_BUILTINS = {
    "concat": 2, "contains": 2, "starts_with": 2, "trim": 1,
    "to_int": 1, "sleep_ms": 1, "split": 2, "join": 2,
    "to_string": 1, "substring": 3, "replace": 3,
    "path_join": 2, "format_ms": 1,
    "to_float": 1, "float_to_int": 1,
    "assert": 2, "float_to_string": 1,
}
JSON_BUILTINS = {
    "json_parse": 1, "json_stringify": 1, "json_kind": 1,
    "json_get": 2, "json_at": 2, "json_len": 1, "json_has": 2,
    "json_as_int": 1, "json_as_float": 1,
    "json_as_string": 1, "json_as_bool": 1,
    "json_is_null": 1,
    "is_error": 1, "error_message": 1,
    "with_context": 2, "expect_ok": 2,
    "json_obj": 0, "json_arr": 0, "json_null": 0,
    "json_from_string": 1, "json_from_int": 1,
    "json_from_float": 1, "json_from_bool": 1,
    "json_set": 3, "json_push": 2, "json_del": 2,
}
MULTI = (":=", "=>", "==", "!=", "<=", ">=", "&&", "||")
SINGLE = set("+-*/%<>=!(){}[],;:")
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"', "0": "\0"}


class Tok:
    __slots__ = ("kind", "val", "line")

    def __init__(self, kind, val, line):
        self.kind, self.val, self.line = kind, val, line

    def __repr__(self):
        return f"Tok({self.kind},{self.val!r})"


def lex(src):
    toks, i, line, n = [], 0, 1, len(src)
    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r":
            i += 1
        elif c == "#":
            while i < n and src[i] != "\n":
                i += 1
        elif c.isdigit():
            j = i
            while j < n and src[j].isdigit():
                j += 1
            is_float = False
            if j < n and src[j] == ".":
                if j + 1 < n and src[j + 1].isdigit():
                    is_float = True
                    j += 1
                    while j < n and src[j].isdigit():
                        j += 1
                else:
                    raise GrassError(
                        f"line {line}: a float literal needs a "
                        "digit after '.' (write '1.0', not '1.')")
            if j < n and src[j] in "eE":
                k = j + 1
                if k < n and src[k] in "+-":
                    k += 1
                if k < n and src[k].isdigit():
                    is_float = True
                    j = k
                    while j < n and src[j].isdigit():
                        j += 1
                elif k > j + 1:
                    raise GrassError(
                        f"line {line}: a float exponent needs a "
                        "digit after the sign")
            if is_float:
                value = float(src[i:j])
                if not math.isfinite(value):
                    raise GrassError(
                        f"line {line}: float literal "
                        f"{src[i:j]!r} is out of range")
                toks.append(Tok("float", value, line))
            else:
                toks.append(Tok("num", int(src[i:j]), line))
            i = j
        elif c == '"':
            j, out = i + 1, []
            while j < n and src[j] != '"':
                if src[j] == "\\" and j + 1 < n:
                    out.append(ESCAPES.get(src[j + 1], src[j + 1]))
                    j += 2
                elif src[j] == "\n":
                    raise GrassError(f"line {line}: unterminated string")
                else:
                    out.append(src[j])
                    j += 1
            if j >= n:
                raise GrassError(f"line {line}: unterminated string")
            toks.append(Tok("str", "".join(out), line))
            i = j + 1
        elif c.isalpha() or c == "_":
            j = i
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            word = src[i:j]
            toks.append(Tok(word if word in KEYWORDS else "ident", word, line))
            i = j
        elif src[i:i + 2] in MULTI:
            toks.append(Tok(src[i:i + 2], src[i:i + 2], line))
            i += 2
        elif c in SINGLE:
            toks.append(Tok(c, c, line))
            i += 1
        else:
            raise GrassError(f"line {line}: unexpected character {c!r}")
    toks.append(Tok("eof", None, line))
    return toks


# ---------------------------------------------------------------- parser
# AST nodes are tuples: (tag, ...)
class Parser:
    def __init__(self, toks):
        self.toks, self.pos = toks, 0

    def peek(self):
        return self.toks[self.pos]

    def next(self):
        t = self.toks[self.pos]
        self.pos += 1
        return t

    def expect(self, kind):
        t = self.next()
        if t.kind != kind:
            raise GrassError(f"line {t.line}: expected {kind!r}, got {t.kind!r}")
        return t

    def accept(self, kind):
        if self.peek().kind == kind:
            self.next()
            return True
        return False

    def parse_program(self):
        fns = {}
        while self.peek().kind != "eof":
            name, params, body = self.parse_fn()
            if name in fns:
                raise GrassError(f"duplicate function {name}")
            fns[name] = (params, body)
        if "main" not in fns:
            raise GrassError("no fn main")
        return fns

    def parse_fn(self):
        self.expect("fn")
        name = self.expect("ident").val
        self.expect("(")
        params = []
        if self.peek().kind != ")":
            params.append(self.expect("ident").val)
            while self.accept(","):
                params.append(self.expect("ident").val)
        self.expect(")")
        if self.accept("=>"):
            return name, params, ("expr", self.parse_expr())
        self.expect("{")
        body = self.parse_stmts()
        self.expect("}")
        return name, params, ("block", body)

    def parse_stmts(self):
        stmts = []
        while self.peek().kind not in ("}", "eof"):
            if self.accept(";"):
                continue
            stmts.append(self.parse_stmt())
            self.accept(";")
        return stmts

    def parse_block(self):
        self.expect("{")
        body = self.parse_stmts()
        self.expect("}")
        return body

    def parse_stmt(self):
        t = self.peek()
        if t.kind == "let":
            self.next()
            self.accept("mut")
            name = self.expect("ident").val
            self.expect("=")
            return ("decl", name, self.parse_expr())
        if t.kind == "if":
            return self.parse_if_stmt()
        if t.kind == "while":
            self.next()
            cond = self.parse_expr()
            return ("while", cond, self.parse_block())
        if t.kind == "for":
            self.next()
            var = self.expect("ident").val
            self.expect("in")
            arr = self.parse_expr()
            return ("for", var, arr, self.parse_block())
        if t.kind == "break":
            self.next()
            return ("break",)
        if t.kind == "continue":
            self.next()
            return ("continue",)
        if t.kind == "return":
            self.next()
            return ("return", self.parse_expr())
        if t.kind == "print":
            self.next()
            self.expect("(")
            e = self.parse_expr()
            self.expect(")")
            return ("print", e)
        if t.kind == "ident":
            # declaration / assignment / index-assignment / expr-statement
            save = self.pos
            name = self.next().val
            if self.accept(":="):
                return ("decl", name, self.parse_expr())
            if self.peek().kind == "=":
                self.next()
                return ("assign", name, self.parse_expr())
            if self.peek().kind == "[":
                # tentatively index-assignment: ident [expr] ([expr])* = expr
                indices = []
                ok = True
                while self.accept("["):
                    indices.append(self.parse_expr())
                    self.expect("]")
                if self.peek().kind == "=":
                    self.next()
                    return ("index_assign", name, indices, self.parse_expr())
                ok = False
                if not ok:
                    self.pos = save
            else:
                self.pos = save
        # expression statement (e.g. a call for its side effects)
        return ("expr_stmt", self.parse_expr())

    def parse_if_stmt(self):
        self.expect("if")
        cond = self.parse_expr()
        then = self.parse_block()
        els = []
        if self.accept("else"):
            if self.peek().kind == "if":
                els = [self.parse_if_stmt()]
            else:
                els = self.parse_block()
        return ("if", cond, then, els)

    # expressions, lowest to highest precedence (README grammar)
    def parse_expr(self):
        if self.peek().kind == "if":
            return self.parse_if_expr()
        return self.parse_or()

    def parse_if_expr(self):
        self.expect("if")
        cond = self.parse_expr()
        self.expect("{")
        then = self.parse_expr()
        self.expect("}")
        self.expect("else")
        if self.peek().kind == "if":
            els = self.parse_if_expr()
        else:
            self.expect("{")
            els = self.parse_expr()
            self.expect("}")
        return ("if_expr", cond, then, els)

    def parse_or(self):
        e = self.parse_and()
        while self.accept("||"):
            e = ("bin", "||", e, self.parse_and())
        return e

    def parse_and(self):
        e = self.parse_cmp()
        while self.accept("&&"):
            e = ("bin", "&&", e, self.parse_cmp())
        return e

    def parse_cmp(self):
        e = self.parse_add()
        if self.peek().kind in ("==", "!=", "<", "<=", ">", ">="):
            op = self.next().kind
            e = ("bin", op, e, self.parse_add())
        return e

    def parse_add(self):
        e = self.parse_mul()
        while self.peek().kind in ("+", "-"):
            op = self.next().kind
            e = ("bin", op, e, self.parse_mul())
        return e

    def parse_mul(self):
        e = self.parse_unary()
        while self.peek().kind in ("*", "/", "%"):
            op = self.next().kind
            e = ("bin", op, e, self.parse_unary())
        return e

    def parse_unary(self):
        if self.accept("-"):
            return ("un", "-", self.parse_unary())
        if self.accept("!"):
            return ("un", "!", self.parse_unary())
        return self.parse_postfix()

    def parse_postfix(self):
        e = self.parse_primary()
        while self.accept("["):
            idx = self.parse_expr()
            self.expect("]")
            e = ("index", e, idx)
        return e

    def parse_primary(self):
        t = self.next()
        if t.kind == "num":
            return ("num", wrap(t.val))
        if t.kind == "float":
            return ("float", t.val)
        if t.kind == "str":
            return ("str", t.val)
        if t.kind == "true":
            return ("bool", True)
        if t.kind == "false":
            return ("bool", False)
        if t.kind == "len":
            self.expect("(")
            e = self.parse_expr()
            self.expect(")")
            return ("len", e)
        if t.kind == "clone":
            self.expect("(")
            e = self.parse_expr()
            self.expect(")")
            return ("clone", e)
        if t.kind == "push":
            self.expect("(")
            a = self.parse_expr()
            self.expect(",")
            v = self.parse_expr()
            self.expect(")")
            return ("push", a, v)
        if t.kind in JSON_BUILTINS:
            self.expect("(")
            args = []
            for i in range(JSON_BUILTINS[t.kind]):
                if i:
                    self.expect(",")
                args.append(self.parse_expr())
            self.expect(")")
            return ("json", t.kind, args)
        if t.kind in SYS_BUILTINS:
            self.expect("(")
            args = [self.parse_expr()]
            for _ in range(1, SYS_BUILTINS[t.kind]):
                self.expect(",")
                args.append(self.parse_expr())
            self.expect(")")
            return ("sys", t.kind, args)
        if t.kind in ("has", "del"):
            self.expect("(")
            m = self.parse_expr()
            self.expect(",")
            k = self.parse_expr()
            self.expect(")")
            return (t.kind, m, k)
        if t.kind == "if":
            self.pos -= 1
            return self.parse_if_expr()
        if t.kind == "(":
            e = self.parse_expr()
            self.expect(")")
            return e
        if t.kind == "[":
            elems = []
            if self.peek().kind != "]":
                elems.append(self.parse_expr())
                while self.accept(","):
                    elems.append(self.parse_expr())
            self.expect("]")
            return ("array", elems)
        if t.kind == "{":
            entries = []
            if self.peek().kind != "}":
                while True:
                    k = self.parse_expr()
                    self.expect(":")
                    entries.append((k, self.parse_expr()))
                    if not self.accept(","):
                        break
            self.expect("}")
            return ("map", entries)
        if t.kind == "ident":
            if self.accept("("):
                args = []
                if self.peek().kind != ")":
                    args.append(self.parse_expr())
                    while self.accept(","):
                        args.append(self.parse_expr())
                self.expect(")")
                return ("call", t.val, args)
            return ("var", t.val)
        raise GrassError(f"line {t.line}: unexpected {t.kind!r} in expression")


# ---------------------------------------------------------------- runtime
class Env:
    """Lexical scope chain. Values are Python int/bool/str/list/dict;
    lists and dicts are shared by reference, which is exactly Grass
    aliasing. Dict insertion order is Grass map entry order."""

    def __init__(self, parent=None):
        self.vars = {}
        self.parent = parent

    def declare(self, name, value):
        self.vars[name] = value

    def lookup(self, name):
        e = self
        while e is not None:
            if name in e.vars:
                return e.vars[name]
            e = e.parent
        raise GrassError(f"undeclared variable {name}")

    def assign(self, name, value):
        e = self
        while e is not None:
            if name in e.vars:
                e.vars[name] = value
                return
            e = e.parent
        raise GrassError(f"assignment to undeclared variable {name}")


def is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def is_float(v):
    return isinstance(v, float)


def format_float(x):
    # The deterministic print/stringify form (CP5), the same
    # algorithm as float_runtime.c / json_runtime.c: shortest
    # %.*g precision (1..17) parsing back to identical bits,
    # ordinary magnitudes in fixed notation, integer-valued
    # floats with a fraction, inf/-inf/nan spelled out.
    if math.isnan(x):
        return "nan"
    if math.isinf(x):
        return "-inf" if x < 0 else "inf"
    if x == 0.0:
        return "-0.0" if math.copysign(1.0, x) < 0 else "0.0"
    bits = struct.pack("<d", x)
    text = format(x, ".17g")
    for p in range(1, 18):
        text = format(x, f".{p}g")
        if struct.pack("<d", float(text)) == bits:
            break
    if "e" not in text:
        return text if "." in text else text + ".0"
    mantissa, _, exp_text = text.partition("e")
    exponent = int(exp_text)
    if exponent < -4 or exponent >= 16:
        return text
    negative = mantissa.startswith("-")
    digits = mantissa.lstrip("-").replace(".", "")
    point = exponent + 1
    if point <= 0:
        body = "0." + "0" * (-point) + digits
    elif point >= len(digits):
        body = digits + "0" * (point - len(digits)) + ".0"
    else:
        body = digits[:point] + "." + digits[point:]
    return ("-" if negative else "") + body


def escape_key(k):
    out = []
    for c in k:
        if c == '"':
            out.append('\\"')
        elif c == "\\":
            out.append("\\\\")
        elif c == "\n":
            out.append("\\n")
        elif c == "\t":
            out.append("\\t")
        else:
            out.append(c)
    return '"' + "".join(out) + '"'


class JsonVal:
    """A dynamic JSON value (v2.2), distinct from Grass arrays/maps.
    data is None/bool/int/float/str/list[JsonVal]/
    dict[str, JsonVal] (insertion-ordered)."""
    __slots__ = ("data",)

    def __init__(self, data):
        self.data = data


def json_kind_name(data):
    if data is None:
        return "null"
    if isinstance(data, bool):
        return "bool"
    if isinstance(data, float):
        return "float"
    if isinstance(data, int):
        return "int"
    if isinstance(data, str):
        return "string"
    if isinstance(data, list):
        return "array"
    return "object"


def json_escape_str(text):
    out = ['"']
    for c in text:
        if c == '"':
            out.append('\\"')
        elif c == "\\":
            out.append("\\\\")
        elif c == "\b":
            out.append("\\b")
        elif c == "\f":
            out.append("\\f")
        elif c == "\n":
            out.append("\\n")
        elif c == "\r":
            out.append("\\r")
        elif c == "\t":
            out.append("\\t")
        elif ord(c) < 0x20:
            out.append("\\u%04x" % ord(c))
        else:
            out.append(c)
    out.append('"')
    return "".join(out)


def json_stringify(data):
    if data is None:
        return "null"
    if isinstance(data, bool):
        return "true" if data else "false"
    if isinstance(data, float):
        return format_float(data)
    if isinstance(data, int):
        return str(data)
    if isinstance(data, str):
        return json_escape_str(data)
    if isinstance(data, list):
        return "[" + ",".join(json_stringify(e.data) for e in data) + "]"
    return "{" + ",".join(
        json_escape_str(k) + ":" + json_stringify(v.data)
        for k, v in data.items()) + "}"


def json_depth(data):
    # Edges to the deepest leaf (leaf/empty branch = 0),
    # the v3.7 construction cap measure; json_parse's 128
    # nesting limit is the same bound.
    if isinstance(data, list):
        if not data:
            return 0
        return 1 + max(json_depth(e.data) for e in data)
    if isinstance(data, dict):
        if not data:
            return 0
        return 1 + max(json_depth(v.data) for v in data.values())
    return 0


class JsonParseError(Exception):
    def __init__(self, pos, msg):
        self.pos, self.msg = pos, msg


class JsonParser:
    """Mirror of the C runtime parser: same grammar, limits and
    error messages/positions (byte offsets; harness inputs are
    ASCII at error points)."""

    def __init__(self, text):
        self.s = text
        self.pos = 0

    def fail(self, msg, pos=None):
        raise JsonParseError(self.pos if pos is None else pos, msg)

    def ws(self):
        while self.pos < len(self.s) and self.s[self.pos] in " \t\n\r":
            self.pos += 1

    def parse(self):
        value = self.value(0)
        self.ws()
        if self.pos != len(self.s):
            self.fail("trailing characters after the JSON value")
        return JsonVal(value)

    def value(self, depth):
        if depth > 128:
            self.fail("nesting too deep (limit 128)")
        self.ws()
        if self.pos >= len(self.s):
            self.fail("unexpected end of input")
        c = self.s[self.pos]
        if c == "{":
            return self.obj(depth)
        if c == "[":
            return self.arr(depth)
        if c == '"':
            return self.string()
        if c == "t" and self.s.startswith("true", self.pos):
            self.pos += 4
            return True
        if c == "f" and self.s.startswith("false", self.pos):
            self.pos += 5
            return False
        if c == "n" and self.s.startswith("null", self.pos):
            self.pos += 4
            return None
        if c == "-" or c.isdigit():
            return self.number()
        self.fail("unexpected character")

    def arr(self, depth):
        self.pos += 1
        items = []
        self.ws()
        if self.pos < len(self.s) and self.s[self.pos] == "]":
            self.pos += 1
            return items
        while True:
            items.append(JsonVal(self.value(depth + 1)))
            self.ws()
            if self.pos >= len(self.s):
                self.fail("unexpected end of input")
            if self.s[self.pos] == ",":
                self.pos += 1
                continue
            if self.s[self.pos] == "]":
                self.pos += 1
                return items
            self.fail("expected ',' or ']' in array")

    def obj(self, depth):
        self.pos += 1
        entries = {}
        self.ws()
        if self.pos < len(self.s) and self.s[self.pos] == "}":
            self.pos += 1
            return entries
        while True:
            self.ws()
            if self.pos >= len(self.s) or self.s[self.pos] != '"':
                self.fail("expected a string key in object")
            key = self.string()
            self.ws()
            if self.pos >= len(self.s) or self.s[self.pos] != ":":
                self.fail("expected ':' after object key")
            self.pos += 1
            entries[key] = JsonVal(self.value(depth + 1))
            self.ws()
            if self.pos >= len(self.s):
                self.fail("unexpected end of input")
            if self.s[self.pos] == ",":
                self.pos += 1
                continue
            if self.s[self.pos] == "}":
                self.pos += 1
                return entries
            self.fail("expected ',' or '}' in object")

    def string(self):
        self.pos += 1
        out = []
        while True:
            if self.pos >= len(self.s):
                self.fail("unterminated string")
            c = self.s[self.pos]
            self.pos += 1
            if c == '"':
                return "".join(out)
            if ord(c) < 0x20:
                self.pos -= 1
                self.fail("control character in string")
            if 0xD800 <= ord(c) <= 0xDFFF:
                # A lone surrogate char is not valid UTF-8 text;
                # mirror the C runtime's rejection (F3). Other
                # invalid UTF-8 cannot occur in a Python str.
                self.fail("invalid UTF-8 in string", self.pos - 1)
            if c != "\\":
                out.append(c)
                continue
            if self.pos >= len(self.s):
                self.fail("unterminated string")
            e = self.s[self.pos]
            self.pos += 1
            simple = {'"': '"', "\\": "\\", "/": "/", "b": "\b",
                      "f": "\f", "n": "\n", "r": "\r", "t": "\t"}
            if e in simple:
                out.append(simple[e])
            elif e == "u":
                cp = self.hex4()
                if 0xD800 <= cp <= 0xDBFF:
                    if self.s[self.pos:self.pos + 2] != "\\u":
                        self.fail("invalid unicode escape")
                    self.pos += 2
                    lo = self.hex4()
                    if not 0xDC00 <= lo <= 0xDFFF:
                        self.fail("invalid unicode escape")
                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00)
                elif 0xDC00 <= cp <= 0xDFFF:
                    self.fail("invalid unicode escape")
                if cp == 0:
                    self.fail("string contains a NUL character "
                              "(Grass strings cannot hold NUL)")
                out.append(chr(cp))
            else:
                self.pos -= 1
                self.fail("invalid escape in string")

    def hex4(self):
        text = self.s[self.pos:self.pos + 4]
        if len(text) < 4 or any(c not in
                                "0123456789abcdefABCDEF" for c in text):
            self.fail("invalid unicode escape")
        self.pos += 4
        return int(text, 16)

    def number(self):
        start = self.pos
        negative = False
        if self.s[self.pos] == "-":
            negative = True
            self.pos += 1
            if self.pos >= len(self.s):
                self.fail("invalid number")
        limit = (1 << 63) if negative else (1 << 63) - 1
        value = 0
        overflow = False
        if self.pos < len(self.s) and self.s[self.pos] == "0":
            self.pos += 1
            if self.pos < len(self.s) and self.s[self.pos].isdigit():
                self.fail("invalid number")
        elif self.pos < len(self.s) and self.s[self.pos] in "123456789":
            while self.pos < len(self.s) and self.s[self.pos].isdigit():
                digit = int(self.s[self.pos])
                if not overflow:
                    if value > (limit - digit) // 10:
                        overflow = True
                    else:
                        value = value * 10 + digit
                self.pos += 1
        else:
            self.fail("invalid number")
        # Fraction and/or exponent: a distinct float kind
        # (CP5), strict JSON grammar like the C runtime.
        is_float = False
        if self.pos < len(self.s) and self.s[self.pos] == ".":
            is_float = True
            self.pos += 1
            if self.pos >= len(self.s) or \
                    not self.s[self.pos].isdigit():
                self.fail("invalid number")
            while self.pos < len(self.s) and \
                    self.s[self.pos].isdigit():
                self.pos += 1
        if self.pos < len(self.s) and self.s[self.pos] in "eE":
            is_float = True
            self.pos += 1
            if self.pos < len(self.s) and \
                    self.s[self.pos] in "+-":
                self.pos += 1
            if self.pos >= len(self.s) or \
                    not self.s[self.pos].isdigit():
                self.fail("invalid number")
            while self.pos < len(self.s) and \
                    self.s[self.pos].isdigit():
                self.pos += 1
        if is_float:
            x = float(self.s[start:self.pos])
            if math.isinf(x):
                self.fail("float out of range "
                          "(Grass floats are finite 64-bit f64, "
                          "up to about 1.7976931348623157e308)",
                          start)
            return x
        if overflow:
            self.fail("integer out of range "
                      "(Grass integers are 64-bit; write a "
                      "fraction or exponent for a float)", start)
        return -value if negative else value


def render(v):
    if isinstance(v, JsonVal):
        return json_stringify(v.data)
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, float):
        return format_float(v)
    if isinstance(v, int):
        return str(v)
    if isinstance(v, str):
        return v
    if isinstance(v, list):
        return "[" + ", ".join(render(e) for e in v) + "]"
    if isinstance(v, dict):
        return "{" + ", ".join(
            f"{escape_key(k)}: {render(val)}" for k, val in v.items()
        ) + "}"
    raise GrassError(f"cannot print {v!r}")


class Oracle:
    def __init__(self, fns, step_limit=5_000_000, out=None, err=None):
        self.fns = fns
        self.steps = 0
        self.step_limit = step_limit
        self.out = out if out is not None else sys.stdout.write
        # Fatal runtime messages go to stderr (v3.3.1).
        self.err = err if err is not None else sys.stderr.write

    def step(self):
        self.steps += 1
        if self.steps & 1023 == 0 and self.steps > self.step_limit:
            raise Trap(124)

    def call(self, name, args):
        if name not in self.fns:
            raise GrassError(f"call to undefined function {name}")
        params, (kind, body) = self.fns[name]
        if len(args) != len(params):
            raise GrassError(f"{name} takes {len(params)} args, got {len(args)}")
        env = Env()
        for p, a in zip(params, args):
            env.declare(p, a)
        if kind == "expr":
            return self.eval(body, env)
        try:
            self.exec_stmts(body, env)
        except ReturnExc as r:
            return r.value
        return 0

    def exec_stmts(self, stmts, env):
        for s in stmts:
            self.exec_stmt(s, env)

    def exec_block(self, stmts, env):
        self.exec_stmts(stmts, Env(env))

    def exec_stmt(self, s, env):
        self.step()
        tag = s[0]
        if tag == "decl":
            env.declare(s[1], self.eval(s[2], env))
        elif tag == "assign":
            env.assign(s[1], self.eval(s[2], env))
        elif tag == "index_assign":
            _, name, indices, rhs = s
            target = env.lookup(name)
            for idx_expr in indices[:-1]:
                target = self.index(target, self.eval(idx_expr, env))
            idx = self.eval(indices[-1], env)
            value = self.eval(rhs, env)
            if isinstance(target, dict):
                if not isinstance(idx, str):
                    raise GrassError("map key is not a string")
                target[idx] = value  # insert appends, update keeps place
            else:
                self.check_index(target, idx)
                target[idx] = value
        elif tag == "if":
            if self.truthy(self.eval(s[1], env)):
                self.exec_block(s[2], env)
            else:
                self.exec_block(s[3], env)
        elif tag == "while":
            loop_env = Env(env)  # reused; cleared per iteration (no closures)
            while self.truthy(self.eval(s[1], env)):
                self.step()
                loop_env.vars.clear()
                try:
                    self.exec_stmts(s[2], loop_env)
                except ContinueExc:
                    continue
                except BreakExc:
                    break
        elif tag == "for":
            arr = self.eval(s[2], env)
            loop_env = Env(env)
            if isinstance(arr, dict):
                # Live index walk over keys, like the compiled loop:
                # length and key list are re-read every iteration, so
                # inserts during iteration are visited and deleting
                # the current key skips the next one.
                i = 0
                while i < len(arr):
                    self.step()
                    key = list(arr.keys())[i]
                    loop_env.vars.clear()
                    loop_env.declare(s[1], key)
                    try:
                        self.exec_stmts(s[3], loop_env)
                    except ContinueExc:
                        pass
                    except BreakExc:
                        break
                    i += 1
            elif isinstance(arr, list):
                # Iterate over a snapshot of the element references: the
                # elements themselves are shared (write-through works),
                # but push-rebinding the container does not extend the loop.
                for elem in list(arr):
                    self.step()
                    loop_env.vars.clear()
                    loop_env.declare(s[1], elem)
                    try:
                        self.exec_stmts(s[3], loop_env)
                    except ContinueExc:
                        continue
                    except BreakExc:
                        break
            else:
                raise GrassError("for over non-array/map")
        elif tag == "break":
            raise BreakExc()
        elif tag == "continue":
            raise ContinueExc()
        elif tag == "return":
            raise ReturnExc(self.eval(s[1], env))
        elif tag == "print":
            self.out(render(self.eval(s[1], env)) + "\n")
        elif tag == "expr_stmt":
            self.eval(s[1], env)
        else:
            raise GrassError(f"unknown statement {tag}")

    def truthy(self, v):
        if not isinstance(v, bool):
            raise GrassError(f"condition is not a bool: {v!r}")
        return v

    def check_index(self, arr, idx):
        if not isinstance(arr, list):
            raise GrassError("indexing a non-array")
        if not is_int(idx):
            raise GrassError("index is not an int")
        if idx < 0 or idx >= len(arr):
            self.err(f"grass: index {idx} out of bounds (array length {len(arr)})\n")
            raise Trap(1)

    def index(self, arr, idx):
        if isinstance(arr, dict):
            if not isinstance(idx, str):
                raise GrassError("map key is not a string")
            if idx not in arr:
                self.err(f'grass: key not found: "{idx}"\n')
                raise Trap(1)
            return arr[idx]
        self.check_index(arr, idx)
        return arr[idx]

    def eval(self, e, env):
        self.step()
        tag = e[0]
        if tag in ("num", "float", "str", "bool"):
            return e[1]
        if tag == "var":
            return env.lookup(e[1])
        if tag == "array":
            return [self.eval(x, env) for x in e[1]]
        if tag == "map":
            m = {}
            for k_expr, v_expr in e[1]:
                k = self.eval(k_expr, env)
                if not isinstance(k, str):
                    raise GrassError("map key is not a string")
                # Duplicate key updates in place, keeping position.
                m[k] = self.eval(v_expr, env)
            return m
        if tag == "index":
            return self.index(self.eval(e[1], env), self.eval(e[2], env))
        if tag == "len":
            v = self.eval(e[1], env)
            if isinstance(v, (list, dict, str)):
                return len(v)
            raise GrassError("len of non-array/map/string")
        if tag in ("has", "del"):
            m = self.eval(e[1], env)
            k = self.eval(e[2], env)
            if not isinstance(m, dict):
                raise GrassError(f"{tag} on non-map")
            if not isinstance(k, str):
                raise GrassError("map key is not a string")
            if tag == "has":
                return k in m
            if k in m:
                del m[k]
                return True
            return False
        if tag == "clone":
            return self.clone_value(self.eval(e[1], env), {})
        if tag == "push":
            arr = self.eval(e[1], env)
            val = self.eval(e[2], env)
            if not isinstance(arr, list):
                raise GrassError("push onto non-array")
            return arr + [val]  # grown copy; elements shared
        if tag == "json":
            return self.eval_json(e[1], [self.eval(a, env) for a in e[2]])
        if tag == "sys":
            return self.eval_sys(e[1], [self.eval(a, env) for a in e[2]])
        if tag == "call":
            return self.call(e[1], [self.eval(a, env) for a in e[2]])
        if tag == "if_expr":
            return self.eval(e[2] if self.truthy(self.eval(e[1], env)) else e[3], env)
        if tag == "un":
            v = self.eval(e[2], env)
            if e[1] == "-":
                if is_float(v):
                    return -v
                if not is_int(v):
                    raise GrassError("unary - on non-number")
                return wrap(-v)
            if not isinstance(v, bool):
                raise GrassError("unary ! on non-bool")
            return not v
        if tag == "bin":
            return self.eval_bin(e[1], e[2], e[3], env)
        raise GrassError(f"unknown expression {tag}")

    def json_error(self, msg):
        self.err(msg + "\n")
        raise Trap(1)

    def eval_sys(self, op, args):
        # Deterministic usable-pack builtins (v2.4), mirroring
        # sys_runtime.c: byte-wise string ops, ASCII trim,
        # to_int as a JSON {"ok": true, "value": n} /
        # {"error": ...} value, sleep_ms clamped (not slept:
        # corpus shapes use 0/negative, and the oracle must
        # stay fast; the clamp return is what is modelled).
        if op == "assert":
            if not isinstance(args[0], bool) or not isinstance(args[1], str):
                raise GrassError("assert of non-bool/string")
            if not args[0]:
                self.err(f"grass: assertion failed: {args[1]}\n")
                raise Trap(1)
            return True
        if op == "float_to_string":
            if not is_float(args[0]):
                raise GrassError("float_to_string of non-float")
            return format_float(args[0])
        if op == "to_float":
            if not is_int(args[0]):
                raise GrassError("to_float of non-int")
            return float(args[0])
        if op == "float_to_int":
            if not is_float(args[0]):
                raise GrassError("float_to_int of non-float")
            x = args[0]
            if math.isnan(x):
                return 0
            if x >= 9223372036854775808.0:
                return (1 << 63) - 1
            if x < -9223372036854775808.0:
                return I64_MIN
            return int(x)  # truncates toward zero
        if op == "format_ms":
            # ISO-8601 UTC, proleptic Gregorian, year
            # 0000..=9999; outside is the runtime's fatal.
            if not is_int(args[0]):
                raise GrassError("format_ms of non-int")
            ms = args[0]
            days, rem = divmod(ms, 86400000)
            z = days + 719468
            era = z // 146097  # Python // floors
            doe = z - era * 146097
            yoe = (doe - doe // 1460 + doe // 36524
                   - doe // 146096) // 365
            year = yoe + era * 400
            doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
            mp = (5 * doy + 2) // 153
            day = doy - (153 * mp + 2) // 5 + 1
            month = mp + (3 if mp < 10 else -9)
            if month <= 2:
                year += 1
            if year < 0 or year > 9999:
                self.err("grass: format_ms out of range "
                         "(year 0000-9999)\n")
                raise Trap(1)
            return (f"{year:04d}-{month:02d}-{day:02d}T"
                    f"{rem // 3600000:02d}:"
                    f"{(rem // 60000) % 60:02d}:"
                    f"{(rem // 1000) % 60:02d}."
                    f"{rem % 1000:03d}Z")
        if op == "sleep_ms":
            if not is_int(args[0]):
                raise GrassError("sleep_ms of non-int")
            return max(0, min(60000, args[0]))
        if op == "to_string":
            if not is_int(args[0]):
                raise GrassError("to_string of non-int")
            return str(args[0])
        if op == "join":
            if not isinstance(args[0], list) or not isinstance(args[1], str):
                raise GrassError("join of non-array/string")
            result = args[1].join(args[0])
            if len(result.encode("utf-8")) > 16 * 1024 * 1024:
                self.err("grass: join result too large (limit 16 MiB)\n")
                raise Trap(1)
            return result
        if op == "substring":
            # Byte indices, end exclusive, clamped; a boundary
            # inside a UTF-8 character is the runtime's fatal.
            if not isinstance(args[0], str) or not is_int(args[1]) \
                    or not is_int(args[2]):
                raise GrassError("substring of non-string/int")
            data = args[0].encode("utf-8")
            lo = max(0, min(len(data), args[1]))
            hi = max(0, min(len(data), args[2]))
            if lo >= hi:
                return ""
            if hi - lo > 16 * 1024 * 1024:
                self.err("grass: substring result too large (limit 16 MiB)\n")
                raise Trap(1)
            try:
                return data[lo:hi].decode("utf-8")
            except UnicodeDecodeError:
                self.err("grass: substring would split a UTF-8 character\n")
                raise Trap(1)
        for a in args:
            if not isinstance(a, str):
                raise GrassError(f"{op} of non-string")
        if op == "split":
            if args[1] == "":
                self.err("grass: split separator must not be empty\n")
                raise Trap(1)
            pieces = args[0].split(args[1])
            if any(len(x.encode("utf-8")) > 16 * 1024 * 1024
                   for x in pieces):
                self.err("grass: split result too large (limit 16 MiB)\n")
                raise Trap(1)
            return pieces
        if op == "replace":
            if args[1] == "":
                self.err("grass: replace search string must not be empty\n")
                raise Trap(1)
            result = args[0].replace(args[1], args[2])
            if len(result.encode("utf-8")) > 16 * 1024 * 1024:
                self.err("grass: replace result too large (limit 16 MiB)\n")
                raise Trap(1)
            return result
        if op == "path_join":
            a, b = args
            if b.startswith("/") or a == "":
                result = b
            elif b == "":
                result = a
            else:
                result = a.rstrip("/") + "/" + b
            if len(result.encode("utf-8")) > 16 * 1024 * 1024:
                self.err("grass: path_join result too large (limit 16 MiB)\n")
                raise Trap(1)
            return result
        if op == "concat":
            result = args[0] + args[1]
            if len(result.encode("utf-8")) > 16 * 1024 * 1024:
                self.err("grass: concat result too large (limit 16 MiB)\n")
                raise Trap(1)
            return result
        if op == "contains":
            return args[1] in args[0]
        if op == "starts_with":
            return args[0].startswith(args[1])
        if op == "trim":
            result = args[0].strip(" \t\n\r\v\f")
            if len(result.encode("utf-8")) > 16 * 1024 * 1024:
                self.err("grass: trim result too large (limit 16 MiB)\n")
                raise Trap(1)
            return result
        if op == "to_int":
            text = args[0].strip(" \t\n\r")
            body = text[1:] if text[:1] in "+-" else text
            if not body or not body.isdigit():
                return JsonVal({"error": JsonVal("to_int failed: not an integer")})
            value = int(text)
            if value < I64_MIN or value > -I64_MIN - 1:
                return JsonVal({"error": JsonVal("to_int failed: out of range")})
            return JsonVal({"ok": JsonVal(True), "value": JsonVal(value)})
        raise GrassError(f"unknown sys builtin {op}")

    def clone_value(self, v, memo):
        # Deep copy with sharing preserved (v3.16): the memo
        # maps each original container to its one copy, so a
        # shared child stays shared and a DAG clones in time
        # linear in distinct containers. Scalars/strings pass
        # through (the polymorphic clone(x) case).
        if isinstance(v, JsonVal):
            if id(v) in memo:
                return memo[id(v)]
            data = v.data
            if isinstance(data, list):
                copy = JsonVal([])
                memo[id(v)] = copy
                copy.data = [self.clone_value(x, memo) for x in data]
                return copy
            if isinstance(data, dict):
                copy = JsonVal({})
                memo[id(v)] = copy
                copy.data = {
                    k: self.clone_value(x, memo)
                    for k, x in data.items()
                }
                return copy
            copy = JsonVal(data)
            memo[id(v)] = copy
            return copy
        if isinstance(v, list):
            if id(v) in memo:
                return memo[id(v)]
            copy = []
            memo[id(v)] = copy
            copy.extend(self.clone_value(x, memo) for x in v)
            return copy
        if isinstance(v, dict):
            if id(v) in memo:
                return memo[id(v)]
            copy = {}
            memo[id(v)] = copy
            for k, x in v.items():
                copy[k] = self.clone_value(x, memo)
            return copy
        return v

    def eval_json(self, op, args):
        if op == "json_parse":
            if not isinstance(args[0], str):
                raise GrassError("json_parse of non-string")
            try:
                return JsonParser(args[0]).parse()
            except JsonParseError as e:
                self.json_error(
                    f"grass: json parse error at byte {e.pos}: {e.msg}")
        if op == "json_obj":
            return JsonVal({})
        if op == "json_arr":
            return JsonVal([])
        if op == "json_null":
            return JsonVal(None)
        if op == "json_from_string":
            if not isinstance(args[0], str):
                raise GrassError("json_from_string of non-string")
            if len(args[0].encode("utf-8")) > 16 * 1024 * 1024:
                self.json_error(
                    "grass: json_from_string result too large "
                    "(limit 16 MiB)")
            return JsonVal(args[0])
        if op == "json_from_int":
            if not is_int(args[0]):
                raise GrassError("json_from_int of non-int")
            return JsonVal(args[0])
        if op == "json_from_float":
            if not is_float(args[0]):
                raise GrassError("json_from_float of non-float")
            if not math.isfinite(args[0]):
                self.json_error(
                    "grass: json_from_float needs a finite float "
                    "(JSON has no inf/nan; check the value before "
                    "constructing)")
            return JsonVal(args[0])
        if op == "json_from_bool":
            if not isinstance(args[0], bool):
                raise GrassError("json_from_bool of non-bool")
            return JsonVal(args[0])
        if op in ("json_set", "json_push"):
            # Functional shallow copy (v3.7): the base and
            # its aliases are unchanged; children are shared
            # but no operation mutates them, so sharing is
            # unobservable and cycles cannot form.
            base, value = args[0], args[-1]
            if not isinstance(base, JsonVal) \
                    or not isinstance(value, JsonVal):
                raise GrassError(f"{op} on non-JSON value")
            kind = json_kind_name(base.data)
            if op == "json_push":
                if not isinstance(base.data, list):
                    self.json_error(
                        f"grass: json_push needs an array "
                        f"(found {kind})")
                result = list(base.data) + [value]
            else:
                if not isinstance(base.data, dict):
                    self.json_error(
                        f"grass: json_set needs an object "
                        f"(found {kind})")
                if not isinstance(args[1], str):
                    raise GrassError("json_set key is not a string")
                if len(args[1].encode("utf-8")) > 16 * 1024 * 1024:
                    self.json_error(
                        "grass: json_set key too large "
                        "(limit 16 MiB)")
                result = dict(base.data)
                result[args[1]] = value
            if json_depth(result) > 128:
                self.json_error(
                    f"grass: {op} result too deep (limit 128)")
            return JsonVal(result)
        if op == "json_del":
            # Functional shallow copy without the entry
            # (v3.16); a missing key is still a copy.
            base = args[0]
            if not isinstance(base, JsonVal):
                raise GrassError("json_del on non-JSON value")
            if not isinstance(base.data, dict):
                self.json_error(
                    "grass: json_del needs an object "
                    f"(found {json_kind_name(base.data)})")
            if not isinstance(args[1], str):
                raise GrassError("json_del key is not a string")
            if len(args[1].encode("utf-8")) > 16 * 1024 * 1024:
                self.json_error(
                    "grass: json_del key too large "
                    "(limit 16 MiB)")
            result = dict(base.data)
            result.pop(args[1], None)
            return JsonVal(result)
        v = args[0]
        if not isinstance(v, JsonVal):
            raise GrassError(f"{op} on non-JSON value")
        data = v.data
        kind = json_kind_name(data)
        if op in ("is_error", "error_message",
                  "with_context", "expect_ok"):
            # CP1: an error value is an object whose "error"
            # entry is a string; anything else passes through
            # with_context/expect_ok unchanged (same object).
            message = None
            if isinstance(data, dict) and "error" in data \
                    and isinstance(data["error"].data, str):
                message = data["error"].data
            if op == "is_error":
                return message is not None
            if op == "error_message":
                return message if message is not None else ""
            if not isinstance(args[1], str):
                raise GrassError(f"{op} context is not a string")
            ctx = args[1]
            if op == "with_context":
                if message is None or ctx == "":
                    return v
                joined = f"{ctx}: {message}"
                if len(joined.encode("utf-8")) > 16 * 1024 * 1024:
                    self.json_error(
                        "grass: with_context result too large "
                        "(limit 16 MiB)")
                return JsonVal({"error": JsonVal(joined)})
            # expect_ok
            if message is None:
                return v
            if ctx:
                self.json_error(f"grass: {ctx}: {message}")
            self.json_error(f"grass: {message}")
        if op == "json_stringify":
            return json_stringify(data)
        if op == "json_kind":
            return kind
        if op == "json_is_null":
            return data is None
        if op == "json_len":
            if not isinstance(data, (list, dict)):
                self.json_error(
                    f"grass: json_len needs an array or object "
                    f"(found {kind})")
            return len(data)
        if op == "json_get":
            if not isinstance(data, dict):
                self.json_error(
                    f"grass: json_get needs an object (found {kind})")
            if args[1] not in data:
                self.json_error(
                    f'grass: json key not found: "{args[1]}"')
            return data[args[1]]
        if op == "json_has":
            if not isinstance(data, dict):
                self.json_error(
                    f"grass: json_has needs an object (found {kind})")
            return args[1] in data
        if op == "json_at":
            if not isinstance(data, list):
                self.json_error(
                    f"grass: json_at needs an array (found {kind})")
            if args[1] < 0 or args[1] >= len(data):
                self.json_error(
                    f"grass: json index {args[1]} out of bounds "
                    f"(array length {len(data)})")
            return data[args[1]]
        if op == "json_as_int":
            if is_float(data):
                self.json_error(
                    "grass: json_as_int needs an int (found float; "
                    "use json_as_float(v), then float_to_int(...) "
                    "if truncation is intended)")
            if not is_int(data):
                self.json_error(
                    f"grass: json_as_int needs an int (found {kind})")
            return data
        if op == "json_as_float":
            if is_int(data):
                self.json_error(
                    "grass: json_as_float needs a float (found int; "
                    "use to_float(json_as_int(v)) if conversion is "
                    "intended)")
            if not is_float(data):
                self.json_error(
                    f"grass: json_as_float needs a float "
                    f"(found {kind})")
            return data
        if op == "json_as_string":
            if not isinstance(data, str):
                self.json_error(
                    f"grass: json_as_string needs a string "
                    f"(found {kind})")
            return data
        if op == "json_as_bool":
            if not isinstance(data, bool):
                self.json_error(
                    f"grass: json_as_bool needs a bool (found {kind})")
            return data
        raise GrassError(f"unknown json builtin {op}")

    def eval_bin(self, op, lhs, rhs, env):
        if op == "&&":
            if not self.truthy(self.eval(lhs, env)):
                return False
            return self.truthy(self.eval(rhs, env))
        if op == "||":
            if self.truthy(self.eval(lhs, env)):
                return True
            return self.truthy(self.eval(rhs, env))
        a = self.eval(lhs, env)
        b = self.eval(rhs, env)
        if op in ("+", "-", "*", "/", "%"):
            if is_float(a) and is_float(b):
                # IEEE f64 (CP5); % is fmod (sign of dividend).
                if op == "+":
                    return a + b
                if op == "-":
                    return a - b
                if op == "*":
                    return a * b
                if op == "/":
                    if b == 0.0:
                        if a == 0.0 or math.isnan(a):
                            return math.nan
                        return math.copysign(
                            math.inf,
                            math.copysign(1.0, a) *
                            math.copysign(1.0, b))
                    return a / b
                try:
                    return math.fmod(a, b)
                except ValueError:
                    return math.nan
            if not (is_int(a) and is_int(b)):
                raise GrassError(
                    f"arithmetic needs two ints or two floats: "
                    f"{a!r} {op} {b!r}")
            if op == "+":
                return wrap(a + b)
            if op == "-":
                return wrap(a - b)
            if op == "*":
                return wrap(a * b)
            if b == 0:
                # div/mod trap; x86_64 codes, harness accepts 132|136
                raise Trap(132 if op == "/" else 136)
            if op == "/":
                if a == I64_MIN and b == -1:
                    return I64_MIN  # wraps, like overflow
                q = abs(a) // abs(b)
                return wrap(-q if (a < 0) != (b < 0) else q)
            r = abs(a) % abs(b)
            return -r if a < 0 else r
        if op in ("==", "!="):
            # v3.3: string == / != is exact byte equality;
            # array/map/JSON equality stays refused.
            if isinstance(a, (list, dict, JsonVal)) or \
                    isinstance(b, (list, dict, JsonVal)):
                raise GrassError("no array/map/JSON comparison in Grass")
            if isinstance(a, str) != isinstance(b, str):
                raise GrassError("string compared with non-string")
            if is_float(a) != is_float(b):
                raise GrassError(
                    "integer compared with float (no implicit "
                    "mixing; convert with to_float/float_to_int)")
            # Python float == is IEEE: NaN unequal, -0.0 == 0.0.
            return (a == b) if op == "==" else (a != b)
        if op in ("<", "<=", ">", ">="):
            if not ((is_int(a) and is_int(b)) or
                    (is_float(a) and is_float(b))):
                raise GrassError(
                    "comparison needs two ints or two floats")
            return {"<": a < b, "<=": a <= b, ">": a > b, ">=": a >= b}[op]
        raise GrassError(f"unknown operator {op}")


def run_source(src, step_limit=5_000_000):
    """Return (stdout, exit_code). Raises GrassError for programs the
    compiler would reject (parse/type errors)."""
    out, code, _err = run_source_ex(src, step_limit=step_limit)
    return out, code


def run_source_ex(src, step_limit=5_000_000):
    """Return (stdout, exit_code, stderr); fatal messages are stderr."""
    fns = Parser(lex(src)).parse_program()
    chunks = []
    err_chunks = []
    oracle = Oracle(fns, step_limit=step_limit, out=chunks.append,
                    err=err_chunks.append)
    try:
        oracle.call("main", [])
        code = 0
    except Trap as t:
        code = t.code
    except RecursionError:
        raise GrassError("recursion too deep for oracle")
    return "".join(chunks), code, "".join(err_chunks)


def main(argv):
    if len(argv) != 2:
        print("usage: oracle.py file.grass", file=sys.stderr)
        return 2
    try:
        with open(argv[1]) as f:
            src = f.read()
    except OSError as e:
        print(f"oracle: {e}", file=sys.stderr)
        return 2
    try:
        out, code = run_source(src)
    except GrassError as e:
        print(f"oracle: {e}", file=sys.stderr)
        return 2
    sys.stdout.write(out)
    if code == 124:
        print("oracle: step limit exceeded", file=sys.stderr)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv))
