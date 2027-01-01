/* Grass float runtime (v3.10, CP5): deterministic float
 * printing and float `%` (C fmod).
 *
 * Linked into a Grass program only when it prints a float (or
 * a float array/map) or uses float `%` (codegen writes this
 * file next to the object and the system cc compiles it with
 * the link, plus -lm for fmod). Plain float arithmetic,
 * comparisons and the to_float/float_to_int conversions are
 * native generated code and need none of this. Printing goes
 * through C because Cranelift cannot emit a variadic printf
 * call with an f64 argument safely (x86_64 SysV needs AL set
 * to the vector-register count, which a fixed signature
 * cannot express).
 *
 * A float travels in the same 64-bit scalar word as every
 * Grass value, as its f64 bit pattern; both entry points
 * take/return that word.
 *
 * Print format (the same algorithm in json_runtime.c for
 * json_stringify and in harness/oracle.py, so all three
 * agree byte for byte): the shortest `%.*g` precision
 * (1..17 significant digits) whose text parses back to the
 * identical f64 bits, normalised so ordinary magnitudes
 * print in fixed notation (100.0, not 1e+02; 0.0001, not
 * 1e-04) while very large/small magnitudes keep scientific
 * notation with a signed at-least-two-digit exponent
 * (1e+16, 1e-05). Integer-valued floats always carry a
 * fraction (2.0), so the float kind is visible and JSON
 * round-trips as a float. Non-finite values print as
 * inf / -inf / nan. The program never calls setlocale, so
 * the decimal point is '.' in the C locale.
 */

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static double bits_to_double(int64_t bits) {
    double x;
    memcpy(&x, &bits, sizeof x);
    return x;
}

static int64_t double_to_bits(double x) {
    int64_t bits;
    memcpy(&bits, &x, sizeof bits);
    return bits;
}

/* Format x into buf (at least 64 bytes) per the header rule. */
static void format_float(double x, char *buf, size_t cap) {
    if (isnan(x)) {
        snprintf(buf, cap, "nan");
        return;
    }
    if (isinf(x)) {
        snprintf(buf, cap, "%sinf", signbit(x) ? "-" : "");
        return;
    }
    if (x == 0.0) {
        snprintf(buf, cap, "%s0.0", signbit(x) ? "-" : "");
        return;
    }
    char text[64];
    int precision = 17;
    for (int p = 1; p <= 17; p++) {
        snprintf(text, sizeof text, "%.*g", p, x);
        if (double_to_bits(strtod(text, NULL)) == double_to_bits(x)) {
            precision = p;
            break;
        }
    }
    snprintf(text, sizeof text, "%.*g", precision, x);
    char *e = strchr(text, 'e');
    if (e == NULL) {
        /* Fixed notation; add the fraction when %g dropped it
         * (2 -> 2.0) so the value reads as a float. */
        if (strchr(text, '.') == NULL) {
            snprintf(buf, cap, "%s.0", text);
        } else {
            snprintf(buf, cap, "%s", text);
        }
        return;
    }
    long exponent = strtol(e + 1, NULL, 10);
    if (exponent < -4 || exponent >= 16) {
        /* Scientific notation, as %g wrote it (signed,
         * at-least-two-digit exponent). */
        snprintf(buf, cap, "%s", text);
        return;
    }
    /* Ordinary magnitude in scientific dress (1e+02 for
     * 100.0): rewrite the mantissa digits in fixed notation.
     * The decimal point sits after (exponent + 1) digits of
     * the mantissa digit string. */
    char digits[24];
    size_t ndigits = 0;
    int negative = 0;
    for (const char *p = text; p < e; p++) {
        if (*p == '-') {
            negative = 1;
        } else if (*p != '.') {
            digits[ndigits++] = *p;
        }
    }
    digits[ndigits] = '\0';
    long point = exponent + 1;
    char *out = buf;
    char *end = buf + cap - 1;
    if (negative && out < end) {
        *out++ = '-';
    }
    if (point <= 0) {
        /* 0.000ddd */
        const char *prefix = "0.";
        while (*prefix && out < end) {
            *out++ = *prefix++;
        }
        for (long i = 0; i < -point && out < end; i++) {
            *out++ = '0';
        }
        for (size_t i = 0; i < ndigits && out < end; i++) {
            *out++ = digits[i];
        }
    } else if ((size_t)point >= ndigits) {
        /* ddd000.0 */
        for (size_t i = 0; i < ndigits && out < end; i++) {
            *out++ = digits[i];
        }
        for (long i = (long)ndigits; i < point && out < end; i++) {
            *out++ = '0';
        }
        const char *suffix = ".0";
        while (*suffix && out < end) {
            *out++ = *suffix++;
        }
    } else {
        /* dd.ddd */
        for (long i = 0; i < point && out < end; i++) {
            *out++ = digits[i];
        }
        if (out < end) {
            *out++ = '.';
        }
        for (size_t i = (size_t)point; i < ndigits && out < end; i++) {
            *out++ = digits[i];
        }
    }
    *out = '\0';
}

/* print(x) for a float; newline is 1 at top level, 0 for an
 * array/map element. Flush is the caller's (codegen flushes
 * after every print). */
