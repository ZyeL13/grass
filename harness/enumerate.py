#!/usr/bin/env python3
"""Exhaustive-to-a-bound small-program harness for Grass RC.

Generates a deterministic list of small programs from a template
grammar that covers every reference-placement row (decl store,
container store, push value/base, index-assign, call argument,
return escape via helper, if-value, for store-out, while-loop store,
second local, depth 2-3 nesting, sentinel allocation after the
suspect), computes the expected stdout/exit with the independent
oracle (harness/oracle.py, shared-reference semantics), compiles each
program with a given grassc, runs it, and compares stdout + exit code.
Since v2.1.0 the same placement grammar runs over maps: suspect
values produced from a map, stored into maps (literal value, insert,
update, delete), escaped from temporary maps, and iterated by key.
Since v2.2.0 JSON shapes cover parse/access/stringify roundtrips,
child escape from a released parent, JSON in arrays/maps and
through polymorphic helpers, and clean runtime/parse errors.
Since v3.10.0 (CP5) float shapes cover literals, IEEE
arithmetic/comparisons, deterministic printing, homogeneous
float arrays/maps, conversions, the JSON float kind, and the
int/float mixing compile errors (negative shapes).

Bound (the claim is "exhaustive to this bound", never unqualified
proof): <=2 helper functions + main, <=~10 statements in main,
container depth <=3, one suspect value per program placed in exactly
one placement row, producers drawn from the fixed producer lists
below, sentinel [777] allocated after the suspect and printed with
the original and the suspect so a use-after-free that reuses the
freed slot is observable in stdout. See harness/README.md.

Modes:
  (default)   enumeration programs only
  --corpus    also run harness/corpus/*.grass (audit rounds 4-11)
  --leak      also run loop-amplified leak variants: the suspect
              shape repeated 4x per iteration for 200,000 iterations
              under leak enforcement (default cap 16384 KB): an
              address-space cap (ulimit -v / RLIMIT_AS) where a
              trivial probe program can start under it, else
              (Termux/Android, where bionic/Scudo VA reservations
              exceed the cap before main) peak-RSS-growth polling
              with allowance cap/2. A flat (non-leaking) program
              passes; a program leaking even one small block per
              suspect allocation exhausts the cap / grows RSS past
              the allowance and fails. GRASS_LEAK_CAP_MODE=va|rss
              forces a mode. Leak failures
              are reported separately; names listed in --allow-leak
              FILE (one per line, # comments) are reported as
              allowed and do not affect the exit code. That list is
              where the announced (b)(1) unproven-element corner
              belongs, if it is retained.

CLI:
  python3 harness/enumerate.py --grassc <path> [--corpus] [--leak]
      [--limit N] [--json out.json] [--allow-leak FILE]
      [--leak-cap-kb KB] [--jobs N] [--list]
Exit code is nonzero iff there are failures (allowed leaks excluded).
Python stdlib only. Each program is compiled in a temp dir outside
the repo; captured output is capped.
"""
import argparse
import concurrent.futures
import json
import os
import re
import resource
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import oracle  # noqa: E402

LEAK_ITERS = 200_000
LEAK_REPEAT = 4
DEFAULT_LEAK_CAP_KB = 16_384
# Full-gate (--corpus --leak, no --limit) program counts by kind.
# Asserted exactly in main(): the gate cannot shrink silently.
EXPECTED_COUNTS = {"enum": 476, "negative": 18, "corpus": 74,
                   "leak": 50}
OUTPUT_CAP = 65_536
COMPILE_TIMEOUT = 20
RUN_TIMEOUT = 10
# Leak programs run long loops by design; on a Termux-class CPU
# under contention the 10s wall timeout made the gate load-flaky
# (audit v2.1.2: deep-70 timed out 3/3 contended runs). Leak
# runs get a scaled timeout, and the deep shapes below run far
# fewer iterations (their per-iteration leak is ~70 blocks, so
# 20k iterations still overshoots the cap by an order of
# magnitude if inner blocks leak).
RUN_TIMEOUT_LEAK = 60
LEAK_DEEP_ITERS = 20_000

HELPERS = {
    "id": "fn id(x) => x\n",
    "first": "fn first(a) => a[0]\n",
    "wrap": "fn wrap(x) => [x]\n",
    "pick": "fn pick(c, x, y) => if c { x } else { y }\n",
    "stash": "fn stash(c, v) { c[0] = v\n return [0] }\n",
    "sink": "fn sink(c, v) { c[0] = v\n return 0 }\n",
    "grow": "fn grow(a, n) => if n == 0 { a } else { grow(push(a, [1]), n - 1) }\n",
    "pushw": "fn pushw(a, v) => push(a, v)\n",
    "get_row": "fn get_row(m) => m[\"row\"]\n",
    "wrap_map": "fn wrap_map(x) => {\"v\": x}\n",
    "stash_map": "fn stash_map(c, v) { c[\"v\"] = v\n return [0] }\n",
    "sink_map": "fn sink_map(c, v) { c[\"v\"] = v\n return 0 }\n",
    "first_key": "fn first_key(m) { probe := has(m, \"row\")\n for k in m { return k }\n return \"none\" }\n",
}


class Program:
    def __init__(self, name, source, kind="enum", oracle_source=None,
                 oracle_scale=1, expect_error=None):
        self.name, self.source, self.kind = name, source, kind
        # Leak programs: oracle runs a short version and the single
        # integer it prints is scaled (linearity is verified in
        # check_program); the compiled program runs the full loop.
        self.oracle_source = oracle_source
        self.oracle_scale = oracle_scale
        # Negative programs (kind="negative"): compilation must
        # fail with this substring in the diagnostic (stderr),
        # empty stdout, nonzero exit. No oracle run: these shapes
        # are compile errors by design (cycles, deep nesting).
        self.expect_error = expect_error

    def __repr__(self):
        return f"Program({self.name})"


def helpers(*names):
    return "".join(HELPERS[n] for n in names)


# ---------------------------------------------------------- main placements
# Producers of a suspect value from m := [[7], [8]].
# (name, expr, depth, helpers needed)  depth 1 => [7]-like, 2 => [[7]]-like
PRODUCERS = [
    ("elem", "m[0]", 1, ()),
    ("first", "first(m)", 1, ("first",)),
    ("id_elem", "id(m[0])", 1, ("id",)),
    ("contain_index", "[m[0]][0]", 1, ()),
    ("wrap_then_index", "wrap(m[0])[0]", 1, ("wrap",)),
    ("push_index", "push([], m[0])[0]", 1, ()),
    ("if_elem", "if true { m[0] } else { [9] }", 1, ()),
    ("if_elem_else", "if false { [9] } else { m[0] }", 1, ()),
    ("pick_elem", "pick(true, m[0], [9])", 1, ("pick",)),
    ("container", "[m[0]]", 2, ()),
    ("wrap", "wrap(m[0])", 2, ("wrap",)),
    ("push_val", "push([], m[0])", 2, ()),
    ("id_container", "id([m[0]])", 2, ("id",)),
    ("contain2_index", "[[m[0]]][0]", 2, ()),
    ("first_container", "first([m])", 2, ("first",)),
]


def show(var, depth):
    """Expression printing the innermost [7]-like value of var."""
    return var if depth == 1 else f"{var}[0]"


def write_through(var, depth):
    if depth == 1:
        return f"{var}[0] = 99\n"
    return f"row := {var}[0]\n row[0] = 99\n"


def main_placement_programs():
    progs = []
    setup = "m := [[7], [8]]\n"
    for pname, expr, depth, hs in PRODUCERS:
        head = helpers(*hs)
        init = "[0]" if depth == 1 else "[[0]]"
        placements = [
            # decl store + sentinel + print original/suspect/sentinel
            ("decl", f"r := {expr}\n e := [777]\n print(m[0])\n print({show('r', depth)})\n print(e)\n"),
            # decl store + write-through (aliasing observable)
            ("decl_write", f"r := {expr}\n {write_through('r', depth)} e := [777]\n print(m[0])\n print({show('r', depth)})\n print(e)\n"),
            # assign store
            ("assign", f"r := {init}\n r = {expr}\n e := [777]\n print(m[0])\n print({show('r', depth)})\n print(e)\n"),
            # second local, then reassign the second local (free check)
            ("second_local", f"r := {expr}\n d := r\n d = {init}\n e := [777]\n print(m[0])\n print(e)\n print(d)\n" if depth == 1 else
             f"r := {expr}\n d := r\n d = [[0]]\n e := [777]\n print(m[0])\n print(e)\n print(d[0])\n"),
            # container store
            ("container_store", f"c := [{expr}]\n e := [777]\n print(m[0])\n print({show('c[0]', depth)})\n print(e)\n"),
            # push value
            ("push_value", f"c := push([], {expr})\n e := [777]\n print(m[0])\n print({show('c[0]', depth)})\n print(e)\n"),
            # index-assign store
            ("index_assign", f"c := [{init}]\n c[0] = {expr}\n e := [777]\n print(m[0])\n print({show('c[0]', depth)})\n print(e)\n"),
            # call argument, borrowing position
            ("call_arg_len", f"print(len({expr}))\n e := [777]\n print(m[0])\n print(e)\n"),
            # if-value store
            ("if_value", f"r := if true {{ {expr} }} else {{ {init} }}\n e := [777]\n print(m[0])\n print({show('r', depth)})\n print(e)\n"),
            # for store-out
            ("for_store", f"b := {init}\n for e2 in [{expr}] {{ b = e2 }}\n e := [777]\n print(m[0])\n print({show('b', depth)})\n print(e)\n"),
            # while-loop store (twice: previous iteration's value dies)
            ("while_store", f"b := {init}\n i := 0\n while i < 2 {{ b = {expr}\n i = i + 1 }}\n e := [777]\n print(m[0])\n print({show('b', depth)})\n print(e)\n"),
        ]
        if depth == 1:
            placements.append(
                ("push_base", f"r := push({expr}, 9)\n e := [777]\n print(m[0])\n print(r)\n print(e)\n"))
        else:
            placements.append(
                ("push_base", f"r := push({expr}, [9])\n e := [777]\n print(m[0])\n print(r[0])\n print(r[1])\n print(e)\n"))
        for place, body in placements:
            src = f"{head}fn main() {{\n {setup} {body}}}\n"
            progs.append(Program(f"main_{pname}_{place}", src))
    return progs


