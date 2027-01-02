/* Grass usable-pack runtime (v2.4): args / env / read_file /
 * write_file / sleep_ms / concat / contains / starts_with /
 * trim / to_int. v3.4 adds substring / replace / path_join /
 * file_exists / mkdir / remove_file; v3.5 adds append_file /
 * read_stdin / format_ms; v3.14 adds exec (argv array, no
 * shell; bounds at their definitions below).
 *
 * Linked into a Grass program only when it uses one of these
 * builtins (codegen writes this file next to the object and
 * the system cc compiles it with the link, like
 * json_runtime.c). libc only; no new dependency on Termux.
 *
 * Failure discipline: read_file / write_file / to_int return
 * a JSON value — {"ok": true, ...} on success, {"error": ...}
 * on failure — and never exit the process, so an automation
 * script can react and retry. Error messages never echo the
 * path, the content, or any environment value: a secret read
 * with env() must not leak into an error a script prints.
 * env(name) returns "" when the variable is unset (or the
 * name is empty / contains '='); Grass code cannot set
 * environment variables. A non-UTF-8 environment value or
 * argv entry also reads as "" (v2.4.1): external bytes
 * cannot smuggle invalid text past the string invariant.
 *
 * Bounds, stated rather than hidden:
 * - read_file reads at most 4 MiB (same cap as the HTTP
 *   body); a larger file is an error value, not a truncation.
 *   The content must be valid UTF-8 text without NUL bytes
 *   (the Grass string invariant); binary files are an error
 *   value. The content string lives inside the JSON tree
 *   (owned, freed with it), NOT interned, so a read loop
 *   does not grow the intern table. Extracting it with
 *   json_as_string follows the JSON rule: interned, bounded
 *   by distinct strings.
 * - write_file writes at most 16 MiB and is atomic: content
 *   goes to a temp file in the same directory, is fsynced,
 *   then renamed over the target, so a crash mid-write
 *   leaves the old state file intact. The rename replaces a
 *   symlink itself rather than following it. An existing
 *   file's permission bits are preserved; a new file is
 *   created 0600 (state files may hold secrets), and so is
 *   a replaced symlink (the link target's mode is never
 *   inherited). read_file and write_file refuse an existing
 *   non-regular target (FIFO, device, directory, socket)
 *   with an error value (v2.4.1): a FIFO read never blocks
 *   forever and a rename never replaces a device node.
 *   (A path swapped between the check and the rename by
 *   another process is a race no rename-based writer can
 *   fully close; the check closes the direct case.) There
 *   is no path sandbox: the program runs with the user's
 *   own permissions, exactly like the shell that launched
 *   it. Atomic rename breaks hardlinks and drops xattrs /
 *   setuid bits; a SIGKILL mid-write can leave the temp
 *   file behind. A kept read_file result pins its 4 MiB
 *   buffer until the JSON tree is released.
 * - sleep_ms clamps to 0..=60000 per call and returns the
 *   clamped value.
 * - String results (env / concat / trim / args elements) are
 *   interned in a process-lifetime table, bounded by the
 *   number of distinct strings the program produces — the
 *   same stated trade-off as json_as_string and map keys.
 *   A string result over 16 MiB is a clean exit with a
 *   message (a string result has no error-value channel) —
 *   on EVERY branch that produces it, early returns
 *   included (v3.5, audit F1: replace no-match and
 *   path_join empty/absolute returned an over-cap literal
 *   unchanged; trim/substring/split pieces had the same
 *   shape and are checked the same way).
 * - args() returns a fresh refcounted array of interned
 *   strings on every call (mutating it does not affect the
 *   next call), without the program name.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

typedef int64_t word;

#define KIND_BOOL 1
#define KIND_INT 2
#define KIND_STRING 3
/* Branch shape encodes depth (v3.7): 4 + 2 * depth,
 * depth = edges to the deepest leaf (see
 * json_runtime.c). Result trees here are shallow;
 * each construction site states its exact depth. */
#define SHAPE_BRANCH_DEPTH(d) (4 + 2 * (d))
#define SHAPE_LEAF 5

#define READ_CAP (4u * 1024u * 1024u)
#define WRITE_CAP (16u * 1024u * 1024u)
#define CONCAT_CAP (16u * 1024u * 1024u)
#define SLEEP_CAP_MS 60000

/* Recorded by the main wrapper before grass.main runs. */
extern word grass_sys_argc;
extern char **grass_sys_argv;

/* Fatal exit (v3.4): flush stdout first so a merged 2>&1
 * pipe keeps earlier print output ahead of this message. */
static void fatal_msg(const char *message) {
    fflush(stdout);
    fputs(message, stderr);
    exit(1);
}

static void oom(void) { fatal_msg("grass: out of memory\n"); }

static void *xmalloc(size_t n) {
    void *p = malloc(n ? n : 1);
    if (!p) oom();
    return p;
}

static char *xstrndup(const char *s, size_t n) {
    if (!s) oom();
    char *copy = xmalloc(n + 1);
    memcpy(copy, s, n);
    copy[n] = '\0';
    return copy;
}

static char *xstrdup(const char *s) { return xstrndup(s, strlen(s)); }

/* ---- interned result strings (never freed; see header) ---- */

struct intern_entry {
    uint64_t hash;
    const char *text;
    size_t len;
};

static struct intern_entry *intern_table = NULL;
static size_t intern_cap = 0;
static size_t intern_count = 0;

static uint64_t hash_bytes(const char *text, size_t len) {
    /* FNV-1a; the table is process-local and keys are the
     * program's own strings, so no seed is needed here. */
    uint64_t h = 1469598103934665603ULL;
    for (size_t i = 0; i < len; i++) {
        h ^= (unsigned char)text[i];
        h *= 1099511628211ULL;
    }
    return h;
}

static void intern_grow(void) {
    size_t cap = intern_cap ? intern_cap * 2 : 64;
    struct intern_entry *table = xmalloc(cap * sizeof(*table));
    memset(table, 0, cap * sizeof(*table));
    for (size_t i = 0; i < intern_cap; i++) {
        if (!intern_table[i].text) continue;
        size_t j = (size_t)intern_table[i].hash & (cap - 1);
        while (table[j].text) j = (j + 1) & (cap - 1);
        table[j] = intern_table[i];
    }
    free(intern_table);
    intern_table = table;
    intern_cap = cap;
}

static const char *intern(const char *text, size_t len) {
    uint64_t hash = hash_bytes(text, len);
    if ((intern_count + 1) * 10 > intern_cap * 7) intern_grow();
    size_t i = (size_t)hash & (intern_cap - 1);
    while (intern_table[i].text) {
        if (intern_table[i].hash == hash &&
            intern_table[i].len == len &&
            memcmp(intern_table[i].text, text, len) == 0)
            return intern_table[i].text;
        i = (i + 1) & (intern_cap - 1);
    }
    char *copy = xstrndup(text, len);
    intern_table[i].hash = hash;
    intern_table[i].text = copy;
    intern_table[i].len = len;
    intern_count++;
    return copy;
}

/* intern_adopt(owned, len): like intern, but `owned` is a
 * malloc'd NUL-terminated buffer of exactly len bytes whose
 * ownership transfers: on a miss it becomes the interned copy
 * itself instead of being copied again and freed (CP4: one
 * allocation and one full-length copy saved per concat/join/
 * replace/path_join; the O(len) hash and the caller's copy of
 * the inputs remain, so repeated concat in a loop is still
 * O(n^2) in total length, stated in README). On a hit the
 * buffer is freed and the existing entry returned. */
