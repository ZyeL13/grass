#!/usr/bin/env python3
"""Data-structure cost benchmarks (CP4, BUILD-REPORT section 66).

Generates one Grass program per (case, n), compiles it with the
release grassc, runs the binary 1 warmup + 5 timed times, and
prints the median wall time (process startup included) plus the
derived per-operation cost. Repetitions inside each program are
chosen so every size does the same total number of operations.

Keys for the map cases are a literal array in the generated
source, so key construction (concat/intern) is not measured;
only map insert / lookup is. The concat case appends one byte
per call, so the final string is n bytes; intermediate strings
are interned and retained by the runtime, which is part of the
measured cost and stated in section 66.

Usage: python3 bench/run_bench.py [path-to-grassc]
Default grassc: compiler/target/release/grassc
"""

import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GRASSC = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "compiler/target/release/grassc"

# n -> in-program repetitions; total ops per run is constant
# per case (200k map/push ops, 20k concat calls).
SIZES = [(100, 2000), (1000, 200), (10000, 20)]
CONCAT_SIZES = [(100, 200), (1000, 20), (10000, 2)]


def keys_literal(n):
    return "[" + ", ".join(f'"k{i}"' for i in range(n)) + "]"


def program(case, n, reps):
    if case == "map_insert":
        return f"""# bench map_insert n={n} reps={reps}
fn main() {{
    keys := {keys_literal(n)}
    total := 0
    r := 0
    while r < {reps} {{
        m := {{}}
        i := 0
        while i < {n} {{
            m[keys[i]] = i
            i = i + 1
        }}
        total = total + len(m)
        r = r + 1
    }}
    print(total)
}}
"""
    if case == "map_lookup":
        return f"""# bench map_lookup n={n} reps={reps}
fn main() {{
    keys := {keys_literal(n)}
    m := {{}}
    i := 0
    while i < {n} {{
        m[keys[i]] = i
        i = i + 1
    }}
    total := 0
    r := 0
    while r < {reps} {{
        i = 0
        while i < {n} {{
            total = total + m[keys[i]]
            i = i + 1
        }}
        r = r + 1
    }}
    print(total)
}}
"""
    if case == "push":
        return f"""# bench push n={n} reps={reps}
fn main() {{
    total := 0
    r := 0
    while r < {reps} {{
        a := []
        i := 0
        while i < {n} {{
            a = push(a, i)
            i = i + 1
        }}
        total = total + len(a) + a[{n - 1}]
        r = r + 1
    }}
    print(total)
}}
"""
    if case == "concat":
        return f"""# bench concat n={n} reps={reps}
fn main() {{
    total := 0
    r := 0
    while r < {reps} {{
        s := ""
        i := 0
        while i < {n} {{
            s = concat(s, "x")
            i = i + 1
        }}
        total = total + len(s)
        r = r + 1
    }}
    print(total)
}}
"""
    raise ValueError(case)


def bench_one(case, n, reps, tmp):
    src = tmp / f"{case}_{n}.grass"
    exe = tmp / f"{case}_{n}"
    src.write_text(program(case, n, reps))
    subprocess.run(
        [str(GRASSC), "compile", str(src), "-o", str(exe)],
        check=True,
        capture_output=True,
        text=True,
    )
    times = []
    out = None
    for run in range(6):  # 1 warmup + 5 timed
        start = time.perf_counter()
        proc = subprocess.run([str(exe)], check=True, capture_output=True, text=True)
        elapsed = time.perf_counter() - start
        out = proc.stdout.strip()
        if run > 0:
            times.append(elapsed)
    median_ms = statistics.median(times) * 1000
    ops = n * reps
    per_op_ns = median_ms * 1e6 / ops
    print(
        f"{case:12s} n={n:6d} reps={reps:5d} median={median_ms:9.2f} ms"
        f"  per-op={per_op_ns:9.1f} ns  checksum={out}"
    )
    return median_ms


def main():
    print(f"grassc: {GRASSC}")
    version = subprocess.run(
        [str(GRASSC), "--version"], check=True, capture_output=True, text=True
    ).stdout.splitlines()[0]
    print(version)
    with tempfile.TemporaryDirectory(prefix="grass-bench-") as tmp:
        tmp = Path(tmp)
        for case in ["map_insert", "map_lookup", "push"]:
            for n, reps in SIZES:
                bench_one(case, n, reps, tmp)
        for n, reps in CONCAT_SIZES:
            bench_one("concat", n, reps, tmp)


if __name__ == "__main__":
    main()