# ---------------------------------------------------------- return escapes
# fn f(a) { ... } called with a fresh temporary [[7]] (and, for a
# subset, with a live caller variable m). This is where rounds 9-11
# HIGHs live: the caller temporary must not be freed under the result.
RETURN_BODIES = [
    # (name, helper names, f definition, print of r, extra main setup/print)
    ("contain_index", (), "fn f(a) => [a[0]][0]\n", "r", ""),
    ("wrap_index", ("wrap",), "fn f(a) => wrap(a[0])[0]\n", "r", ""),
    ("push_index", (), "fn f(a) => push([], a[0])[0]\n", "r", ""),
    ("id_contain_index", ("id",), "fn f(a) => id([a[0]])[0]\n", "r", ""),
    ("container", (), "fn f(a) => [a[0]]\n", "r[0]", ""),
    ("wrap", ("wrap",), "fn f(a) => wrap(a[0])\n", "r[0]", ""),
    ("push_val", (), "fn f(a) => push([], a[0])\n", "r[0]", ""),
    ("elem", (), "fn f(a) => a[0]\n", "r", ""),
    ("first", ("first",), "fn f(a) => first(a)\n", "r", ""),
    ("id_elem", ("id",), "fn f(a) => id(a[0])\n", "r", ""),
    ("first_container", ("first",), "fn f(a) => first([a[0]])\n", "r", ""),
    ("contain2_index", (), "fn f(a) => [[a[0]]][0]\n", "r[0]", ""),
    ("push_base", (), "fn f(a) => push(a, [9])\n", "r[0]", "print(r[1])\n"),
    ("pushw_base", ("pushw",), "fn f(a) => pushw(a, [9])\n", "r[0]", "print(r[1])\n"),
    ("local_contain_index", (), "fn f(a) { b := [a[0]]\n return b[0] }\n", "r", ""),
    ("local_container", (), "fn f(a) { b := [a[0]]\n return b }\n", "r[0]", ""),
    ("second_local", (), "fn f(a) { b := [a[0]][0]\n d := b\n return d }\n", "r", ""),
    ("if_contain", (), "fn f(a) => if true { [a[0]][0] } else { [9] }\n", "r", ""),
    ("if_contain_else", (), "fn f(a) => if false { [9] } else { [a[0]][0] }\n", "r", ""),
    ("pick_contain", ("pick",), "fn f(a) => pick(true, [a[0]][0], [9])\n", "r", ""),
    ("for_store", (), "fn f(a) { b := [[0]]\n for e in a { b = [e] }\n return b }\n", "r[0]", ""),
    ("for_store_direct", (), "fn f(a) { b := [0]\n for e in a { b = e }\n return b }\n", "r", ""),
    ("for_store_wrap", ("wrap",), "fn f(a) { b := [[0]]\n for e in a { b = wrap(e) }\n return b }\n", "r[0]", ""),
    ("while_store", (), "fn f(a) { b := [[0]]\n i := 0\n while i < 1 { b = [a[0]]\n i = i + 1 }\n return b }\n", "r[0]", ""),
    ("index_assign_local", (), "fn f(x, a) { c := [x]\n c[0] = a[0]\n return c }\n", "r[0]", "CALL2"),
    ("container_of_contain_index", (), "fn f(a) => [[a[0]][0]]\n", "r[0]", ""),
    ("grow_elem", ("grow",), "fn f(a) => grow([a[0]], 0)[0]\n", "r", ""),
    ("grow_direct", ("grow",), "fn f(a) => grow(a, 0)\n", "r[0]", ""),
    ("grow_push", ("grow",), "fn f(a) => grow(a, 1)\n", "r[0]", "print(r[1])\n"),
    ("stash_return_container", ("stash",), "fn f(a) { m := [[0]]\n r := stash(m, a[0])\n return m }\n", "r[0]", ""),
    ("stash_borrowing", ("stash",), "fn f(a) { m := [[0]]\n print(len(stash(m, a[0])))\n return m }\n", "r[0]", ""),
    ("sink_return_container", ("sink",), "fn f(a) { m := [[0]]\n r := sink(m, a[0])\n return m }\n", "r[0]", ""),
    ("first_push_temp", ("first",), "fn f(a) => first(push([[a[0]]], [a[0]]))\n", "r[0]", ""),
]


def return_escape_programs():
    progs = []
    for name, hs, fdef, show_r, extra in RETURN_BODIES:
        head = helpers(*hs) + fdef
        if extra == "CALL2":
            call, extra = "f([0], [[7]])", ""
        else:
            call = "f([[7]])"
        # fresh-temporary argument: caller temp must survive in result
        src = (f"{head}fn main() {{\n r := {call}\n e := [777]\n"
               f" print({show_r})\n {extra} print(e)\n}}\n")
        progs.append(Program(f"ret_{name}_temp", src))
        # live caller variable: original must survive, write-through seen
        if "CALL2" not in fdef and name != "index_assign_local":
            call_m = call.replace("[[7]]", "m")
            src = (f"{head}fn main() {{\n m := [[7], [8]]\n r := {call_m}\n"
                   f" e := [777]\n print(m[0])\n print({show_r})\n {extra} print(e)\n}}\n")
            progs.append(Program(f"ret_{name}_live", src))
    # depth-3 variants of the laundering shapes
    for name, hs, fdef in [
        ("contain_index", (), "fn f(a) => [a[0]][0]\n"),
        ("wrap_index", ("wrap",), "fn f(a) => wrap(a[0])[0]\n"),
        ("container", (), "fn f(a) => [a[0]]\n"),
        ("elem", (), "fn f(a) => a[0]\n"),
    ]:
        head = helpers(*hs) + fdef
        show_r = "r[0][0]" if name == "container" else "r[0]"
        src = (f"{head}fn main() {{\n m := [[[7]]]\n r := f(m)\n e := [777]\n"
               f" print(m[0][0])\n print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret3_{name}_live", src))
        src = (f"{head}fn main() {{\n r := f([[[7]]])\n e := [777]\n"
               f" print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret3_{name}_temp", src))
    return progs


# ---------------------------------------------------------- map placements
# Producers of a suspect value from m := {"row": [7], "other": [8]}.
# (name, expr, show, write-through, init, helpers needed); {v} in
# show/write is the placed variable expression, show prints the
# innermost [7]-like value.
MAP_PRODUCERS = [
    ("map_elem", 'm["row"]', "{v}", "{v}[0] = 99\n", "[0]", ()),
    ("map_get_row", "get_row(m)", "{v}", "{v}[0] = 99\n", "[0]", ("get_row",)),
    ("map_contain_index", '{"v": m["row"]}["v"]', "{v}", "{v}[0] = 99\n", "[0]", ()),
    ("map_wrap_index", 'wrap_map(m["row"])["v"]', "{v}", "{v}[0] = 99\n", "[0]",
     ("wrap_map",)),
    ("map_if_elem", 'if true { m["row"] } else { [9] }', "{v}", "{v}[0] = 99\n",
     "[0]", ()),
    ("map_container", '{"v": m["row"]}', '{v}["v"]',
     'row := {v}["v"]\n row[0] = 99\n', '{"v": [0]}', ()),
    ("map_wrap", 'wrap_map(m["row"])', '{v}["v"]',
     'row := {v}["v"]\n row[0] = 99\n', '{"v": [0]}', ("wrap_map",)),
    ("map_in_array", '[{"v": m["row"]}]', '{v}[0]["v"]',
     'row := {v}[0]["v"]\n row[0] = 99\n', '[{"v": [0]}]', ()),
]


def map_main_placement_programs():
    progs = []
    setup = 'm := {"row": [7], "other": [8]}\n'
    for pname, expr, show_t, write_t, init, hs in MAP_PRODUCERS:
        head = helpers(*hs)

        def show(v):
            return show_t.format(v=v)

        placements = [
            ("decl", f"r := {expr}\n e := [777]\n print(m[\"row\"])\n print({show('r')})\n print(e)\n"),
            ("decl_write", f"r := {expr}\n {write_t.format(v='r')} e := [777]\n print(m[\"row\"])\n print({show('r')})\n print(e)\n"),
            ("assign", f"r := {init}\n r = {expr}\n e := [777]\n print(m[\"row\"])\n print({show('r')})\n print(e)\n"),
            ("second_local", f"r := {expr}\n d := r\n d = {init}\n e := [777]\n print(m[\"row\"])\n print({show('r')})\n print(e)\n"),
            ("container_store", f"c := [{expr}]\n e := [777]\n print(m[\"row\"])\n print({show('c[0]')})\n print(e)\n"),
            # stored as a map literal value
            ("map_value_store", f"c := {{\"k\": {expr}}}\n e := [777]\n print(m[\"row\"])\n print({show('c[\"k\"]')})\n print(e)\n"),
            # inserted into an empty map
            ("map_insert", f"c := {{}}\n c[\"k\"] = {expr}\n e := [777]\n print(m[\"row\"])\n print({show('c[\"k\"]')})\n print(e)\n"),
            # update replacing a counted value
            ("map_update", f"c := {{\"k\": {init}}}\n c[\"k\"] = {expr}\n e := [777]\n print(m[\"row\"])\n print({show('c[\"k\"]')})\n print(e)\n"),
            # deleted from its map; original and sentinel must survive
            ("map_delete", f"c := {{\"k\": {expr}, \"z\": {init}}}\n gone := del(c, \"k\")\n e := [777]\n print(gone)\n print(m[\"row\"])\n print(len(c))\n print(e)\n"),
            ("push_value", f"c := push([], {expr})\n e := [777]\n print(m[\"row\"])\n print({show('c[0]')})\n print(e)\n"),
            ("if_value", f"r := if true {{ {expr} }} else {{ {init} }}\n e := [777]\n print(m[\"row\"])\n print({show('r')})\n print(e)\n"),
            ("while_store", f"b := {init}\n i := 0\n while i < 2 {{ b = {expr}\n i = i + 1 }}\n e := [777]\n print(m[\"row\"])\n print({show('b')})\n print(e)\n"),
        ]
        for place, body in placements:
            src = f"{head}fn main() {{\n {setup} {body}}}\n"
            progs.append(Program(f"main_{pname}_{place}", src))
    return progs