static const char *intern_adopt(char *owned, size_t len) {
    uint64_t hash = hash_bytes(owned, len);
    if ((intern_count + 1) * 10 > intern_cap * 7) intern_grow();
    size_t i = (size_t)hash & (intern_cap - 1);
    while (intern_table[i].text) {
        if (intern_table[i].hash == hash &&
            intern_table[i].len == len &&
            memcmp(intern_table[i].text, owned, len) == 0) {
            free(owned);
            return intern_table[i].text;
        }
        i = (i + 1) & (intern_cap - 1);
    }
    intern_table[i].hash = hash;
    intern_table[i].text = owned;
    intern_table[i].len = len;
    intern_count++;
    return owned;
}

/* ---- JSON result construction (layout: see json_runtime.c) ---- */

static word *new_leaf(word kind, word payload, word len) {
    word *node = xmalloc(5 * sizeof(word));
    node[0] = 1; /* refcount */
    node[1] = len;
    node[2] = SHAPE_LEAF;
    node[3] = kind;
    node[4] = payload;
    return node;
}

static word *result_error(const char *message) {
    word *node = xmalloc((5 + 2) * sizeof(word));
    node[0] = 1;
    node[1] = 1; /* one entry */
    node[2] = SHAPE_BRANCH_DEPTH(1);
    node[3] = 5; /* object */
    node[4] = 0; /* no hash index (small object) */
    node[5] = (word)(intptr_t)xstrdup("error");
    node[6] = (word)(intptr_t)new_leaf(
        KIND_STRING, (word)(intptr_t)xstrdup(message),
        (word)strlen(message));
    return node;
}

/* {"ok": true} plus an optional second entry whose key and
 * leaf the caller provides (content string / value int).
 * Takes ownership of `second_leaf` and, for a string leaf,
 * its payload. */
static word *result_ok(const char *second_key, word *second_leaf) {
    int entries = second_key ? 2 : 1;
    word *node = xmalloc((5 + 2 * (size_t)entries) * sizeof(word));
    node[0] = 1;
    node[1] = entries;
    node[2] = SHAPE_BRANCH_DEPTH(1);
    node[3] = 5; /* object */
    node[4] = 0;
    node[5] = (word)(intptr_t)xstrdup("ok");
    node[6] = (word)(intptr_t)new_leaf(KIND_BOOL, 1, 0);
    if (second_key) {
        node[7] = (word)(intptr_t)xstrdup(second_key);
        node[8] = (word)(intptr_t)second_leaf;
    }
    return node;
}

/* "read_file failed: <strerror>" without echoing the path. */
static word *result_errno(const char *what, int err) {
    const char *reason = strerror(err);
    size_t len = strlen(what) + 2 + strlen(reason);
    char *message = xmalloc(len + 1);
    snprintf(message, len + 1, "%s: %s", what, reason);
    word *node = result_error(message);
    free(message);
    return node;
}

/* ---- UTF-8 validation (strict, no NUL; same rule as HTTP) ---- */

static int valid_utf8_text(const unsigned char *s, size_t len) {
    size_t i = 0;
    while (i < len) {
        unsigned char c = s[i];
        if (c == 0) return 0;
        if (c < 0x80) {
            i++;
            continue;
        }
        int extra;
        uint32_t cp, min_cp;
        if ((c & 0xe0) == 0xc0) {
            extra = 1; cp = c & 0x1f; min_cp = 0x80;
        } else if ((c & 0xf0) == 0xe0) {
            extra = 2; cp = c & 0x0f; min_cp = 0x800;
        } else if ((c & 0xf8) == 0xf0) {
            extra = 3; cp = c & 0x07; min_cp = 0x10000;
        } else {
            return 0;
        }
        if (i + (size_t)extra >= len) return 0;
        for (int k = 1; k <= extra; k++) {
            unsigned char cc = s[i + (size_t)k];
            if ((cc & 0xc0) != 0x80) return 0;
            cp = (cp << 6) | (cc & 0x3f);
        }
        if (cp < min_cp || cp > 0x10ffff ||
            (cp >= 0xd800 && cp <= 0xdfff))
            return 0;
        i += (size_t)extra + 1;
    }
    return 1;
}

/* ---- args / env ---- */

word *grass_args(void) {
    word count = grass_sys_argc > 1 ? grass_sys_argc - 1 : 0;
    /* Array block: [refcount][length][shape][capacity][elem...]
     * (capacity word CP4, exact-size here), shape 0 (scalar
     * children), elements interned. */
    word *block = xmalloc((4 + (size_t)count) * sizeof(word));
    block[0] = 1;
    block[1] = count;
    block[2] = 0;
    block[3] = count;
    for (word i = 0; i < count; i++) {
        const char *arg = grass_sys_argv[i + 1];
        size_t len = strlen(arg);
        if (!valid_utf8_text((const unsigned char *)arg, len))
            arg = "", len = 0;
        block[4 + i] = (word)(intptr_t)intern(arg, len);
    }
    return block;
}

const char *grass_env(const char *name) {
    if (!name[0] || strchr(name, '=')) return "";
    const char *value = getenv(name);
    if (!value) return "";
    size_t len = strlen(value);
    if (!valid_utf8_text((const unsigned char *)value, len))
        return "";
    return intern(value, len);
}

/* ---- files ---- */

word *grass_read_file(const char *path) {
    if (!path[0])
        return result_error("read_file failed: empty path");
    /* O_NONBLOCK so opening a FIFO cannot block before the
     * regular-file check below rejects it. */
    int fd = open(path, O_RDONLY | O_NONBLOCK);
    if (fd < 0) return result_errno("read_file failed", errno);
    struct stat st;
    if (fstat(fd, &st) != 0) {
        int err = errno;
        close(fd);
        return result_errno("read_file failed", err);
    }
    if (!S_ISREG(st.st_mode)) {
        close(fd);
        return result_error(
            "read_file failed: not a regular file");
    }
    /* Stream up to READ_CAP + 1 so an oversized file (or a
     * growing special file) is an error value, never a
     * truncation and never an unbounded allocation. */
    char *data = xmalloc(READ_CAP + 2);
    size_t len = 0;
    for (;;) {
        if (len > READ_CAP) break;
        ssize_t n = read(fd, data + len, READ_CAP + 1 - len);
        if (n < 0) {
            if (errno == EINTR) continue;
            int err = errno;
            free(data);
            close(fd);
            return result_errno("read_file failed", err);
        }
        if (n == 0) break;
        len += (size_t)n;
    }
    close(fd);
    if (len > READ_CAP) {
        free(data);
        return result_error("file too large (limit 4 MiB)");
    }
    if (!valid_utf8_text((const unsigned char *)data, len)) {
        free(data);
        return result_error("file is not valid UTF-8 text");
    }
    data[len] = '\0';
    /* Shrink to fit is not worth a realloc failure path; the
     * 4 MiB buffer is freed with the JSON tree. */
    return result_ok(
        "content",
        new_leaf(KIND_STRING, (word)(intptr_t)data, (word)len));
}