void grass_print_float(int64_t bits, int64_t newline) {
    char buf[64];
    format_float(bits_to_double(bits), buf, sizeof buf);
    fputs(buf, stdout);
    if (newline) {
        putchar('\n');
    }
}

/* Float `%`: C fmod, the truncated remainder with the sign
 * of the dividend, matching integer `%` (-5.5 % 2.0 is -1.5).
 * IEEE edges: x % 0.0 and inf % x are NaN; finite x % inf
 * is x. */
int64_t grass_float_mod(int64_t a_bits, int64_t b_bits) {
    return double_to_bits(fmod(bits_to_double(a_bits), bits_to_double(b_bits)));
}

/* ---- interned float_to_string results (v3.11) ---- */
/* Same intern shape as sys_runtime.c, separate table:
 * float_runtime links without sys_runtime, and distinct
 * formatted values are the bound (never freed). */

struct fintern_entry {
    uint64_t hash;
    const char *text;
    size_t len;
};

static struct fintern_entry *fintern_table = NULL;
static size_t fintern_cap = 0;
static size_t fintern_count = 0;

static void *fxmalloc(size_t n) {
    void *p = malloc(n ? n : 1);
    if (!p) {
        fflush(stdout);
        fputs("grass: out of memory\n", stderr);
        exit(1);
    }
    return p;
}

static const char *fintern(const char *text, size_t len) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t i = 0; i < len; i++) {
        hash ^= (unsigned char)text[i];
        hash *= 1099511628211ULL;
    }
    if ((fintern_count + 1) * 10 > fintern_cap * 7) {
        size_t cap = fintern_cap ? fintern_cap * 2 : 64;
        struct fintern_entry *table = fxmalloc(cap * sizeof(*table));
        memset(table, 0, cap * sizeof(*table));
        for (size_t i = 0; i < fintern_cap; i++) {
            if (!fintern_table[i].text) continue;
            size_t j = (size_t)fintern_table[i].hash & (cap - 1);
            while (table[j].text) j = (j + 1) & (cap - 1);
            table[j] = fintern_table[i];
        }
        free(fintern_table);
        fintern_table = table;
        fintern_cap = cap;
    }
    size_t i = (size_t)hash & (fintern_cap - 1);
    while (fintern_table[i].text) {
        if (fintern_table[i].hash == hash &&
            fintern_table[i].len == len &&
            memcmp(fintern_table[i].text, text, len) == 0)
            return fintern_table[i].text;
        i = (i + 1) & (fintern_cap - 1);
    }
    char *copy = fxmalloc(len + 1);
    memcpy(copy, text, len);
    copy[len] = '\0';
    fintern_table[i].hash = hash;
    fintern_table[i].text = copy;
    fintern_table[i].len = len;
    fintern_count++;
    return copy;
}

/* float_to_string(x): shortest-round-trip text, byte-equal
 * to print(x) without the newline, interned. */
const char *grass_float_to_string(int64_t bits) {
    char buf[64];
    format_float(bits_to_double(bits), buf, sizeof buf);
    return fintern(buf, strlen(buf));
}

/* ---- math builtins (v1.2, section 107) ----
 * Float in/out as bit patterns. Semantics are IEEE 754 /
 * C libm: sqrt(-1) and log(-1) are NaN, log(0) is -inf,
 * exp overflow is inf, pow follows C pow edge cases,
 * round is half away from zero, floor/ceil preserve -0.
 * min/max propagate NaN (matching wasm f64.min/max and
 * JS Math.min/max, unlike C fmin/fmax). Transcendentals
 * are libm here and the host Math.* on wasm: both are
 * within a few ulp, not guaranteed bit-identical. */
#define MATH1(name, fn)                                                \
    int64_t grass_math_##name(int64_t a) {                             \
        return double_to_bits(fn(bits_to_double(a)));                  \
    }
#define MATH2(name, fn)                                                \
    int64_t grass_math_##name(int64_t a, int64_t b) {                  \
        return double_to_bits(                                         \
            fn(bits_to_double(a), bits_to_double(b)));                 \
    }
MATH2(pow, pow)
MATH1(sqrt, sqrt)
MATH1(log, log)
MATH1(exp, exp)
MATH1(floor, floor)
MATH1(ceil, ceil)
MATH1(round, round)
MATH1(abs, fabs)
MATH1(sin, sin)
MATH1(cos, cos)
MATH1(tan, tan)
MATH2(atan2, atan2)
int64_t grass_math_min(int64_t a, int64_t b) {
    double x = bits_to_double(a), y = bits_to_double(b);
    if (isnan(x) || isnan(y)) return double_to_bits(NAN);
    if (x == y) return double_to_bits(signbit(x) ? x : y);
    return double_to_bits(x < y ? x : y);
}
int64_t grass_math_max(int64_t a, int64_t b) {
    double x = bits_to_double(a), y = bits_to_double(b);
    if (isnan(x) || isnan(y)) return double_to_bits(NAN);
    if (x == y) return double_to_bits(signbit(x) ? y : x);
    return double_to_bits(x > y ? x : y);
}