def map_shape_programs():
    """Map shapes that do not cross the producer grammar: key
    iteration/escape, alias insert/delete, growth, nesting."""
    shapes = [
        ("map_for_keys_store_out", "",
         'm := {"row": [7], "other": [8]}\n b := [0]\n for k in m { b = m[k] }\n e := [777]\n print(m["row"])\n print(b)\n print(e)\n'),
        ("map_for_key_escape_delete", "",
         'm := {"row": [7], "other": [8]}\n saved := "none"\n for k in m { saved = k }\n a := del(m, "row")\n b := del(m, "other")\n e := [777]\n print(saved)\n print(len(m))\n print(e)\n'),
        ("map_for_key_escape_drop", "",
         'm := {"row": [7]}\n saved := "none"\n for k in m { saved = k }\n m = {"new": [9]}\n e := [777]\n print(saved)\n print(m["new"])\n print(e)\n'),
        ("map_alias_insert", "",
         'm := {"row": [7]}\n n := m\n n["new"] = [9]\n e := [777]\n print(len(m))\n print(m["new"])\n print(e)\n'),
        ("map_alias_delete_shape", "",
         'm := {"row": [7], "other": [8]}\n n := m\n gone := del(n, "row")\n e := [777]\n print(has(m, "row"))\n print(m["other"])\n print(e)\n'),
        ("map_update_same_value", "",
         'm := {"row": [7]}\n m["row"] = m["row"]\n e := [777]\n print(m["row"])\n print(e)\n'),
        ("map_insert_growth_alias", "",
         'keys := ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]\n m := {}\n alias := m\n n := 0\n for key in keys { m[key] = [n]\n n = n + 1 }\n total := 0\n for key in alias { total = total + alias[key][0] }\n print(len(alias))\n print(total)\n print(m["l"])\n'),
        ("map_delete_reinsert_order", "",
         'm := {"a": 1, "b": 2, "c": 3}\n gone := del(m, "a")\n m["a"] = 9\n print(m)\n'),
        ("map_duplicate_literal_counted", "",
         'm := {"a": [1], "a": [2]}\n e := [777]\n print(m["a"])\n print(len(m))\n print(e)\n'),
        ("map_dynamic_key_from_for", "",
         'src := {"x": [7], "y": [8]}\n dst := {}\n for k in src { dst[k] = src[k] }\n gone := del(src, "x")\n e := [777]\n print(dst["x"])\n print(dst["y"])\n print(e)\n'),
        ("map_nested_escape", "",
         'outer := {"inner": {"x": [7]}}\n inner := outer["inner"]\n outer = {"inner": {"x": [9]}}\n e := [777]\n print(inner["x"])\n print(outer["inner"]["x"])\n print(e)\n'),
        ("map_in_array_delete", "",
         'a := [{"v": [7]}]\n gone := del(a[0], "v")\n e := [777]\n print(has(a[0], "v"))\n print(len(a[0]))\n print(e)\n'),
        ("map_stash_write", helpers("stash_map"),
         'c := {"v": [0]}\n x := [7]\n r := stash_map(c, x)\n x[0] = 99\n e := [777]\n print(c["v"])\n print(e)\n'),
        ("map_sink_temp", helpers("sink_map"),
         'c := {"v": [0]}\n r := sink_map(c, [7])\n e := [777]\n print(c["v"])\n print(e)\n'),
    ]
    return [Program(name, f"{head}fn main() {{\n {body}}}\n")
            for name, head, body in shapes]


# Return escapes over maps: f called with a fresh temporary map
# {"row": [7]} and with a live caller map. The caller temporary
# must not be freed under the result; a returned key must not
# dangle when the temporary map dies.
MAP_RETURN_BODIES = [
    ("map_elem", (), 'fn f(a) => a["row"]\n', "r"),
    ("map_get_row", ("get_row",), "fn f(a) => get_row(a)\n", "r"),
    ("map_contain_index", (), 'fn f(a) => {"v": a["row"]}["v"]\n', "r"),
    ("map_wrap_index", ("wrap_map",), 'fn f(a) => wrap_map(a["row"])["v"]\n', "r"),
    ("map_container", (), 'fn f(a) => {"v": a["row"]}\n', 'r["v"]'),
    ("map_wrap", ("wrap_map",), 'fn f(a) => wrap_map(a["row"])\n', 'r["v"]'),
    ("map_local_container", (), 'fn f(a) { b := {"v": a["row"]}\n return b }\n', 'r["v"]'),
    ("map_local_elem", (), 'fn f(a) { b := {"v": a["row"]}\n return b["v"] }\n', "r"),
    ("map_if_contain", (), 'fn f(a) => if true { {"v": a["row"]}["v"] } else { [9] }\n', "r"),
    ("map_for_keys_store", (), 'fn f(a) { b := [0]\n probe := has(a, "row")\n for k in a { b = a[k] }\n return b }\n', "r"),
    ("map_stash_return", ("stash_map",),
     'fn f(a) { c := {"v": [0]}\n r := stash_map(c, a["row"])\n return c }\n', 'r["v"]'),
    ("map_first_key", ("first_key",), "fn f(a) => first_key(a)\n", "r"),
]


def map_return_escape_programs():
    progs = []
    for name, hs, fdef, show_r in MAP_RETURN_BODIES:
        head = helpers(*hs) + fdef
        src = (f"{head}fn main() {{\n r := f({{\"row\": [7]}})\n e := [777]\n"
               f" print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret_{name}_temp", src))
        src = (f"{head}fn main() {{\n m := {{\"row\": [7], \"other\": [8]}}\n"
               f" r := f(m)\n e := [777]\n print(m[\"row\"])\n"
               f" print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret_{name}_live", src))
    # map-of-map depth variants
    for name, fdef, show_r in [
        ("map_inner", 'fn f(a) => a["inner"]\n', 'r["x"]'),
        ("map_wrap_inner", 'fn f(a) => {"v": a["inner"]}\n', 'r["v"]["x"]'),
    ]:
        src = (f"{fdef}fn main() {{\n r := f({{\"inner\": {{\"x\": [7]}}}})\n"
               f" e := [777]\n print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret_{name}_temp", src))
        src = (f"{fdef}fn main() {{\n m := {{\"inner\": {{\"x\": [7]}}}}\n"
               f" r := f(m)\n e := [777]\n print(m[\"inner\"][\"x\"])\n"
               f" print({show_r})\n print(e)\n}}\n")
        progs.append(Program(f"ret_{name}_live", src))
    return progs


def map_control_programs():
    controls = [
        ("ctl_map_print",
         'm := {"a": 1, "b": 2}\n print(m)\n e := {}\n e["x"] = 5\n print(e)\n print({"hi": "there"})\n print({"on": true, "off": false})\n'),
        ("ctl_map_print_escaped_key",
         'print({"a\\"b": 1, "c\\\\d": 2, "e\\nf": 3, "g\\th": 4})\n'),
        ("ctl_map_missing_key",
         'm := {"a": 1}\n print(m["zzz"])\n'),
        ("ctl_map_has_del",
         'm := {"a": 1}\n print(has(m, "a"))\n print(has(m, "z"))\n print(del(m, "a"))\n print(del(m, "a"))\n print(len(m))\n'),
        ("ctl_map_iteration_order",
         'm := {"a": 1, "b": 2, "c": 3}\n m["b"] = 9\n for k in m { print(k) }\n print(m)\n'),
        ("ctl_map_len_dynamic_key",
         'k := "dyn"\n m := {k: 42}\n print(len(m))\n print(m["dyn"])\n print(has(m, k))\n'),
        ("ctl_map_alias_write",
         'm := {"a": 1}\n n := m\n n["b"] = 2\n n["a"] = 9\n print(m)\n'),
        ("ctl_map_mutate_iter_insert",
         'm := {"a": 1}\n for k in m { print(k)\n if len(m) == 1 { m["b"] = 2 } }\n print(len(m))\n'),
        ("ctl_map_mutate_iter_delete",
         'm := {"a": 1, "b": 2, "c": 3}\n first := true\n for k in m { print(k)\n if first { gone := del(m, "a")\n first = false } }\n print(len(m))\n'),
        ("ctl_map_nested_via_index",
         'm := {"inner": {"x": 3}}\n print(m["inner"])\n a := [{"a": 1}, {"b": 2}]\n print(a[1])\n'),
        ("ctl_map_growth_sum",
         'keys := ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]\n m := {}\n n := 0\n for key in keys { m[key] = n\n n = n + 1 }\n total := 0\n for key in m { total = total + m[key] }\n print(len(m))\n print(total)\n'),
        ("ctl_map_duplicate_key_order",
         'm := {"a": 1, "b": 2, "a": 3}\n print(m)\n print(len(m))\n'),
        ("ctl_map_for_value_sum",
         'm := {"a": 1, "b": 2, "c": 3}\n total := 0\n for k in m { total = total + m[k] }\n print(total)\n'),
        ("ctl_map_string_update",
         'm := {"hi": "there"}\n m["hi"] = "you"\n m["yo"] = "sup"\n print(m)\n'),
    ]
    return [Program(name, f"fn main() {{\n {body}}}\n")
            for name, body in controls]