word *grass_write_file(const char *path, const char *content) {
    if (!path[0])
        return result_error("write_file failed: empty path");
    size_t len = strlen(content);
    if (len > WRITE_CAP)
        return result_error("content too large (limit 16 MiB)");
    /* Refuse an existing non-regular target before any
     * temp file exists: rename must never replace a FIFO,
     * device node, directory, or socket. A symlink is
     * replaced itself (never followed), at 0600. */
    struct stat st;
    int have_target = lstat(path, &st) == 0;
    if (have_target && !S_ISREG(st.st_mode) &&
        !S_ISLNK(st.st_mode))
        return result_error(
            "write_file failed: not a regular file");
    /* Temp file in the same directory as the target, so the
     * rename is atomic on the same filesystem. The temp
     * name is short and independent of the target name, so
     * a 255-byte target name stays writable. */
    const char *slash = strrchr(path, '/');
    const char *leaf = ".grass-tmp-XXXXXX";
    char *tmp;
    if (!slash) {
        tmp = xstrdup(leaf);
    } else if (slash == path) {
        tmp = xmalloc(strlen(leaf) + 2);
        tmp[0] = '/';
        strcpy(tmp + 1, leaf);
    } else {
        size_t dir_len = (size_t)(slash - path);
        tmp = xmalloc(dir_len + 1 + strlen(leaf) + 1);
        memcpy(tmp, path, dir_len);
        tmp[dir_len] = '/';
        strcpy(tmp + dir_len + 1, leaf);
    }
    int fd = mkstemp(tmp);
    if (fd < 0) {
        int err = errno;
        free(tmp);
        return result_errno("write_file failed", err);
    }
    /* Preserve an existing regular file's permission bits;
     * a new file or replaced symlink stays at 0600. */
    if (have_target && S_ISREG(st.st_mode))
        (void)fchmod(fd, st.st_mode & 0777);
    size_t sent = 0;
    int failed = 0;
    while (sent < len) {
        ssize_t n = write(fd, content + sent, len - sent);
        if (n < 0) {
            if (errno == EINTR) continue;
            failed = errno;
            break;
        }
        sent += (size_t)n;
    }
    if (!failed && fsync(fd) != 0) failed = errno;
    if (close(fd) != 0 && !failed) failed = errno;
    if (!failed && rename(tmp, path) != 0) failed = errno;
    if (failed) {
        unlink(tmp);
        free(tmp);
        return result_errno("write_file failed", failed);
    }
    free(tmp);
    /* Best-effort directory fsync so the rename itself is
     * durable; failure here does not undo the write. */
    char *dir = slash ? xstrndup(path, (size_t)(slash - path))
                      : xstrdup(".");
    if (dir[0] == '\0') {
        free(dir);
        dir = xstrdup("/");
    }
    int dfd = open(dir, O_RDONLY);
    if (dfd >= 0) {
        (void)fsync(dfd);
        close(dfd);
    }
    free(dir);
    return result_ok(NULL, NULL);
}

/* ---- sleep ---- */

word grass_sleep_ms(word ms) {
    word clamped = ms < 0 ? 0 : (ms > SLEEP_CAP_MS ? SLEEP_CAP_MS : ms);
    struct timespec ts;
    ts.tv_sec = (time_t)(clamped / 1000);
    ts.tv_nsec = (long)(clamped % 1000) * 1000000L;
    while (nanosleep(&ts, &ts) != 0 && errno == EINTR) {
    }
    return clamped;
}

/* ---- strings ---- */

const char *grass_concat(const char *a, const char *b) {
    size_t len_a = strlen(a);
    size_t len_b = strlen(b);
    if (len_a > CONCAT_CAP || len_b > CONCAT_CAP - len_a)
        fatal_msg("grass: concat result too large (limit 16 MiB)\n");
    char *joined = xmalloc(len_a + len_b + 1);
    memcpy(joined, a, len_a);
    memcpy(joined + len_a, b, len_b + 1);
    return intern_adopt(joined, len_a + len_b);
}

word grass_contains(const char *haystack, const char *needle) {
    return strstr(haystack, needle) != NULL ? 1 : 0;
}

/* v3.3: string equality. Strings are NUL-free (every producer
 * rejects NUL), so strcmp is exact byte equality. */
word grass_str_eq(const char *a, const char *b) {
    return strcmp(a, b) == 0 ? 1 : 0;
}

word grass_starts_with(const char *text, const char *prefix) {
    return strncmp(text, prefix, strlen(prefix)) == 0 ? 1 : 0;
}

static int is_space(char c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' ||
           c == '\v' || c == '\f';
}

const char *grass_trim(const char *text) {
    const char *start = text;
    while (is_space(*start)) start++;
    const char *end = start + strlen(start);
    while (end > start && is_space(end[-1])) end--;
    if ((size_t)(end - start) > CONCAT_CAP)
        fatal_msg("grass: trim result too large (limit 16 MiB)\n");
    return intern(start, (size_t)(end - start));
}

/* ---- to_int ---- */

/* Optional surrounding whitespace, optional sign, digits
 * only, 64-bit range. Anything else is an error value. */
word *grass_to_int(const char *text) {
    const char *p = text;
    while (is_space(*p)) p++;
    int negative = 0;
    if (*p == '+' || *p == '-') {
        negative = *p == '-';
        p++;
    }
    if (*p < '0' || *p > '9')
        return result_error("to_int failed: not an integer");
    /* Accumulate the magnitude with a pre-multiply bound so
     * no wraparound can sneak past (the v2.3.2 CL lesson). */
    unsigned long long limit =
        negative ? 9223372036854775808ULL : 9223372036854775807ULL;
    unsigned long long magnitude = 0;
    for (; *p >= '0' && *p <= '9'; p++) {
        unsigned digit = (unsigned)(*p - '0');
        if (magnitude > (limit - digit) / 10)
            return result_error("to_int failed: out of range");
        magnitude = magnitude * 10 + digit;
    }
    while (is_space(*p)) p++;
    if (*p != '\0')
        return result_error("to_int failed: not an integer");
    word value;
    if (negative)
        value = magnitude == 9223372036854775808ULL
                    ? INT64_MIN
                    : -(word)magnitude;
    else
        value = (word)magnitude;
    return result_ok("value", new_leaf(KIND_INT, value, 0));
}

/* ---- usability pack (v3.2) ---- */

#include <dirent.h>

/* exit_code(n): the one explicit exit. Clamps to 0..=255
 * (the portable exit-status range), flushes stdio via
 * exit(), and never returns. Every other failure in the
 * usable pack stays an error value; a CLI script decides
 * here, in the open, that it is done. */
word grass_exit_code(word code) {
    word clamped = code < 0 ? 0 : (code > 255 ? 255 : code);
    exit((int)clamped);
    return clamped; /* unreachable */
}

/* eprint(s): one line to stderr, returns len(s). Errors and
 * usage text belong on stderr so stdout stays the program's
 * actual output for pipes and cron mail. */
word grass_eprint(const char *text) {
    fflush(stdout); /* merged-pipe ordering (v3.4) */
    fputs(text, stderr);
    fputc('\n', stderr);
    return (word)strlen(text);
}

/* assert(cond, msg) (v3.11, CP6): testing assertion.
 * Returns 1 when cond holds; on failure flushes stdout
 * (merged-pipe ordering), prints the compiler-injected
 * file:line location plus msg to stderr, exits 1. The
 * location is a hidden third argument from the
 * typechecker, so it names the file the assert was
 * written in, imports included. */
word grass_assert(word cond, const char *msg, const char *loc) {
    if (cond) return 1;
    fflush(stdout);
    fprintf(stderr, "grass: assertion failed at %s: %s\n", loc, msg);
    exit(1);
    return 0; /* unreachable */
}

/* now_ms(): wall-clock epoch milliseconds. A wall clock can
 * step backwards (NTP, user change); it is for timestamps
 * and coarse elapsed checks, not a monotonic guarantee. */