# ---------------------------------------------------------- stash / controls
def stash_and_control_programs():
    progs = []
    stash_bodies = [
        ("stash_main_write", helpers("stash"),
         "m := [[0]]\n x := [7]\n r := stash(m, x)\n x[0] = 99\n e := [777]\n print(m[0])\n print(e)\n"),
        ("sink_main_write", helpers("sink"),
         "m := [[0]]\n x := [7]\n r := sink(m, x)\n x[0] = 99\n e := [777]\n print(m[0])\n print(e)\n"),
        ("stash_elem", helpers("stash"),
         "m := [[7], [8]]\n c := [[0]]\n r := stash(c, m[0])\n e := [777]\n print(m[0])\n print(c[0])\n print(e)\n"),
        ("stash_temp", helpers("stash"),
         "c := [[0]]\n r := stash(c, [7])\n e := [777]\n print(c[0])\n print(e)\n"),
    ]
    for name, head, body in stash_bodies:
        progs.append(Program(name, f"{head}fn main() {{\n {body}}}\n"))
    controls = [
        ("ctl_push_copy", "a := [1, 2]\n b := push(a, 3)\n print(a)\n print(b)\n"),
        ("ctl_push_shared_elem", "m := [[1]]\n c := push(m, [2])\n row := c[0]\n row[0] = 99\n print(m[0])\n print(c[1])\n"),
        ("ctl_alias_write", "a := [1]\n b := a\n b[0] = 99\n print(a)\n print(b)\n"),
        ("ctl_oob", "a := [1, 2, 3]\n print(a[5])\n"),
        ("ctl_oob_neg", "a := [1, 2, 3]\n print(a[0 - 1])\n"),
        ("ctl_div_zero", "print(1 / 0)\n"),
        ("ctl_mod_zero", "print(1 % 0)\n"),
        ("ctl_wrap_overflow", "print(9223372036854775807 + 1)\n print(-9223372036854775808)\n"),
        ("ctl_div_mod_sign", "print((0 - 7) / 2)\n print((0 - 7) % 2)\n print(7 % (0 - 2))\n"),
        ("ctl_short_circuit", "x := 0\n print(x != 0 && 10 / x > 1)\n print(x == 0 || 10 / x > 1)\n"),
        ("ctl_string_bool", "print(len(\"hello\"))\n print([true, false])\n print([\"a\", \"b\"])\n"),
        ("ctl_recursion", "print(fib(15))\n"),  # needs fib helper below
        ("ctl_for_break_continue",
         "s := 0\n for x in [1, 2, 3, 4] { if x == 2 { continue }\n if x == 4 { break }\n s = s + x }\n print(s)\n"),
        ("ctl_while_alloc", "i := 0\n s := 0\n while i < 1000 { t := [i, i + 1]\n s = s + t[0]\n i = i + 1 }\n print(s)\n"),
        ("ctl_nested_write", "m := [[1], [2]]\n row := m[0]\n row[0] = 99\n print(m[0])\n print(m[1])\n"),
    ]
    for name, body in controls:
        head = "fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }\n" \
            if name == "ctl_recursion" else ""
        progs.append(Program(name, f"{head}fn main() {{\n {body}}}\n"))
    return progs


def for_name_reuse_programs():
    """Audit v2.1 F1: a for-loop variable's kind proof must not
    poison a later same-name declaration (proofs are per-binding,
    never name-global). Each shape pairs a loop variable of one
    kind with a later declaration of the other kind produced by an
    unknown-typed map get on a parameter."""
    shapes = [
        ("for_reuse_map_elem_scalar",
         'fn f(m) { for k in [{"a": 1}] { print(has(k, "a")) }\n'
         ' k := m["v"]\n return 0 }\n'
         'fn main() { print(f({"v": 5}))\n print(777) }\n'),
        ("for_reuse_array_elem_scalar",
         'fn f(m) { for k in [[1]] { print(k) }\n'
         ' k := m["v"]\n return k }\n'
         'fn main() { print(f({"v": 5}))\n print(777) }\n'),
        ("for_reuse_key_container",
         'fn f(m) { for k in {"a": 1} { print(k) }\n'
         ' k := m["v"]\n return k }\n'
         'fn main() { print(f({"v": [7]}))\n print(777) }\n'),
        ("for_reuse_nested",
         'fn f(m) { for k in [[1]] { for k in ["a"] { print(k) }\n'
         ' print(k) }\n k := m["v"]\n return k }\n'
         'fn main() { print(f({"v": 5}))\n print(777) }\n'),
        ("for_reuse_sequential",
         'fn f(m) { for k in [[1]] { print(k) }\n'
         ' for k in ["a"] { print(k) }\n'
         ' k := m["v"]\n return k }\n'
         'fn main() { print(f({"v": [7]}))\n print(777) }\n'),
        ("for_reuse_in_loop_body",
         'fn main() { i := 0\n while i < 3 { for k in [[i]] { print(k) }\n'
         ' k := i + 100\n print(k)\n i = i + 1 } }\n'),
    ]
    return [Program(name, src) for name, src in shapes]


def foundation_shape_programs():
    """Dimension gaps named by audit RC-3: early return with heap
    locals live, break/continue with heap values, depth-4 nesting,
    and the exact foundation shapes (alias write-through, stash
    into a live container, returned element of a temporary)."""
    shapes = [
        ("found_early_return_heap",
         'fn f(c) { a := [[7]]\n b := [8]\n if c { return a[0] }\n'
         ' return b }\n'
         'fn main() { r := f(true)\n e := [777]\n print(r)\n print(e)\n'
         ' r2 := f(false)\n print(r2) }\n'),
        ("found_break_heap",
         'fn main() { b := [0]\n for e in [[7], [8], [9]] { b = e\n'
         ' if e[0] == 8 { break } }\n e2 := [777]\n print(b)\n print(e2) }\n'),
        ("found_continue_heap",
         'fn main() { s := 0\n for e in [[1], [2], [3]] {'
         ' if e[0] == 2 { continue }\n s = s + e[0] }\n print(s) }\n'),
        ("found_depth4_escape",
         'fn f(a) => a[0]\nfn main() { r := f([[[[7]]]])\n e := [777]\n'
         ' print(r[0][0])\n print(e) }\n'),
        ("found_depth4_write",
         'fn main() { m := [[[[7]]]]\n row := m[0][0][0]\n row[0] = 99\n'
         ' print(m[0][0][0]) }\n'),
        ("found_alias_write_through",
         'fn main() { a := [1]\n b := a\n b[0] = 99\n print(a)\n print(b) }\n'),
        ("found_stash_live_container",
         'fn stash(c, v) { c[0] = v\n return 0 }\n'
         'fn main() { c := [[0]]\n x := [7]\n r := stash(c, x)\n'
         ' x[0] = 99\n e := [777]\n print(c[0])\n print(e) }\n'),
        ("found_return_temp_elem",
         'fn first(a) => a[0]\nfn main() { r := first([[7]])\n'
         ' e := [777]\n print(r)\n print(e) }\n'),
    ]
    return [Program(name, src) for name, src in shapes]


def json_programs():
    """JSON dynamic value shapes (v2.2.0): parse/access/stringify,
    child escape, containers, polymorphic helpers, error exits.
    Expected stdout/exit from the oracle's JSON mirror."""
    doc = r'"{\"age\": 41, \"items\": [10, 20], \"label\": \"x\", \"ok\": true, \"none\": null}"'
    shapes = [
        ("json_parse_print",
         f"fn main() {{ v := json_parse({doc})\n print(v)\n print(json_stringify(v)) }}\n"),
        ("json_accessors",
         f"fn main() {{ v := json_parse({doc})\n print(json_kind(v))\n"
         " print(json_as_int(json_get(v, \"age\")))\n"
         " print(json_as_string(json_get(v, \"label\")))\n"
         " print(json_as_bool(json_get(v, \"ok\")))\n"
         " print(json_is_null(json_get(v, \"none\")))\n"
         " print(json_len(v))\n print(json_has(v, \"age\"))\n"
         " print(json_has(v, \"nope\")) }\n"),
        ("json_at_and_len",
         "fn main() { v := json_parse(\"[3, 1, 4]\")\n"
         " print(json_len(v))\n print(json_as_int(json_at(v, 0)))\n"
         " print(json_as_int(json_at(v, 2))) }\n"),
        ("json_child_escape",
         f"fn main() {{ v := json_parse({doc})\n"
         " child := json_get(v, \"items\")\n v = json_parse(\"null\")\n"
         " e := [777]\n print(json_as_int(json_at(child, 1)))\n print(e) }\n"),
        ("json_alias_reassign",
         f"fn main() {{ v := json_parse({doc})\n b := v\n"
         " v = json_parse(\"0\")\n e := [777]\n"
         " print(json_as_int(json_get(b, \"age\")))\n print(e) }\n"),
        ("json_in_array",
         f"fn main() {{ a := [json_parse({doc}), json_parse(\"[9]\")]\n"
         " print(a)\n print(json_as_int(json_get(a[0], \"age\"))) }\n"),
        ("json_in_map",
         f"fn main() {{ m := {{\"j\": json_parse({doc})}}\n"
         " print(m)\n print(json_as_int(json_get(m[\"j\"], \"age\"))) }\n"),
        ("json_map_insert_delete",
         f"fn main() {{ m := {{}}\n m[\"j\"] = json_parse({doc})\n"
         " print(json_as_int(json_get(m[\"j\"], \"age\")))\n"
         " d := del(m, \"j\")\n print(d)\n print(len(m)) }\n"),
        ("json_push",
         "fn main() { a := push([], json_parse(\"[1, 2]\"))\n"
         " print(a)\n print(json_len(a[0])) }\n"),
        ("json_id_poly",
         "fn id(x) => x\nfn main() {"
         " print(json_as_int(id(json_parse(\"7\"))))\n print(id(3))\n"
         " print(id(\"s\")) }\n"),
        ("json_pinned_helper",
         "fn age(v) => json_as_int(json_get(v, \"age\"))\n"
         f"fn main() {{ print(age(json_parse({doc}))) }}\n"),
        ("json_return_escape",
         "fn make() => json_parse(\"{\\\"v\\\": [7]}\")\n"
         "fn main() { r := make()\n e := [777]\n"
         " print(json_as_int(json_at(json_get(r, \"v\"), 0)))\n print(e) }\n"),
        ("json_if_value",
         "fn main() { v := if true { json_parse(\"[1]\") }"
         " else { json_parse(\"[2]\") }\n print(v) }\n"),
        ("json_for_store",
         "fn main() { b := json_parse(\"0\")\n"
         " for e in [json_parse(\"[7]\")] { b = e }\n print(b) }\n"),
        ("json_escapes",
         'fn main() { print(json_as_string(json_parse('
         '"\\"a\\\\u0041\\\\n\\"")))\n'
         ' print(json_stringify(json_parse('
         '"\\"x\\\\u00e9\\\\ud83d\\\\ude00\\""))) }\n'),
        ("json_duplicate_keys",
         'fn main() { print(json_parse('
         '"{\\"a\\": 1, \\"b\\": 2, \\"a\\": 3}")) }\n'),
        ("json_scalars",
         "fn main() { print(json_parse(\"null\"))\n"
         " print(json_parse(\"true\"))\n print(json_parse(\"-42\"))\n"
         " print(json_parse(\"\\\"hi\\\"\"))\n"
         " print(json_kind(json_parse(\"[]\")))\n"
         " print(json_len(json_parse(\"{}\"))) }\n"),
        ("json_nested_deep",
         "fn main() { v := json_parse("
         + '"' + '[' * 40 + '7' + ']' * 40 + '"'
         + ")\n print(json_kind(v))\n print(len(json_stringify(v))) }\n"),
        ("json_err_wrong_kind",
         "fn main() { print(json_as_int(json_parse(\"\\\"x\\\"\"))) }\n"),
        ("json_err_missing_key",
         "fn main() { print(json_get(json_parse(\"{}\"), \"k\")) }\n"),
        ("json_err_at_oob",
         "fn main() { print(json_at(json_parse(\"[1]\"), 5)) }\n"),
        ("json_float_scalar",
         "fn main() { print(json_parse(\"1.5\"))\n"
         " print(json_kind(json_parse(\"1.5\"))) }\n"),
        ("json_err_trailing",
         "fn main() { print(json_parse(\"1 2\")) }\n"),
        ("json_err_deep",
         "fn main() { print(json_parse(\""
         + "[" * 200 + "]" * 200 + "\")) }\n"),
    ]
    return [Program(name, src) for name, src in shapes]


def float_programs():
    """Float scalar shapes (v3.10, CP5): literals, IEEE
    arithmetic/division-by-zero/NaN, fmod, comparisons,
    conversions, homogeneous arrays/maps, pinned/polymorphic
    functions, deterministic printing, and the JSON float
    kind with its strict accessors. Expected stdout/exit
    from the oracle's float mirror."""
    shapes = [
        ("float_literals_print",
         "fn main() { print(1.5)\n print(1e3)\n print(1.5e-3)\n"
         " print(2.0)\n print(-0.0)\n print(0.1) }\n"),
        ("float_arithmetic",
         "fn main() { print(1.5 + 2.25)\n print(5.0 - 8.0)\n"
         " print(2.5 * 4.0)\n print(7.0 / 2.0)\n"
         " print(-(1.5 + 1.5))\n print(0.1 + 0.2) }\n"),
        ("float_div_zero_nan",
         "fn main() { print(1.0 / 0.0)\n print(-1.0 / 0.0)\n"
         " print(0.0 / 0.0)\n print(1.0 / -0.0) }\n"),
        ("float_mod",
         "fn main() { print(5.5 % 2.0)\n print(-5.5 % 2.0)\n"
         " print(5.5 % -2.0)\n print(5.5 % 0.0)\n"
         " print(5.5 % (1.0 / 0.0)) }\n"),
        ("float_comparisons",
         "fn main() { nan := 0.0 / 0.0\n print(1.5 < 2.5)\n"
         " print(2.5 <= 2.5)\n print(3.0 > 4.0)\n"
         " print(nan == nan)\n print(nan != nan)\n"
         " print(nan < 1.0)\n print(-0.0 == 0.0) }\n"),
        ("float_conversions",
         "fn main() { print(to_float(3))\n print(to_float(-7))\n"
         " print(float_to_int(2.9))\n print(float_to_int(-2.9))\n"
         " print(float_to_int(0.0 / 0.0))\n"
         " print(float_to_int(1.0 / 0.0))\n"
         " print(float_to_int(-1.0 / 0.0)) }\n"),
        ("float_array_map",
         "fn main() { a := [1.5, 2.0]\n a = push(a, 0.25)\n"
         " a[0] = 9.5\n print(a)\n print(a[1] + a[2])\n"
         " m := {\"x\": 0.5, \"y\": 2.0}\n print(m)\n"
         " for v in a { print(v) } }\n"),
        ("float_functions",
         "fn double(x) => x * 2.0\nfn id(x) => x\n"
         "fn main() { print(double(1.5))\n print(id(2.5))\n"
         " print(id(3)) }\n"),
        ("float_json",
         "fn main() { v := json_parse("
         "\"{\\\"a\\\": 1.5, \\\"b\\\": 2, \\\"c\\\": 2.0, "
         "\\\"d\\\": 1e3}\")\n"
         " print(json_kind(json_get(v, \"a\")))\n"
         " print(json_kind(json_get(v, \"b\")))\n"
         " print(json_as_float(json_get(v, \"a\")))\n"
         " print(json_stringify(v))\n"
         " print(json_stringify(json_from_float(2.0)))\n"
         " print(json_as_float(json_parse(\"-0.0\"))) }\n"),
        ("float_json_err_as_int",
         "fn main() { print(json_as_int(json_parse(\"1.5\"))) }\n"),
        ("float_json_err_as_float",
         "fn main() { print(json_as_float(json_parse(\"2\"))) }\n"),
        ("float_json_err_from_inf",
         "fn main() { print(json_from_float(1.0 / 0.0)) }\n"),
        ("float_json_err_overflow",
         "fn main() { print(json_parse(\"1e999\")) }\n"),
        ("float_print_format",
         "fn main() { print(100.0)\n print(1000000.0)\n"
         " print(0.0001)\n print(0.00001)\n print(1e15)\n"
         " print(1e16)\n print(1234567.0)\n"
         " print(1.7976931348623157e308) }\n"),
    ]
    return [Program(name, src) for name, src in shapes]


def negative_programs():
    """Compile-error-expected shapes (audit RC-3): cycle rejection
    is load-bearing for RC and had no harness coverage; deep
    nesting must be a clean diagnostic (RC-1), never an abort."""
    deep = "[" * 2000 + "1" + "]" * 2000
    chain = " + ".join(["1"] * 10000)
    shapes = [
        ("neg_cycle_array_self",
         "fn main() { a := [[1]]; a[0] = a }\n", "elements of 'a'"),
        ("neg_cycle_mutual",
         "fn main() { a := [[1]]; b := [a]; a[0] = b }\n",
         "elements of 'a'"),
        ("neg_cycle_stash",
         "fn stash(m, v) { m[0] = v; return 0 }\n"
         "fn main() { a := [[1]]; print(stash(a, a)) }\n",
         "argument to 'stash'"),
        ("neg_cycle_map_self",
         'fn main() { m := {}; m["self"] = m }\n', "infinite type"),
        ("neg_cycle_map_stash",
         'fn stash_map(c, v) { c["v"] = v; return 0 }\n'
         'fn main() { a := {}; print(stash_map(a, a)) }\n',
         "infinite type"),
        ("neg_poly_equality_container",
         "fn eq(a, b) => a == b\n"
         "fn main() { print(eq([1], [1])) }\n", "=="),
        ("neg_deep_literal",
         f"fn main() {{ print(len({deep})) }}\n", "too deep"),
        ("neg_flat_chain",
         f"fn main() {{ print({chain}) }}\n", "too deep"),
        ("neg_json_mix_add",
         "fn main() { v := json_parse(\"1\") print(v + 1) }\n",
         "a JSON value"),
        ("neg_json_compare",
         "fn main() { v := json_parse(\"1\") print(v == v) }\n",
         "cannot compare JSON values"),
        ("neg_json_index",
         "fn main() { v := json_parse(\"{}\" ) print(v[\"a\"]) }\n",
         "cannot index a JSON value"),
        ("neg_json_arg_type",
         "fn f(v) => json_as_int(v)\nfn main() { print(f(1)) }\n",
         "expects a JSON value"),
        # CP5: int/float mixing is a compile error naming the
        # conversions; a non-finite literal and polymorphic
        # equality at float are refused, never guessed.
        ("neg_float_mix_add",
         "fn main() { print(1 + 1.5) }\n",
         "cannot mix an integer and a float"),
        ("neg_float_mix_array",
         "fn main() { a := [1.5, 2] print(a) }\n",
         "to_float(...) or float_to_int(...)"),
        ("neg_float_literal_overflow",
         "fn main() { print(1e999) }\n", "out of range"),
        ("neg_float_poly_equality",
         "fn eq(a, b) => a == b\n"
         "fn main() { print(eq(1.5, 1.5)) }\n",
         "cannot compare floats"),
        ("neg_float_index",
         "fn main() { a := [1.5] print(a[0.0]) }\n",
         "float_to_int(...)"),
        ("neg_float_malformed_literal",
         "fn main() { print(1.) }\n", "digit after '.'"),
    ]
    return [Program(name, src, kind="negative", expect_error=err)
            for name, src, err in shapes]


def enumeration_programs():
    return (main_placement_programs() + return_escape_programs()
            + map_main_placement_programs() + map_shape_programs()
            + map_return_escape_programs() + map_control_programs()
            + stash_and_control_programs() + for_name_reuse_programs()
            + foundation_shape_programs() + json_programs()
            + float_programs())