word grass_now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) != 0) return 0;
    return (word)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* ---- deterministic RNG (v1.4, section 112) ----
 * Splitmix64 with an explicit seed: the same seed and the
 * same sequence of draws produce the same values on every
 * target, native and WASM, because every step is defined
 * 64-bit unsigned arithmetic. The state starts at 0 (also
 * deterministic, never clock-seeded); rng_seed(seed) sets
 * it and returns the previous state, so a caller can save
 * and restore around a replay. rng_range uses rejection
 * sampling, so every value in [0, bound) is equiprobable;
 * a non-positive bound is a clean fatal. rng_float takes
 * the top 53 bits scaled by 2^-53: [0, 1), exact on both
 * targets. This is a simulation RNG, not a cryptographic
 * one: the sequence is predictable from the seed by
 * design. */
static uint64_t rng_state = 0;

static uint64_t rng_draw(void) {
    uint64_t z = (rng_state += 0x9E3779B97F4A7C15ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

word grass_rng_seed(word seed) {
    word previous = (word)rng_state;
    rng_state = (uint64_t)seed;
    return previous;
}

word grass_rng_next(void) { return (word)rng_draw(); }

word grass_rng_range(word bound) {
    if (bound <= 0)
        fatal_msg("grass: rng_range bound must be positive\n");
    uint64_t n = (uint64_t)bound;
    uint64_t threshold = (uint64_t)(-n) % n;
    for (;;) {
        uint64_t draw = rng_draw();
        if (draw >= threshold) return (word)(draw % n);
    }
}

word grass_rng_float(void) {
    double value = (double)(rng_draw() >> 11) * (1.0 / 9007199254740992.0);
    word bits;
    memcpy(&bits, &value, sizeof(bits));
    return bits;
}

/* to_string(n): decimal text, interned like other string
 * results. The missing half of to_int: without it a status
 * code or count cannot enter a summary line or state file. */
const char *grass_to_string(word value) {
    char buf[32];
    int len = snprintf(buf, sizeof(buf), "%lld", (long long)value);
    if (len < 0) return intern("0", 1);
    return intern(buf, (size_t)len);
}

#define SPLIT_CAP 1000000u
#define JOIN_CAP (16u * 1024u * 1024u)
#define LIST_DIR_CAP 10000u

/* split(s, sep): pieces as a fresh array of interned
 * strings. Empty separator is a clean exit with a message
 * (a string result has no error-value channel, same rule
 * as concat over its cap); more than SPLIT_CAP pieces is
 * the same. "a,,b" keeps the empty piece; "" splits to
 * [""] — one empty piece, never zero pieces. */
word *grass_split(const char *text, const char *sep) {
    size_t sep_len = strlen(sep);
    if (sep_len == 0)
        fatal_msg("grass: split separator must not be empty\n");
    size_t count = 1;
    const char *scan = text;
    while ((scan = strstr(scan, sep)) != NULL) {
        count++;
        if (count > SPLIT_CAP)
            fatal_msg("grass: split result too large (limit 1000000 pieces)\n");
        scan += sep_len;
    }
    word *block = xmalloc((4 + count) * sizeof(word));
    block[0] = 1;
    block[1] = (word)count;
    block[2] = 0; /* scalar children */
    block[3] = (word)count; /* capacity, exact-size (CP4) */
    const char *start = text;
    for (size_t i = 0; i < count; i++) {
        const char *hit = strstr(start, sep);
        size_t len = hit ? (size_t)(hit - start) : strlen(start);
        if (len > CONCAT_CAP)
            fatal_msg("grass: split result too large (limit 16 MiB)\n");
        block[4 + i] = (word)(intptr_t)intern(start, len);
        if (hit) start = hit + sep_len;
    }
    return block;
}

/* join(parts, sep): one interned string. Over JOIN_CAP is
 * a clean exit with a message, like concat. The array is
 * read, never mutated or retained. */
const char *grass_join(const word *parts, const char *sep) {
    word count = parts[1];
    size_t sep_len = strlen(sep);
    size_t total = 0;
    for (word i = 0; i < count; i++) {
        const char *piece = (const char *)(intptr_t)parts[4 + i];
        size_t piece_len = strlen(piece);
        size_t add = piece_len + (i + 1 < count ? sep_len : 0);
        if (add < piece_len || total > JOIN_CAP ||
            add > JOIN_CAP - total)
            fatal_msg("grass: join result too large (limit 16 MiB)\n");
        total += add;
    }
    char *joined = xmalloc(total + 1);
    size_t at = 0;
    for (word i = 0; i < count; i++) {
        const char *piece = (const char *)(intptr_t)parts[4 + i];
        size_t len = strlen(piece);
        memcpy(joined + at, piece, len);
        at += len;
        if (i + 1 < count) {
            memcpy(joined + at, sep, sep_len);
            at += sep_len;
        }
    }
    joined[at] = '\0';
    return intern_adopt(joined, total);
}

static int cmp_names(const void *a, const void *b) {
    return strcmp(*(char *const *)a, *(char *const *)b);
}

/* list_dir(path): {"ok": true, "entries": [...]} with entry
 * names sorted bytewise (deterministic, unlike readdir
 * order), "." and ".." excluded, names only (no path
 * prefix). Failure is an error value, never an exit:
 * missing/not-a-directory, more than LIST_DIR_CAP entries,
 * or a name that is not valid UTF-8 text. Names live inside
 * the JSON tree (owned), not interned. */
word *grass_list_dir(const char *path) {
    if (!path[0])
        return result_error("list_dir failed: empty path");
    DIR *dir = opendir(path);
    if (!dir) return result_errno("list_dir failed", errno);
    char **names = NULL;
    size_t count = 0, cap = 0;
    int failed = 0;
    for (;;) {
        errno = 0;
        struct dirent *entry = readdir(dir);
        if (!entry) {
            if (errno != 0) failed = errno;
            break;
        }
        const char *name = entry->d_name;
        if (strcmp(name, ".") == 0 || strcmp(name, "..") == 0)
            continue;
        if (count >= LIST_DIR_CAP) {
            failed = -1;
            break;
        }
        if (!valid_utf8_text((const unsigned char *)name,
                             strlen(name))) {
            failed = -2;
            break;
        }
        if (count == cap) {
            cap = cap ? cap * 2 : 64;
            char **grown = realloc(names, cap * sizeof(*grown));
            if (!grown) oom();
            names = grown;
        }
        names[count++] = xstrdup(name);
    }
    closedir(dir);
    if (failed) {
        for (size_t i = 0; i < count; i++) free(names[i]);
        free(names);
        if (failed == -1)
            return result_error(
                "list_dir failed: too many entries (limit 10000)");
        if (failed == -2)
            return result_error(
                "list_dir failed: entry name is not valid UTF-8 text");
        return result_errno("list_dir failed", failed);
    }
    qsort(names, count, sizeof(*names), cmp_names);
    /* entries: JSON array node, children are string leaves
     * owning the name copies. */
    word *entries = xmalloc((5 + count) * sizeof(word));
    entries[0] = 1;
    entries[1] = (word)count;
    entries[2] = SHAPE_BRANCH_DEPTH(count > 0 ? 1 : 0);
    entries[3] = 4; /* array */
    entries[4] = 0;
    for (size_t i = 0; i < count; i++)
        entries[5 + i] = (word)(intptr_t)new_leaf(
            KIND_STRING, (word)(intptr_t)names[i],
            (word)strlen(names[i]));
    free(names);
    /* {"ok": true, "entries": [...]} — result_ok takes a
     * leaf; entries is a branch, so build the object here
     * with the same layout. */
    word *node = xmalloc((5 + 4) * sizeof(word));
    node[0] = 1;
    node[1] = 2;
    node[2] = SHAPE_BRANCH_DEPTH(count > 0 ? 2 : 1);
    node[3] = 5; /* object */
    node[4] = 0;
    node[5] = (word)(intptr_t)xstrdup("ok");
    node[6] = (word)(intptr_t)new_leaf(KIND_BOOL, 1, 0);
    node[7] = (word)(intptr_t)xstrdup("entries");
    node[8] = (word)(intptr_t)entries;
    return node;
}

/* ---- string/path builtins (v3.4) ---- */

/* substring(s, start, end): byte indices (the same unit as
 * len(s)), end exclusive, both clamped to [0, len(s)];
 * start >= end after clamping is "". A boundary inside a
 * multi-byte UTF-8 character is a clean fatal exit naming
 * substring — the result must stay valid UTF-8 text, never
 * a silently split sequence. Interned like concat. */
const char *grass_substring(const char *text, word start, word end) {
    size_t len = strlen(text);
    size_t lo = start < 0 ? 0
                : (size_t)start > len ? len
                                      : (size_t)start;
    size_t hi = end < 0 ? 0
                : (size_t)end > len ? len
                                    : (size_t)end;
    if (lo >= hi) return intern("", 0);
    if (hi - lo > CONCAT_CAP)
        fatal_msg("grass: substring result too large (limit 16 MiB)\n");
    if ((lo < len && ((unsigned char)text[lo] & 0xc0) == 0x80) ||
        (hi < len && ((unsigned char)text[hi] & 0xc0) == 0x80))
        fatal_msg("grass: substring would split a UTF-8 character\n");
    return intern(text + lo, hi - lo);
}

/* replace(s, from, to): every non-overlapping occurrence,
 * left to right ("aaa" replacing "aa" with "b" is "ba").
 * Empty `from` is a clean fatal exit (it would match at
 * every position); a result over 16 MiB is the same, the
 * concat rule. Interned. */
const char *grass_replace(const char *text, const char *from,
                          const char *to) {
    size_t len = strlen(text);
    size_t from_len = strlen(from);
    size_t to_len = strlen(to);
    if (from_len == 0)
        fatal_msg("grass: replace search string must not be empty\n");
    size_t count = 0;
    const char *scan = text;
    while ((scan = strstr(scan, from)) != NULL) {
        count++;
        scan += from_len;
    }
    if (count == 0) {
        if (len > CONCAT_CAP)
            fatal_msg("grass: replace result too large (limit 16 MiB)\n");
        return intern(text, len);
    }
    /* count * from_len <= len by construction, so the base
     * cannot underflow; check the growth against the cap
     * before multiplying, so no wraparound sneaks past. */
    size_t base = len - count * from_len;
    if (base > CONCAT_CAP ||
        (to_len > 0 && count > (CONCAT_CAP - base) / to_len))
        fatal_msg("grass: replace result too large (limit 16 MiB)\n");
    size_t total = base + count * to_len;
    char *out = xmalloc(total + 1);
    size_t at = 0;
    const char *start = text;
    const char *hit;
    while ((hit = strstr(start, from)) != NULL) {
        size_t chunk = (size_t)(hit - start);
        memcpy(out + at, start, chunk);
        at += chunk;
        memcpy(out + at, to, to_len);
        at += to_len;
        start = hit + from_len;
    }
    size_t tail = strlen(start);
    memcpy(out + at, start, tail);
    at += tail;
    out[at] = '\0';
    return intern_adopt(out, total);
}

/* path_join(a, b): join with exactly one '/'. An absolute
 * b (starts with '/') replaces a; an empty side returns
 * the other side unchanged; trailing slashes on a collapse
 * into the single join slash (path_join("/", "x") is
 * "/x"). No normalization beyond that: "." / ".." segments
 * pass through untouched. Over 16 MiB is a clean fatal
 * exit, the concat rule. Interned. */
const char *grass_path_join(const char *a, const char *b) {
    size_t len_a = strlen(a);
    size_t len_b = strlen(b);
    if (b[0] == '/' || len_a == 0) {
        if (len_b > CONCAT_CAP)
            fatal_msg("grass: path_join result too large (limit 16 MiB)\n");
        return intern(b, len_b);
    }
    if (len_b == 0) {
        if (len_a > CONCAT_CAP)
            fatal_msg("grass: path_join result too large (limit 16 MiB)\n");
        return intern(a, len_a);
    }
    while (len_a > 0 && a[len_a - 1] == '/') len_a--;
    if (len_a >= CONCAT_CAP || len_b > CONCAT_CAP - len_a - 1)
        fatal_msg("grass: path_join result too large (limit 16 MiB)\n");
    char *out = xmalloc(len_a + 1 + len_b + 1);
    memcpy(out, a, len_a);
    out[len_a] = '/';
    memcpy(out + len_a + 1, b, len_b + 1);
    return intern_adopt(out, len_a + 1 + len_b);
}

/* file_exists(path): true when stat() succeeds (file or
 * directory; symlinks followed, so a dangling link is
 * false). Empty path and any stat failure are false —
 * a boolean has no error channel, and "cannot stat" is
 * honestly not "exists" for a script's branch. */
word grass_file_exists(const char *path) {
    if (!path[0]) return 0;
    struct stat st;
    return stat(path, &st) == 0 ? 1 : 0;
}

/* mkdir(path): {"ok": true} / {"error": ...}, single level
 * (the parent must exist; no -p). An existing directory is
 * ok — idempotent, so a setup script can run twice; an
 * existing file (or anything else) is an error value.
 * Mode 0777 before umask, like the shell. Error messages
 * never echo the path. */
word *grass_mkdir(const char *path) {
    if (!path[0])
        return result_error("mkdir failed: empty path");
    if (mkdir(path, 0777) == 0) return result_ok(NULL, NULL);
    int err = errno;
    if (err == EEXIST) {
        struct stat st;
        if (stat(path, &st) == 0 && S_ISDIR(st.st_mode))
            return result_ok(NULL, NULL);
    }
    return result_errno("mkdir failed", err);
}

/* remove_file(path): {"ok": true} / {"error": ...}.
 * Refuses directories with an error value, directory
 * untouched (lstat, so a symlink to a directory removes
 * the link itself, like rm; unlink can never remove a
 * directory even if the path is swapped after the check).
 * Missing is an error value, not silently ok: a cleanup
 * script should learn the file was already gone. */
word *grass_remove_file(const char *path) {
    if (!path[0])
        return result_error("remove_file failed: empty path");
    struct stat st;
    if (lstat(path, &st) == 0 && S_ISDIR(st.st_mode))
        return result_error("remove_file failed: is a directory");
    if (unlink(path) == 0) return result_ok(NULL, NULL);
    return result_errno("remove_file failed", errno);
}

/* ---- logging/pipe builtins (v3.5) ---- */

/* append_file(path, content): {"ok": true} / {"error": ...},
 * the log-line half of write_file. Appends with O_APPEND
 * (each write lands at the then-current end, so concurrent
 * appenders do not overwrite each other) and fsyncs before
 * reporting ok. A new file is created 0600 (logs may hold
 * secrets, the write_file rule; umask cannot widen or
 * narrow that — fchmod pins it); an existing regular file
 * keeps its permission bits. An existing non-regular target
 * is refused with an error value, and a symlink is refused
 * outright (lstat + O_NOFOLLOW): unlike write_file, which
 * replaces the link itself, append has no atomic-replace
 * form, so following the link would let a planted link
 * redirect log lines (possibly secret-bearing) into a file
 * the script never named. Content over 16 MiB and an empty
 * path are error values; messages never echo path or
 * content. Honest partiality: append is not atomic — a
 * write or fsync failure partway returns an error value,
 * but some or all of the content may already be appended;
 * an error here does not mean "nothing was written".
 * Empty content still creates the file (like shell >>). */
word *grass_append_file(const char *path, const char *content) {
    if (!path[0])
        return result_error("append_file failed: empty path");
    size_t len = strlen(content);
    if (len > WRITE_CAP)
        return result_error("content too large (limit 16 MiB)");
    struct stat st;
    int have_target = lstat(path, &st) == 0;
    if (have_target && S_ISLNK(st.st_mode))
        return result_error(
            "append_file failed: symlink refused");
    if (have_target && !S_ISREG(st.st_mode))
        return result_error(
            "append_file failed: not a regular file");
    /* O_NONBLOCK so a FIFO swapped in after the lstat cannot
     * block the open before the fstat check rejects it; it
     * has no effect on regular-file writes. O_EXCL on the
     * create path so the 0600 pin below can never chmod a
     * file another process created first. */
    int fd;
    int created = 0;
    if (!have_target) {
        fd = open(path,
                  O_WRONLY | O_CREAT | O_EXCL | O_APPEND |
                      O_NOFOLLOW | O_NONBLOCK,
                  0600);
        if (fd >= 0) {
            created = 1;
        } else if (errno == EEXIST) {
            /* Appeared between lstat and open: treat as an
             * existing file (checks below still apply). */
            fd = open(path,
                      O_WRONLY | O_APPEND | O_NOFOLLOW |
                          O_NONBLOCK);
        } else {
            return result_errno("append_file failed", errno);
        }
    } else {
        fd = open(path,
                  O_WRONLY | O_APPEND | O_NOFOLLOW | O_NONBLOCK);
    }
    if (fd < 0) return result_errno("append_file failed", errno);
    if (fstat(fd, &st) != 0) {
        int err = errno;
        close(fd);
        return result_errno("append_file failed", err);
    }
    if (!S_ISREG(st.st_mode)) {
        close(fd);
        return result_error(
            "append_file failed: not a regular file");
    }
    if (created) (void)fchmod(fd, 0600);
    size_t sent = 0;
    int failed = 0;
    while (sent < len) {
        ssize_t n = write(fd, content + sent, len - sent);
        if (n < 0) {
            if (errno == EINTR) continue;
            failed = errno;
            break;
        }
        if (n == 0) {
            failed = EIO;
            break;
        }
        sent += (size_t)n;
    }
    if (!failed && fsync(fd) != 0) failed = errno;
    if (close(fd) != 0 && !failed) failed = errno;
    if (failed)
        return result_errno("append_file failed", failed);
    return result_ok(NULL, NULL);
}

/* read_stdin(): {"ok": true, "content": "..."} /
 * {"error": ...} — the pipe half of the usable pack
 * (cmd | grass-script). Reads ALL of stdin until EOF, so
 * on a terminal it waits for the user to close input
 * (Ctrl-D); it is not a line reader. At most 4 MiB (the
 * read_file cap); more is an error value, never a
 * truncation. Content must be valid UTF-8 without NUL
 * bytes, else an error value. The content lives inside
 * the JSON tree (owned, freed with it), NOT interned, so
 * a pipe loop does not grow the intern table. A second
 * call after EOF reads "" (stdin stays consumed). */
word *grass_read_stdin(void) {
    fflush(stdout); /* a printed prompt must show first */
    char *data = xmalloc(READ_CAP + 2);
    size_t len = 0;
    for (;;) {
        if (len > READ_CAP) break;
        ssize_t n = read(STDIN_FILENO, data + len,
                         READ_CAP + 1 - len);
        if (n < 0) {
            if (errno == EINTR) continue;
            int err = errno;
            free(data);
            return result_errno("read_stdin failed", err);
        }
        if (n == 0) break;
        len += (size_t)n;
    }
    if (len > READ_CAP) {
        free(data);
        return result_error(
            "read_stdin failed: input too large (limit 4 MiB)");
    }
    if (!valid_utf8_text((const unsigned char *)data, len)) {
        free(data);
        return result_error(
            "read_stdin failed: input is not valid UTF-8 text");
    }
    data[len] = '\0';
    return result_ok(
        "content",
        new_leaf(KIND_STRING, (word)(intptr_t)data, (word)len));
}

/* format_ms(ms): epoch milliseconds as ISO-8601 UTC,
 * "YYYY-MM-DDTHH:MM:SS.mmmZ", interned — the readable
 * half of now_ms() for log lines and state files.
 * Proleptic Gregorian calendar (year 0000 exists and is a
 * leap year). A year outside 0000..=9999 cannot be written
 * in the fixed-width form, so it is a clean fatal exit
 * naming format_ms (a string result has no error-value
 * channel), never a clamp or a wider year. */
const char *grass_format_ms(word ms) {
    /* Floor-divide so the remainder is the time of day even
     * for negative ms; written without days*86400000, which
     * would overflow near INT64_MIN. */
    int64_t days = ms / 86400000;
    int64_t rem = ms % 86400000;
    if (rem < 0) {
        rem += 86400000;
        days -= 1;
    }
    /* Civil-from-days (Howard Hinnant's algorithm): shift
     * the epoch to 0000-03-01 so leap day ends the year. */
    int64_t z = days + 719468;
    int64_t era = (z >= 0 ? z : z - 146096) / 146097;
    int64_t doe = z - era * 146097; /* [0, 146096] */
    int64_t yoe =
        (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t year = yoe + era * 400;
    int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    int64_t mp = (5 * doy + 2) / 153; /* month, Mar=0 */
    int64_t day = doy - (153 * mp + 2) / 5 + 1;
    int64_t month = mp + (mp < 10 ? 3 : -9);
    if (month <= 2) year += 1;
    if (year < 0 || year > 9999)
        fatal_msg("grass: format_ms out of range "
                  "(year 0000-9999)\n");
    char buf[32];
    int len = snprintf(
        buf, sizeof(buf), "%04lld-%02lld-%02lldT%02lld:%02lld:"
                           "%02lld.%03lldZ",
        (long long)year, (long long)month, (long long)day,
        (long long)(rem / 3600000),
        (long long)((rem / 60000) % 60),
        (long long)((rem / 1000) % 60),
        (long long)(rem % 1000));
    if (len < 0) oom();
    return intern(buf, (size_t)len);
}

/* ---- exec (v3.14) ---- */

#define EXEC_TIMEOUT_MS 30000
#define EXEC_OUTPUT_CAP (4u * 1024u * 1024u)
#define EXEC_ARGS_CAP 1024
#define EXEC_ARGV_BYTES_CAP (1024u * 1024u)

struct exec_buf {
    char *data;
    size_t len;
    size_t cap;
};

/* Append, growing geometrically; -1 when the result
 * would pass EXEC_OUTPUT_CAP (the caller kills the
 * child and returns an error value — output is never
 * silently truncated). Capacity always leaves room
 * for the terminating NUL. */
static int exec_buf_append(struct exec_buf *buf,
                           const char *chunk, size_t n) {
    if (n > EXEC_OUTPUT_CAP - buf->len) return -1;
    if (buf->len + n + 1 > buf->cap) {
        size_t cap = buf->cap ? buf->cap : 8192;
        while (cap < buf->len + n + 1) cap *= 2;
        char *grown = realloc(buf->data, cap);
        if (!grown) oom();
        buf->data = grown;
        buf->cap = cap;
    }
    memcpy(buf->data + buf->len, chunk, n);
    buf->len += n;
    buf->data[buf->len] = '\0';
    return 0;
}

static int64_t exec_now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 0;
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* Kill pid and every descendant a /proc parent scan can
 * still reach (v3.25.1): the exec child shares the
 * program's process group, so the timeout cannot kill
 * "-pid" (that group is the program's own). Descendants
 * are killed before the child so they cannot reparent
 * out of the scan mid-kill. Bounded: at most 8192
 * processes are recorded; a fork bomb past that, a
 * grandchild already reparented to init, or no /proc at
 * all degrades to killing the child alone. Pid reuse
 * between scan and kill is the usual /proc race, stated. */
#define EXEC_KILL_MAX 8192
static void exec_kill_tree(pid_t root) {
    pid_t *pids = malloc(EXEC_KILL_MAX * sizeof(pid_t));
    pid_t *ppids = malloc(EXEC_KILL_MAX * sizeof(pid_t));
    size_t n = 0;
    DIR *proc = opendir("/proc");
    if (pids && ppids && proc) {
        struct dirent *ent;
        while (n < EXEC_KILL_MAX && (ent = readdir(proc)) != NULL) {
            char *end = NULL;
            long pid = strtol(ent->d_name, &end, 10);
            if (!end || *end != '\0' || pid <= 0) continue;
            char path[64];
            snprintf(path, sizeof(path), "/proc/%ld/stat", pid);
            FILE *f = fopen(path, "r");
            if (!f) continue;
            char buf[1024];
            size_t got = fread(buf, 1, sizeof(buf) - 1, f);
            fclose(f);
            if (got == 0) continue;
            buf[got] = '\0';
            /* comm may hold spaces and parens: fields
             * after the LAST ')' are state, ppid, ... */
            char *close_paren = strrchr(buf, ')');
            if (!close_paren) continue;
            char state = 0;
            long ppid = 0;
            if (sscanf(close_paren + 1, " %c %ld", &state, &ppid) != 2)
                continue;
            pids[n] = (pid_t)pid;
            ppids[n] = (pid_t)ppid;
            n++;
        }
    }
    if (proc) closedir(proc);
    if (pids && ppids) {
        /* Mark the root's descendants by walking the
         * scan until no new child is found (n is
         * bounded and process trees are shallow). */
        int changed = 1;
        char *in_tree = calloc(n ? n : 1, 1);
        if (in_tree) {
            while (changed) {
                changed = 0;
                for (size_t i = 0; i < n; i++) {
                    if (in_tree[i]) continue;
                    if (ppids[i] == root) {
                        in_tree[i] = 1;
                        changed = 1;
                        continue;
                    }
                    for (size_t j = 0; j < n; j++) {
                        if (in_tree[j] && ppids[i] == pids[j]) {
                            in_tree[i] = 1;
                            changed = 1;
                            break;
                        }
                    }
                }
            }
            for (size_t i = 0; i < n; i++)
                if (in_tree[i]) (void)kill(pids[i], SIGKILL);
            free(in_tree);
        }
    }
    free(pids);
    free(ppids);
    (void)kill(root, SIGKILL);
}

/* exec(cmd, args): run another program by argv array —
 * fork + execvp, NEVER a shell. There is no shell-string
 * form in the language, so metacharacters in cmd/args
 * (`;`, `|`, `$(...)`, globs, quotes) are literal bytes
 * handed to the program, not syntax. cmd with a slash is
 * a path; without one, execvp searches PATH (the one
 * lookup the caller cannot spell out in argv form, and
 * it is stated here rather than hidden). argv[0] is cmd
 * as written. The child inherits the environment and
 * working directory (Grass cannot set either), gets
 * /dev/null for stdin (no interactive input, no stealing
 * the script's stdin), and starts with SIGPIPE/SIGINT/
 * SIGQUIT/SIGTERM/SIGCHLD reset to default.
 *
 * Result: {"ok": true, "code": n, "stdout": s,
 * "stderr": s} when the program ran — a nonzero code is
 * data, not an error value, and death by signal reports
 * 128 + signal (the shell convention). {"error": ...}
 * when it could not run or could not be captured:
 * empty cmd, spawn failure (errno named, cmd never
 * echoed), timeout, output over cap, non-UTF-8 output.
 * Failure is a value, never an exit, like read_file.
 *
 * Bounds, stated: 30s wall deadline (monotonic) for the
 * whole capture, then the child and its descendants
 * (found by a /proc parent scan) are SIGKILLed and the
 * child reaped. The child stays in the Grass program's
 * process group — never its own — so a group kill from
 * watch/REPL/test reaches it (v3.25.1 MEDIUM: its own
 * group escaped those kills and orphaned it), and on
 * Linux/Android it also gets PR_SET_PDEATHSIG so even a
 * targeted kill of the program takes it down. A
 * grandchild that setsid/setpgid away escapes a group
 * kill (the /proc timeout scan still finds it while
 * its parent chain is intact), and one that double-
 * forks to init escapes both — stated, as with every
 * process-group timeout. stdout and stderr are
 * each capped at 4 MiB (the read_file cap); past it the
 * tree is killed and the result is an error, not a
 * truncation. At most 1024 arguments, 1 MiB of argv
 * bytes total. Output must be valid UTF-8 without NUL
 * (the string invariant); binary output is an error
 * value. Captured strings live in the JSON tree, not
 * interned, so an exec loop does not grow the table.
 * There is no sandbox: the child runs with the user's
 * own permissions, exactly like write_file's stated
 * rule — exec makes that power explicit in the source,
 * one argv array at a time, where an auditor can read
 * exactly what will run. */
word *grass_exec(const char *cmd, const word *args) {
    if (!cmd[0])
        return result_error("exec failed: empty command");
    word count = args[1];
    if (count > EXEC_ARGS_CAP)
        return result_error(
            "exec failed: too many arguments (limit 1024)");
    size_t argv_bytes = strlen(cmd) + 1;
    char **argv = xmalloc(((size_t)count + 2) * sizeof(char *));
    argv[0] = (char *)cmd;
    for (word i = 0; i < count; i++) {
        argv[i + 1] = (char *)(intptr_t)args[4 + i];
        argv_bytes += strlen(argv[i + 1]) + 1;
        if (argv_bytes > EXEC_ARGV_BYTES_CAP) {
            free(argv);
            return result_error(
                "exec failed: arguments too large (limit 1 MiB)");
        }
    }
    argv[count + 1] = NULL;

    int out_pipe[2], err_pipe[2], xerr_pipe[2];
    if (pipe2(out_pipe, O_CLOEXEC) != 0 ||
        pipe2(err_pipe, O_CLOEXEC) != 0 ||
        pipe2(xerr_pipe, O_CLOEXEC) != 0) {
        int err = errno;
        free(argv);
        return result_errno("exec failed", err);
    }
    int devnull = open("/dev/null", O_RDONLY | O_CLOEXEC);
    if (devnull < 0) {
        int err = errno;
        free(argv);
        return result_errno("exec failed", err);
    }
    fflush(stdout); /* no duplicated buffered print */
    pid_t parent_pid = getpid();
    (void)parent_pid; /* used by the Linux PDEATHSIG check */
    pid_t pid = fork();
    if (pid < 0) {
        int err = errno;
        free(argv);
        close(out_pipe[0]); close(out_pipe[1]);
        close(err_pipe[0]); close(err_pipe[1]);
        close(xerr_pipe[0]); close(xerr_pipe[1]);
        close(devnull);
        return result_errno("exec failed", err);
    }
    if (pid == 0) {
        /* Child: stays in the program's process group
         * (v3.25.1 MEDIUM) so watch/REPL/test group
         * kills reach it, and on Linux/Android dies
         * with the program via PDEATHSIG even when the
         * program alone is targeted. Any failure here
         * reports errno through xerr_pipe (CLOEXEC: a
         * successful exec closes it, which is how the
         * parent tells spawn failure from a program
         * that merely exits 127). */
        int failed = 0;
#ifdef __linux__
        if (prctl(PR_SET_PDEATHSIG, SIGKILL) != 0)
            failed = errno;
        else if (getppid() != parent_pid)
            failed = ESRCH; /* program already gone */
#endif
        signal(SIGPIPE, SIG_DFL);
        signal(SIGINT, SIG_DFL);
        signal(SIGQUIT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
        signal(SIGCHLD, SIG_DFL);
        if (!failed && dup2(devnull, STDIN_FILENO) < 0)
            failed = errno;
        if (!failed && dup2(out_pipe[1], STDOUT_FILENO) < 0)
            failed = errno;
        if (!failed && dup2(err_pipe[1], STDERR_FILENO) < 0)
            failed = errno;
        close(out_pipe[0]); close(out_pipe[1]);
        close(err_pipe[0]); close(err_pipe[1]);
        close(xerr_pipe[0]);
        if (devnull > STDERR_FILENO) close(devnull);
        if (!failed) {
            execvp(cmd, argv);
            failed = errno;
        }
        ssize_t ignored = write(xerr_pipe[1], &failed,
                                sizeof(failed));
        (void)ignored;
        _exit(127);
    }
    /* Parent. No setpgid: the child shares this
     * program's group by design (see the child). */
    free(argv);
    close(out_pipe[1]);
    close(err_pipe[1]);
    close(xerr_pipe[1]);
    close(devnull);

    /* Spawn verdict first: EOF with no bytes means exec
     * succeeded (CLOEXEC closed the write end); an int
     * means it failed with that errno. This cannot block
     * on program output — the pipe closes at exec,
     * before the program writes anything. */
    int spawn_errno = 0;
    size_t got = 0;
    while (got < sizeof(spawn_errno)) {
        ssize_t n = read(xerr_pipe[0],
                         (char *)&spawn_errno + got,
                         sizeof(spawn_errno) - got);
        if (n < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (n == 0) break;
        got += (size_t)n;
    }
    close(xerr_pipe[0]);
    if (got == sizeof(spawn_errno) && spawn_errno != 0) {
        close(out_pipe[0]);
        close(err_pipe[0]);
        int status;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR)
            ;
        return result_errno("exec failed", spawn_errno);
    }

    int out_fd = out_pipe[0], err_fd = err_pipe[0];
    (void)fcntl(out_fd, F_SETFL, O_NONBLOCK);
    (void)fcntl(err_fd, F_SETFL, O_NONBLOCK);
    struct exec_buf out_buf = {NULL, 0, 0};
    struct exec_buf err_buf = {NULL, 0, 0};
    int64_t deadline = exec_now_ms() + EXEC_TIMEOUT_MS;
    int status = 0, reaped = 0;
    const char *failure = NULL;
    while (!reaped || out_fd >= 0 || err_fd >= 0) {
        if (!reaped) {
            pid_t done = waitpid(pid, &status, WNOHANG);
            if (done == pid) reaped = 1;
        }
        if (reaped && out_fd < 0 && err_fd < 0) break;
        int64_t remaining = deadline - exec_now_ms();
        if (remaining <= 0) {
            failure = "exec failed: timed out after 30000 ms";
            break;
        }
        struct pollfd fds[2];
        fds[0].fd = out_fd;
        fds[0].events = POLLIN;
        fds[0].revents = 0;
        fds[1].fd = err_fd;
        fds[1].events = POLLIN;
        fds[1].revents = 0;
        /* With no pipe left open (child closed its
         * output but still runs) poll is just the sleep
         * until the next reap check or the deadline. */
        int wait_ms = remaining > 50 ? 50 : (int)remaining;
        int ready = poll(fds, 2, wait_ms);
        if (ready < 0) {
            if (errno == EINTR) continue;
            failure = "exec failed: capture failed";
            break;
        }
        for (int i = 0; i < 2; i++) {
            int fd = i == 0 ? out_fd : err_fd;
            if (fd < 0 || fds[i].revents == 0) continue;
            char chunk[16384];
            ssize_t n = read(fd, chunk, sizeof(chunk));
            if (n > 0) {
                struct exec_buf *buf =
                    i == 0 ? &out_buf : &err_buf;
                if (!failure &&
                    exec_buf_append(buf, chunk, (size_t)n) != 0) {
                    /* First cap breach classifies the
                     * failure; the other stream draining
                     * in the same poll round must not
                     * overwrite it (v3.14 audit LOW). */
                    failure = i == 0
                        ? "exec failed: stdout too large (limit 4 MiB)"
                        : "exec failed: stderr too large (limit 4 MiB)";
                }
            } else if (n == 0 ||
                       (errno != EAGAIN && errno != EINTR)) {
                close(fd);
                if (i == 0) out_fd = -1; else err_fd = -1;
            }
        }
        if (failure) break;
    }
    if (failure) {
        /* Kill the child and its descendants, then reap
         * the child so no zombie (or runaway) outlives
         * the call. Never kill(-pid): that group is
         * this program's own. */
        exec_kill_tree(pid);
        if (!reaped) {
            while (waitpid(pid, &status, 0) < 0 &&
                   errno == EINTR)
                ;
        }
        if (out_fd >= 0) close(out_fd);
        if (err_fd >= 0) close(err_fd);
        free(out_buf.data);
        free(err_buf.data);
        return result_error(failure);
    }
    if (!out_buf.data) out_buf.data = xstrdup("");
    if (!err_buf.data) err_buf.data = xstrdup("");
    if (!valid_utf8_text((const unsigned char *)out_buf.data,
                         out_buf.len) ||
        !valid_utf8_text((const unsigned char *)err_buf.data,
                         err_buf.len)) {
        free(out_buf.data);
        free(err_buf.data);
        return result_error(
            "exec failed: output is not valid UTF-8 text");
    }
    word code;
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        code = 128 + WTERMSIG(status);
    } else {
        free(out_buf.data);
        free(err_buf.data);
        return result_error("exec failed: unknown child status");
    }
    /* {"ok": true, "code": n, "stdout": s, "stderr": s}
     * — result_ok takes one leaf; four entries are built
     * here with the same layout as list_dir. The buffers
     * transfer into the tree. */
    word *node = xmalloc((5 + 8) * sizeof(word));
    node[0] = 1;
    node[1] = 4;
    node[2] = SHAPE_BRANCH_DEPTH(1);
    node[3] = 5; /* object */
    node[4] = 0;
    node[5] = (word)(intptr_t)xstrdup("ok");
    node[6] = (word)(intptr_t)new_leaf(KIND_BOOL, 1, 0);
    node[7] = (word)(intptr_t)xstrdup("code");
    node[8] = (word)(intptr_t)new_leaf(KIND_INT, code, 0);
    node[9] = (word)(intptr_t)xstrdup("stdout");
    node[10] = (word)(intptr_t)new_leaf(
        KIND_STRING, (word)(intptr_t)out_buf.data,
        (word)out_buf.len);
    node[11] = (word)(intptr_t)xstrdup("stderr");
    node[12] = (word)(intptr_t)new_leaf(
        KIND_STRING, (word)(intptr_t)err_buf.data,
        (word)err_buf.len);
    return node;
}