# ---------------------------------------------------------- leak variants
# Each body allocates the suspect LEAK_REPEAT times per iteration and
# discards it (r is rebound); s accumulates so the work is observable.
LEAK_BODIES = [
    ("leak_nested_literal", "", "r := [[7]]\n s = s + r[0][0]\n"),
    ("leak_flat_literal", "", "r := [7]\n s = s + r[0]\n"),
    ("leak_first_temp", helpers("first"), "r := first([[7]])\n s = s + r[0]\n"),
    ("leak_contain_index_temp", "", "r := [[7]][0]\n s = s + r[0]\n"),
    ("leak_wrap_elem", helpers("wrap"), "m := [[7]]\n r := wrap(m[0])\n s = s + r[0][0]\n"),
    ("leak_container_elem", "", "m := [[7]]\n r := [m[0]]\n s = s + r[0][0]\n"),
    ("leak_push_val", "", "r := push([], [7])\n s = s + r[0][0]\n"),
    ("leak_push_base", "", "r := push([[7]], [9])\n s = s + r[0][0]\n"),
    ("leak_if_value", "", "r := if true { [[7]] } else { [[9]] }\n s = s + r[0][0]\n"),
    ("leak_for_store", "", "b := [0]\n for e in [[7]] { b = e }\n s = s + b[0]\n"),
    ("leak_ret_contain_index", "fn f(a) => [a[0]][0]\n", "r := f([[7]])\n s = s + r[0]\n"),
    ("leak_ret_container", "fn f(a) => [a[0]]\n", "r := f([[7]])\n s = s + r[0][0]\n"),
    ("leak_ret_wrap", helpers("wrap") + "fn f(a) => wrap(a[0])\n", "r := f([[7]])\n s = s + r[0][0]\n"),
    ("leak_ret_first_push", helpers("first") + "fn f(x) => first(push([[x]], [x]))\n",
     "r := f([7])\n s = s + r[0][0]\n"),
    ("leak_stash", helpers("stash"), "c := [[0]]\n q := stash(c, [7])\n s = s + c[0][0]\n"),
    ("leak_grow", helpers("grow"), "r := grow([[7]], 1)\n s = s + r[0][0]\n"),
    ("leak_pick", helpers("pick"), "r := pick(true, [[7]], [[9]])\n s = s + r[0][0]\n"),
    ("leak_borrowing_len", helpers("wrap"),
     "x := [7]\n b := if true { [4] } else { x }\n s = s + len(wrap(b))\n"),
    ("leak_map_literal", "", 'r := {"v": [7]}\n s = s + r["v"][0]\n'),
    ("leak_map_insert_delete", "",
     'm := {}\n m["v"] = [7]\n s = s + m["v"][0]\n d := del(m, "v")\n'),
    ("leak_map_get_temp", "", 'r := {"v": [7]}["v"]\n s = s + r[0]\n'),
    ("leak_map_wrap_ret", helpers("wrap_map"),
     'r := wrap_map([7])\n s = s + r["v"][0]\n'),
    ("leak_map_for_keys", "",
     'm := {"a": [7], "b": [8]}\n for k in m { s = s + m[k][0] }\n'),
    ("leak_map_has_del", "",
     'm := {"v": [7]}\n if has(m, "v") { s = s + 7 }\n d := del(m, "v")\n'),
    ("leak_map_nested", "", 'r := {"inner": {"v": [7]}}\n s = s + r["inner"]["v"][0]\n'),
    ("leak_map_in_array", "", 'r := [{"v": [7]}]\n s = s + r[0]["v"][0]\n'),
    # Audit v2.1 F2: nesting past the old shape word's ~62-level
    # overflow ceiling must not leak inner blocks.
    ("leak_deep_array70", "",
     "r := " + "[" * 70 + "1" + "]" * 70 + "\n s = s + len(r)\n",
     LEAK_DEEP_ITERS),
    ("leak_deep_map70", "",
     'r := ' + '{"v": ' * 70 + "1" + "}" * 70 + "\n s = s + len(r)\n",
     LEAK_DEEP_ITERS),
    ("leak_deep_mixed70", "",
     'r := ' + '[{"v": ' * 35 + "1" + "}]" * 35 + "\n s = s + len(r)\n",
     LEAK_DEEP_ITERS),
    ("leak_deep_poly70", helpers("id"),
     "r := id(" + "[" * 70 + "1" + "]" * 70 + ")\n s = s + len(r)\n",
     LEAK_DEEP_ITERS),
    # Audit v2.1 F1 leak variant: scalar loop-key proof must not
    # make the later same-name container declaration leak.
    ("leak_for_reuse_key_container",
     'fn f(m) { for k in {"a": 1} { q := k }\n k := m["v"]\n'
     ' return 0 }\n',
     's = s + f({"v": [7, 8]}) + 1\n'),
    # JSON (v2.2.0): parse tree freed exactly per iteration;
    # stringify/as_string results are interned (same text each
    # iteration, so the table stays bounded).
    ("leak_json_parse", "",
     'r := json_parse("{\\"a\\": [1, 2, {\\"b\\": \\"x\\"}], \\"c\\": true}")\n'
     ' s = s + json_as_int(json_at(json_get(r, "a"), 1))\n'),
    ("leak_json_stringify", "",
     'r := json_parse("{\\"a\\": [1, 2]}")\n'
     ' s = s + len(json_stringify(r))\n'),
    ("leak_json_child_escape", "",
     'm := json_parse("{\\"items\\": [10, 20]}")\n'
     ' r := json_get(m, "items")\n s = s + json_as_int(json_at(r, 1))\n'),
    ("leak_json_in_array", "",
     'r := [json_parse("{\\"v\\": 7}")]\n'
     ' s = s + json_as_int(json_get(r[0], "v"))\n'),
    ("leak_json_in_map", "",
     'm := {"j": json_parse("[7]")}\n s = s + json_as_int(json_at(m["j"], 0))\n'),
    ("leak_json_as_string", "",
     'r := json_parse("\\"hello\\"")\n s = s + len(json_as_string(r))\n'),
    # Audit v2.2.2: >=16-key objects carry a hash index; its
    # slots array leaked on every release (small-object shapes
    # above cannot see it). Flat and nested, fewer iterations
    # like the deep shapes: per-iteration leak ~2 KB still
    # overshoots the cap by an order of magnitude.
    ("leak_json_big_object", "",
     'r := json_parse("{'
     + ",".join(f'\\"k{i}\\": {i}' for i in range(50))
     + '}")\n s = s + json_len(r)\n',
     LEAK_DEEP_ITERS),
    # Error ergonomics (v3.6, CP1): the new-object branch
    # (with_context on an error, fresh tree per iteration)
    # and both passthrough branches (expect_ok on a
    # non-error, with_context with an empty context, each
    # retaining its argument) must release exactly once;
    # error_message interns the same text each iteration.
    ("leak_error_context", "",
     'r := with_context(json_parse("{\\"error\\":\\"boom\\"}"), "ctx")\n'
     ' s = s + len(error_message(r))\n'
     ' if is_error(r) { s = s + 1 }\n'),
    ("leak_error_passthrough", "",
     'r := expect_ok(json_parse("{\\"ok\\":true}"), "ctx")\n'
     ' m := with_context(json_parse("{\\"error\\":\\"x\\"}"), "")\n'
     ' s = s + json_len(r) + len(error_message(m))\n'),
    ("leak_json_big_nested", "",
     'r := json_parse("{\\"outer\\": {'
     + ",".join(f'\\"k{i}\\": {i}' for i in range(20))
     + '}, \\"n\\": 1}")\n s = s + json_len(json_get(r, "outer"))\n',
     LEAK_DEEP_ITERS),
    # JSON construction (v3.7, CP2): both json_set branches
    # (new key, replace existing) and json_push must retain
    # copied children and the stored value exactly once; a
    # missing retain double-frees, an extra one leaks. The
    # big shape copies a >=16-key object, so the copy's
    # rebuilt hash index must also free exactly once.
    ("leak_json_construct", "",
     'r := json_set(json_set(json_obj(), "a", json_from_int(1)),'
     ' "a", json_from_string("x"))\n'
     ' m := json_push(json_push(json_arr(), r), json_null())\n'
     ' s = s + json_len(r) + json_len(m)'
     ' + len(json_as_string(json_get(r, "a")))\n'),
    ("leak_json_construct_big", "",
     'r := json_set(json_parse("{'
     + ",".join(f'\\"k{i}\\"' + f': {i}' for i in range(20))
     + '}"), "k0", json_from_int(99))\n'
     ' m := json_set(r, "new", json_push(json_arr(),'
     ' json_from_string("x")))\n'
     ' s = s + json_len(m) + json_as_int(json_get(m, "k0"))\n',
     LEAK_DEEP_ITERS),
    # CP4 (v3.9): a >=16-entry map carries a hash index; the
    # index allocation must free exactly once on release and
    # on the delete rebuild, or every iteration leaks it.
    # Fewer iterations like the JSON big shapes.
    ("leak_map_index_big", "",
     'm := {' + ", ".join(f'"k{i}": [{i}]' for i in range(20))
     + '}\n s = s + m["k19"][0]\n d := del(m, "k0")\n'
     + ' s = s + len(m)\n',
     LEAK_DEEP_ITERS),
    # CP5 (v3.10): float arrays/maps are scalar-element
    # containers (shape 0/1); the block must free exactly
    # once per iteration like any other. JSON float nodes
    # are leaves; parse/stringify/as_float per iteration
    # must not leak the tree (stringify interns the same
    # text, bounded). Float % goes through the C runtime.
    ("leak_float_array_map", "",
     'r := [1.5, 2.0]\n m := {"x": 0.5}\n'
     ' s = s + float_to_int(r[0] + m["x"])\n'),
    ("leak_json_float", "",
     'r := json_parse("{\\"a\\": 1.5, \\"b\\": [2.0]}")\n'
     ' s = s + float_to_int(json_as_float(json_get(r, "a")))'
     ' + len(json_stringify(r))\n'),
    ("leak_float_mod_push", "",
     "r := push([5.5], 2.0)\n"
     " s = s + float_to_int(r[0] % r[1])\n"),
    # CP4: capacity-carrying push with in-place reuse: the
    # grown block (counted elements included) must release
    # exactly once per iteration, never once per append.
    ("leak_push_reuse", "",
     "r := []\n" + "r = push(r, [7])\n" * 10
     + " s = s + r[9][0] + len(r)\n"),
    # v3.16 clone: deep copies of a shared-child array DAG,
    # a map with counted values and a JSON tree per
    # iteration; the memo table must free, each copied
    # block exactly once, and the shared child once (not
    # once per reference) or the cap trips.
    ("leak_clone", "",
     "r := [7]\n c := clone([r, r])\n"
     ' m := clone({"a": [1]})\n'
     ' b := clone(json_parse("{\\"a\\": [1, {\\"b\\": \\"s\\"}],'
     ' \\"c\\": 2}"))\n'
     ' s = s + c[0][0] + c[1][0] + m["a"][0] + json_len(b)\n'),
    # v3.16 json_del: functional copies of a >=16-key
    # object (index rebuilt on the copy) plus a missing-key
    # copy per iteration; retained children and the rebuilt
    # index must free exactly once. Deep iterations like
    # the other big-object shapes.
    ("leak_json_del", "",
     'r := json_parse("{'
     + ",".join(f'\\"k{i}\\"' + f': {i}' for i in range(20))
     + '}")\n d := json_del(r, "k0")\n'
     ' e := json_del(d, "missing")\n'
     ' s = s + json_len(e) + json_as_int(json_get(e, "k19"))\n',
     LEAK_DEEP_ITERS),
]


def leak_programs(iters=LEAK_ITERS):
    progs = []
    for entry in LEAK_BODIES:
        name, head, body = entry[:3]
        body_iters = entry[3] if len(entry) > 3 else iters
        # rename locals per repeat: Grass rejects redeclaration
        repeated = "".join(
            re.sub(r"\b(r|m|b|c|x|q|e|k|d)\b", rf"\g<1>{k}", body)
            for k in range(LEAK_REPEAT))
        def make(n):
            return (f"{head}fn main() {{\n i := 0\n s := 0\n"
                    f" while i < {n} {{\n {repeated} i = i + 1\n }}\n"
                    f" print(s)\n}}\n")
        progs.append(Program(name, make(body_iters), kind="leak",
                             oracle_source=make(1000),
                             oracle_scale=body_iters // 1000))
    return progs


def corpus_programs():
    progs = []
    for path in sorted((HERE / "corpus").glob("*.grass")):
        progs.append(Program(path.stem, path.read_text(), kind="corpus"))
    return progs


# ---------------------------------------------------------- running
def _vmrss_kb(pid):
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        pass
    return None


def run_capped(argv, timeout, cap_kb=None, rss_allowance_kb=None,
               _direct=False):
    """Run argv, cap captured stdout, optional leak enforcement.

    cap_kb: RLIMIT_AS (KB) address-space cap; a leaking program
    dies on OOM. rss_allowance_kb: fallback for platforms where a
    trivial program cannot even start under the VA cap (Termux/
    Android: bionic/Scudo VA reservations exceed the cap before
    main) — poll VmRSS and fail if peak-minus-minimum growth
    exceeds the allowance. Minimum (not first) sample is the
    baseline, so the pre-exec fork image cannot mask growth.
    Exactly one of the two is set for leak programs.

    Returns (stdout, exit_code, stderr_tail). Exit code is
    128+signal for signal deaths, -1 on timeout, 2 on RSS-leak
    or unenforceable platform (never a silent pass)."""
    if rss_allowance_kb is not None and not _direct:
        # Sample from a dedicated subprocess: harness worker
        # threads share the GIL, and under contention a fast
        # child can exit before its poller thread ever runs.
        # The sampler (this file, --rss-run) is single-threaded.
        return run_capped(
            [sys.executable, str(Path(__file__).resolve()),
             "--rss-run", str(rss_allowance_kb), "--", *argv],
            timeout + 5)
    def preexec():
        if cap_kb:
            resource.setrlimit(resource.RLIMIT_AS,
                               (cap_kb * 1024, cap_kb * 1024))
    # RSS branch: stdout/stderr go to temp files, never pipes
    # read after exit — a program printing more than the pipe
    # buffer would block on write while we poll (the v2.1.5
    # phone deadlock in the Rust suite's twin of this code).
    out_file = err_file = None
    try:
        if rss_allowance_kb is None:
            proc = subprocess.Popen(argv, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE,
                                    preexec_fn=preexec)
        else:
            out_file = tempfile.TemporaryFile()
            err_file = tempfile.TemporaryFile()
            proc = subprocess.Popen(argv, stdout=out_file,
                                    stderr=err_file,
                                    preexec_fn=preexec)
    except OSError as e:
        return "", -2, str(e)
    if rss_allowance_kb is None:
        try:
            out, err = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            out, err = proc.communicate()
            return out[:OUTPUT_CAP].decode(errors="replace"), -1, "timeout"
    else:
        samples = []
        deadline = time.time() + timeout
        while proc.poll() is None:
            kb = _vmrss_kb(proc.pid)
            if kb is not None:
                samples.append(kb)
            if time.time() > deadline:
                proc.kill()
                proc.wait()
                out_file.seek(0)
                return (out_file.read()[:OUTPUT_CAP]
                        .decode(errors="replace"), -1, "timeout")
            # Spin until the first sample lands: under thread
            # contention a fast child can exit before a sleeping
            # poller ever samples it, which must not read as
            # "unenforceable" (or worse, pass).
            if samples:
                time.sleep(0.001)
        out_file.seek(0)
        err_file.seek(0)
        out, err = out_file.read(), err_file.read()
        out_file.close()
        err_file.close()
        if not samples:
            return ("", 2, "leak test cannot enforce on this platform: "
                    "VA cap probe failed and no VmRSS samples could "
                    f"be read from /proc/{proc.pid}/status; refusing "
                    "to pass silently")
        # Largest rise above the running minimum: the minimum is
        # the post-exec baseline (pre-exec fork image is large,
        # then RSS drops at exec); earlier samples do not count.
        growth = 0
        min_so_far = samples[0]
        for kb in samples:
            min_so_far = min(min_so_far, kb)
            growth = max(growth, kb - min_so_far)
        if growth > rss_allowance_kb:
            return ("", 2, f"leak: RSS grew {growth} KB (min "
                    f"{min(samples)} KB, peak {max(samples)} KB, "
                    f"{len(samples)} samples), allowance "
                    f"{rss_allowance_kb} KB")
    code = proc.returncode
    if code < 0:
        code = 128 + (-code)
    return (out[:OUTPUT_CAP].decode(errors="replace"), code,
            err[:2000].decode(errors="replace"))


def leak_cap_mode(grassc, cap_kb):
    """Choose leak enforcement: "va" if a trivial allocating
    program starts and prints under the RLIMIT_AS cap (glibc/VM),
    else "rss" (Termux/bionic VA reservations). The
    GRASS_LEAK_CAP_MODE env var forces a mode (debugging and
    proving the RSS path bites on the VM)."""
    forced = os.environ.get("GRASS_LEAK_CAP_MODE")
    if forced:
        if forced not in ("va", "rss"):
            raise SystemExit(f'GRASS_LEAK_CAP_MODE={forced!r}: '
                             'expected "va" or "rss"')
        return forced
    with tempfile.TemporaryDirectory(prefix="grass-harness-probe-") as td:
        src = Path(td) / "probe.grass"
        exe = Path(td) / "probe"
        src.write_text("fn main() { a := [7]; print(a[0]) }\n")
        _, c_code, _ = run_capped(
            [str(grassc), "compile", str(src), "-o", str(exe)],
            COMPILE_TIMEOUT)
        if c_code != 0:
            raise SystemExit("leak cap probe failed to compile; "
                             "cannot choose enforcement mode")
        out, code, _ = run_capped([str(exe)], RUN_TIMEOUT, cap_kb=cap_kb)
    return "va" if (code == 0 and out == "7\n") else "rss"


# Division/remainder-by-zero trap: the signal is arch-dependent.
# x86_64: / traps SIGILL (132 = 128+4, Cranelift explicit trap),
# % traps SIGFPE (136 = 128+8, hardware idiv). ARM64 (Termux):
# both trap SIGILL (132, Cranelift brk). The oracle emits the
# x86_64 codes; accept either signal exit for a trap expectation.
# Stdout must still match exactly (empty for the controls).
TRAP_EXITS = frozenset((132, 136))


def exit_matches(expected, actual):
    if expected in TRAP_EXITS:
        return actual in TRAP_EXITS
    return actual == expected


def check_program(grassc, prog, leak_cap_kb, leak_mode="va"):
    result = {"name": prog.name, "kind": prog.kind, "source": prog.source}
    if prog.expect_error is not None:
        # Negative: compilation must fail cleanly — nonzero exit,
        # empty stdout, diagnostic substring on stderr. A compiler
        # abort (signal exit) or a successful compile both fail.
        result["expected"] = {"compile_error_contains": prog.expect_error}
        with tempfile.TemporaryDirectory(prefix="grass-harness-") as td:
            src = Path(td) / "prog.grass"
            exe = Path(td) / "prog"
            src.write_text(prog.source)
            c_out, c_code, c_err = run_capped(
                [str(grassc), "compile", str(src), "-o", str(exe)],
                COMPILE_TIMEOUT)
        result["actual"] = {"stdout": c_out, "exit": c_code,
                            "stderr": c_err}
        ok = (0 < c_code < 128 and c_out == ""
              and prog.expect_error in c_err)
        result["status"] = "pass" if ok else "fail"
        return result
    try:
        if prog.oracle_source is not None:
            small, exp_code = oracle.run_source(prog.oracle_source)
            # verify the printed total is linear in iterations
            src2 = prog.oracle_source.replace("i < 1000", "i < 2000")
            small2, _ = oracle.run_source(src2)
            if int(small2) != 2 * int(small):
                raise oracle.GrassError("leak template not linear")
            exp_out = f"{int(small) * prog.oracle_scale}\n"
            exp_err = ""
        else:
            exp_out, exp_code, exp_err = oracle.run_source_ex(
                prog.source, step_limit=50_000_000)
    except (oracle.GrassError, ValueError) as e:
        result.update(status="oracle-error", detail=str(e))
        return result
    result["expected"] = {"stdout": exp_out, "exit": exp_code,
                          "stderr": exp_err}
    with tempfile.TemporaryDirectory(prefix="grass-harness-") as td:
        src = Path(td) / "prog.grass"
        exe = Path(td) / "prog"
        src.write_text(prog.source)
        c_out, c_code, c_err = run_capped(
            [str(grassc), "compile", str(src), "-o", str(exe)],
            COMPILE_TIMEOUT)
        if c_code != 0 or c_out != "" or c_err != "":
            # Compile must succeed silently: stderr is asserted,
            # not just recorded (audit RC-3).
            result.update(status="compile-error",
                          actual={"stdout": c_out, "exit": c_code,
                                  "stderr": c_err})
            return result
        run_timeout = RUN_TIMEOUT_LEAK if prog.kind == "leak" else RUN_TIMEOUT
        if prog.kind == "leak" and leak_mode == "rss":
            out, code, err = run_capped(
                [str(exe)], run_timeout,
                rss_allowance_kb=leak_cap_kb // 2)
        else:
            cap = leak_cap_kb if prog.kind == "leak" else None
            out, code, err = run_capped([str(exe)], run_timeout, cap_kb=cap)
    result["actual"] = {"stdout": out, "exit": code, "stderr": err}
    if out == exp_out and exit_matches(exp_code, code) and err == exp_err:
        result["status"] = "pass"
    elif prog.kind == "leak":
        result["status"] = "leak-fail"
    else:
        result["status"] = "fail"
    return result


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv[:1] == ["--rss-run"]:
        # Sampler subprocess: --rss-run ALLOWANCE_KB -- CMD...
        allowance = int(argv[1])
        assert argv[2] == "--"
        out, code, err = run_capped(argv[3:], RUN_TIMEOUT_LEAK,
                                    rss_allowance_kb=allowance,
                                    _direct=True)
        sys.stdout.write(out)
        sys.stderr.write(err)
        return code
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--grassc", default=None,
                    help="path to grassc (default: compiler/target/debug/grassc "
                         "or release, relative to repo root)")
    ap.add_argument("--corpus", action="store_true", help="also run corpus/")
    ap.add_argument("--leak", action="store_true", help="also run leak variants")
    ap.add_argument("--limit", type=int, default=None,
                    help="run only the first N programs (deterministic order)")
    ap.add_argument("--json", default=None, help="write full results JSON here")
    ap.add_argument("--allow-leak", default=None,
                    help="file listing leak program names allowed to fail")
    ap.add_argument("--leak-cap-kb", type=int, default=DEFAULT_LEAK_CAP_KB)
    ap.add_argument("--jobs", type=int, default=4,
                    help="parallel workers (default 4 since v2.4.1, "
                         "phone-measured; the 60s leak timeout "
                         "leaves margin under contention)")
    ap.add_argument("--list", action="store_true",
                    help="list generated programs and exit")
    args = ap.parse_args(argv)

    progs = enumeration_programs() + negative_programs()
    if args.corpus:
        progs += corpus_programs()
    if args.leak:
        progs += leak_programs()
    # Duplicate names silently merge results in reports keyed by
    # name (audit RC-3): refuse to run at all.
    seen = {}
    for p in progs:
        if p.name in seen:
            print(f"duplicate harness program name: {p.name} "
                  f"({seen[p.name]} and {p.kind})", file=sys.stderr)
            return 2
        seen[p.name] = p.kind
    if not args.limit and not (args.corpus and args.leak) and not args.list:
        # Flag-drop partial run (audit v2.1.2 LOW): say so, like
        # --limit does; exit code unchanged, but nobody should
        # mistake this for the acceptance gate.
        print("PARTIAL RUN (full gate is --corpus --leak): "
              "count assertion skipped; this is not the acceptance gate")
    if args.limit:
        # A partial run is a dev loop, never the acceptance gate:
        # say so, and skip the count assertion below.
        print(f"PARTIAL RUN (--limit {args.limit}): count assertion "
              "skipped; this is not the acceptance gate")
        progs = progs[:args.limit]
    elif args.corpus and args.leak:
        # Full gate: exact program counts per kind, so deleting a
        # corpus file or a template row shrinks nothing silently
        # (audit RC-3). Update EXPECTED_COUNTS in the same change
        # that adds/removes programs, and the bound statement in
        # harness/README.md.
        counts = {}
        for p in progs:
            counts[p.kind] = counts.get(p.kind, 0) + 1
        if counts != EXPECTED_COUNTS:
            print(f"harness count assertion failed: got {counts}, "
                  f"expected {EXPECTED_COUNTS}; a program was added "
                  "or deleted without updating EXPECTED_COUNTS and "
                  "the bound statement", file=sys.stderr)
            return 2

    if args.list:
        for p in progs:
            print(f"{p.kind}\t{p.name}")
        print(f"total: {len(progs)}")
        return 0

    if args.grassc:
        grassc = Path(args.grassc)
    else:
        root = HERE.parent
        grassc = next((p for p in (root / "compiler/target/debug/grassc",
                                   root / "compiler/target/release/grassc")
                       if p.exists()), root / "compiler/target/debug/grassc")
    if not grassc.exists():
        print(f"grassc not found: {grassc}", file=sys.stderr)
        return 2

    allowed = set()
    if args.allow_leak:
        for line in Path(args.allow_leak).read_text().splitlines():
            line = line.split("#")[0].strip()
            if line:
                allowed.add(line)

    leak_mode = (leak_cap_mode(grassc, args.leak_cap_kb)
                 if any(p.kind == "leak" for p in progs) else "va")
    if any(p.kind == "leak" for p in progs):
        print(f"leak enforcement: {leak_mode} "
              f"(cap {args.leak_cap_kb} KB"
              + (f", RSS growth allowance {args.leak_cap_kb // 2} KB)"
                 if leak_mode == "rss" else " RLIMIT_AS)"))
    # LPT scheduling (v2.4.1): longest kinds first (leak,
    # then corpus, negative, enum) so the pool tail is short
    # programs, not the slowest leak shapes starting last.
    # Scheduling only: same programs, same count assertion,
    # results still reported per kind. --limit keeps its
    # deterministic first-N order above.
    if not args.limit:
        rank = {"leak": 0, "corpus": 1, "negative": 2, "enum": 3}
        progs = sorted(progs, key=lambda p: rank.get(p.kind, 4))
    start = time.time()
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        results = list(pool.map(
            lambda p: check_program(grassc, p, args.leak_cap_kb,
                                    leak_mode), progs))
    elapsed = time.time() - start

    for r in results:
        if r["status"] == "leak-fail" and r["name"] in allowed:
            r["status"] = "leak-allowed"
    failures = [r for r in results
                if r["status"] in ("fail", "compile-error", "oracle-error")]
    leak_failures = [r for r in results if r["status"] == "leak-fail"]
    leak_allowed = [r for r in results if r["status"] == "leak-allowed"]
    passes = [r for r in results if r["status"] == "pass"]

    by_kind = {}
    for r in results:
        by_kind.setdefault(r["kind"], [0, 0])
        by_kind[r["kind"]][1] += 1
        if r["status"] == "pass":
            by_kind[r["kind"]][0] += 1
    print(f"grassc: {grassc}")
    print(f"programs: {len(results)}  pass: {len(passes)}  "
          f"fail: {len(failures)}  leak-fail: {len(leak_failures)}  "
          f"leak-allowed: {len(leak_allowed)}  ({elapsed:.1f}s)")
    for kind in sorted(by_kind):
        print(f"  {kind}: {by_kind[kind][0]}/{by_kind[kind][1]} pass")

    def show(r):
        print(f"\n--- {r['status'].upper()} {r['name']} ({r['kind']})")
        print(r["source"].rstrip())
        if "expected" in r and "exit" in r["expected"]:
            print(f"expected: exit={r['expected']['exit']} "
                  f"stdout={r['expected']['stdout']!r}")
        elif "expected" in r:
            print(f"expected: compile error containing "
                  f"{r['expected']['compile_error_contains']!r}")
        if "actual" in r:
            print(f"actual:   exit={r['actual']['exit']} "
                  f"stdout={r['actual']['stdout']!r}")
            if r["actual"].get("stderr"):
                print(f"stderr:   {r['actual']['stderr'][:500]!r}")
        if r.get("detail"):
            print(f"detail: {r['detail']}")

    for r in failures:
        show(r)
    if leak_failures:
        print("\n=== leak failures (separate) ===")
        for r in leak_failures:
            show(r)
    if leak_allowed:
        print("\nleak failures allowed by --allow-leak: "
              + ", ".join(r["name"] for r in leak_allowed))

    if args.json:
        Path(args.json).write_text(json.dumps(
            {"grassc": str(grassc), "total": len(results),
             "pass": len(passes), "fail": len(failures),
             "leak_fail": len(leak_failures),
             "leak_allowed": len(leak_allowed),
             "leak_cap_kb": args.leak_cap_kb, "leak_mode": leak_mode,
             "leak_iters": LEAK_ITERS,
             "results": results}, indent=1))
        print(f"\nwrote {args.json}")
    return 1 if (failures or leak_failures) else 0


if __name__ == "__main__":
    sys.exit(main())
