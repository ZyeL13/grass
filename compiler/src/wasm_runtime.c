/* Grass WebAssembly runtime (v3.29): the runtime half of
 * `grass build --target wasm32` full parity.
 *
 * This file is NOT linked into native programs and is not
 * compiled by grassc at program-build time. It is compiled
 * once, offline, to a freestanding wasm32 module
 * (scripts/build-wasm-runtime.sh, clang --target=wasm32
 * -nostdlib) and the resulting bytes are embedded in grassc
 * as base64 text in compiler/src/wasm_runtime_blob.rs (no
 * tracked file is binary; wasm.rs decodes the exact bytes
 * in a const fn). At program-build time
 * compiler/src/wasm.rs parses that module, tree-shakes it to
 * the entry points the program uses (plus their call graph),
 * remaps function/type/global indices, and merges it with
 * the user functions it encodes itself. No clang, cc or new
 * dependency is needed to build a .wasm on the phone; clang
 * is only needed to regenerate the embedded runtime after
 * editing this file, which the script does deterministically
 * for a given clang version.
 *
 * Value representation (shared with wasm.rs): every Grass
 * value is a pair (word, tag), mirroring the native shape
 * tag. word is the scalar itself (int, bool, f64 bits) or a
 * pointer into linear memory (string, array, map, JSON).
 * tag is -1 for a scalar/string, otherwise the container
 * shape: 0/2 array (scalar/counted children), 1/3 map,
 * >= 4 JSON (5 leaf, 4 + 2*depth branch). The tag is what
 * makes polymorphic clone(x) dispatch exact: a scalar that
 * happens to look like a pointer is never mistaken for a
 * container, because the tag travels with the value through
 * parameters, returns, array elements and map values.
 *
 * Layouts (all fields i64 unless noted; len at offset 0 and
 * shape at offset 8 for every container, so wasm.rs can read
 * a result's tag from its header):
 *   string: i32 byte length, then UTF-8 bytes (no NUL).
 *   array:  [len][shape][cap][(word,tag) * cap]
 *   map:    [len][shape][cap][entries][index]
 *           entries is a separate buffer of
 *           (key string ptr, word, tag) triples in
 *           insertion order; index is a hash index over
 *           entry positions or 0 below 16 entries.
 *   json:   [len][shape][kind][payload][depth][children]
 *           kind 0 null, 1 bool, 2 int, 3 string, 4 array,
 *           5 object, 6 float (native numbering). payload:
 *           int/bool/float-bits value, string pointer, or
 *           the object hash index (0 for small objects).
 *           children: array child pointers, or object
 *           (key string ptr, child ptr) pairs in insertion
 *           order. depth is edges to the deepest leaf.
 *
 * Allocation is a boundary-tag free-list allocator over
 * linear memory (v1.1, section 106): blocks split and
 * coalesce, runtime temporaries are freed and reused, and
 * the host can take an arena watermark and reset to it
 * between frames/calls, so repeated allocation is bounded
 * by the live set plus fragmentation, not by iteration
 * count. Grass values themselves are arena-owned: they
 * stay valid until an arena reset that reclaims them, so
 * a host must copy out anything it keeps across a reset
 * (the ownership contract in section 108). Double-free
 * and foreign pointers are detected and refused. The
 * shadow stack is the first 1 MiB of memory (linker
 * -z stack-size), runtime data follows, then the program's
 * string literals, then the heap (gr_init is called by
 * the generated main wrapper with the heap start).
 *
 * Host contract (imports from module "env", only the ones
 * the merged program actually references):
 *   fatal(ptr, len)          clean fatal message (already
 *                            newline-terminated); the host
 *                            must not return. The Node host
 *                            prints it to stderr, exit 1,
 *                            mirroring native fatals.
 *   print_string(ptr, len)   one line of stdout (host adds
 *                            the newline), for container/JSON
 *                            print.
 *   format_float(f64) -> ptr length-prefixed string with
 *                            the native shortest-round-trip
 *                            float format, allocated by the
 *                            host through the exported
 *                            grass_alloc. Used by
 *                            float_to_string, JSON stringify
 *                            and float container elements:
 *                            exact float formatting is the
 *                            host's job, as print_float
 *                            already was in the core subset.
 *   parse_float(ptr, len) -> f64
 *                            correctly rounded decimal to
 *                            f64 for a validated JSON number
 *                            token (the host's Number());
 *                            overflow yields +/-inf, which
 *                            the parser turns into the
 *                            native out-of-range error.
 *   host_call(op_ptr, op_len, req_ptr, req_len) -> ptr
 *                            host-dependent builtins (args,
 *                            env, files, stdin, clock,
 *                            sleep, exec, HTTP). The request
 *                            is JSON text; the response is a
 *                            length-prefixed JSON text the
 *                            host allocated through
 *                            grass_alloc, parsed here with
 *                            the same JSON parser. Response
 *                            shapes mirror the native result
 *                            values exactly ({"ok": ...} /
 *                            {"error": ...} / {"status": n,
 *                            "body": s}). A malformed or
 *                            wrong-shaped response is a host
 *                            contract violation and a clean
 *                            fatal here, never a guess.
 * The module exports memory, main, and (when the runtime
 * is merged) the memory controls grass_alloc / grass_free /
 * grass_arena_mark / grass_arena_reset / grass_memory_*.
 * grass_alloc may be called from host callbacks and,
 * after main has started, by the host itself; the heap is
 * not initialised before main (or an exported function,
 * section 108) first runs.
 */
#include <stddef.h>
#include <stdint.h>

typedef int64_t word;
typedef uint64_t uword;

#define EXPORT __attribute__((visibility("default")))
#ifdef __wasm__
#define IMPORT(name) \
    __attribute__((import_module("env"), import_name(name)))
#else
/* Native syntax check only (the gcc -fsyntax-only gate over
 * every *_runtime.c): the import attributes and wasm
 * builtins below do not exist off-target. This file is
 * never compiled natively. */
#define IMPORT(name)
#endif

IMPORT("fatal") void host_fatal(const char *ptr, int len);
IMPORT("print_string") void host_print_string(const char *ptr, int len);
IMPORT("format_float") char *host_format_float(double x);
IMPORT("parse_float") double host_parse_float(const char *ptr, int len);
IMPORT("host_call")
char *host_call(const char *op, int op_len, const char *req, int req_len);

/* ---- minimal libc surface (compiler-emitted calls) ---- */

__attribute__((visibility("hidden"))) void *memcpy(void *dst,
                                                    const void *src,
                                                    size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    for (size_t i = 0; i < n; i++) d[i] = s[i];
    return dst;
}

__attribute__((visibility("hidden"))) void *memmove(void *dst,
                                                     const void *src,
                                                     size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d < s) {
        for (size_t i = 0; i < n; i++) d[i] = s[i];
    } else {
        for (size_t i = n; i > 0; i--) d[i - 1] = s[i - 1];
    }
    return dst;
}

__attribute__((visibility("hidden"))) void *memset(void *dst, int c,
                                                    size_t n) {
    unsigned char *d = (unsigned char *)dst;
    for (size_t i = 0; i < n; i++) d[i] = (unsigned char)c;
    return dst;
}

__attribute__((visibility("hidden"))) int memcmp(const void *a,
                                                  const void *b,
                                                  size_t n) {
    const unsigned char *x = (const unsigned char *)a;
    const unsigned char *y = (const unsigned char *)b;
    for (size_t i = 0; i < n; i++) {
        if (x[i] != y[i]) return x[i] < y[i] ? -1 : 1;
    }
    return 0;
}

static size_t cstr_len(const char *s) {
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

static int bytes_eq(const char *a, size_t a_len, const char *b,
                    size_t b_len) {
    return a_len == b_len && memcmp(a, b, a_len) == 0;
}

/* ---- fatal ---- */

/* Clean fatal: message already carries its newline; the
 * host must not return, and if it does we trap rather than
 * continue in a state native would have exited from. */
static void fatal_text(const char *ptr, size_t len) {
    host_fatal(ptr, (int)len);
    __builtin_trap();
}

static void fatal_cstr(const char *message) {
    fatal_text(message, cstr_len(message));
}

static void oom(void) { fatal_cstr("grass: out of memory\n"); }

/* ---- free-list allocator + arena watermarks (v1.1) ----
 * Boundary-tag blocks: 16-byte header (total size, state
 * magic, requested size, reserved), payload, 8-byte footer
 * (total size, magic). Minimum block 32 bytes, 16-byte
 * alignment. Free blocks form an address-ordered doubly
 * linked list through their payload. Allocation is
 * first-fit with splitting; free coalesces with free
 * neighbours, except across an arena watermark, so a
 * reset can always truncate the heap at its mark. */

#define BLOCK_USED 0x47525553u /* GRUS */
#define BLOCK_FREE 0x47524652u /* GRFR */
#define BLOCK_OVERHEAD 24u
#define BLOCK_MIN 32u
#define ARENA_MARKS_MAX 64

static uint32_t heap_base = 0;
static uint32_t heap_frontier = 0;
static uint32_t free_head = 0;
static uint32_t arena_marks[ARENA_MARKS_MAX];
static uint32_t arena_marks_len = 0;
static uint64_t stat_live_bytes = 0;
static uint64_t stat_allocations = 0;
static uint64_t stat_frees = 0;
static uint64_t stat_resets = 0;
static uint32_t stat_high_water = 0;

static uint32_t load_u32(uint32_t at) {
    uint32_t value;
    memcpy(&value, (const void *)(uintptr_t)at, 4);
    return value;
}

static void store_u32(uint32_t at, uint32_t value) {
    memcpy((void *)(uintptr_t)at, &value, 4);
}

static uint32_t block_size(uint32_t block) { return load_u32(block); }

static void block_write(uint32_t block, uint32_t size, uint32_t state,
                        uint32_t requested) {
    store_u32(block, size);
    store_u32(block + 4, state);
    store_u32(block + 8, requested);
    store_u32(block + 12, 0);
    store_u32(block + size - 8, size);
    store_u32(block + size - 4, state);
}

static int block_valid(uint32_t block, uint32_t state) {
    if (block < heap_base || block >= heap_frontier) return 0;
    if (block & 15u) return 0;
    uint32_t size = block_size(block);
    if (size < BLOCK_MIN || (size & 15u)) return 0;
    if (block + size < block || block + size > heap_frontier)
        return 0;
    if (load_u32(block + 4) != state) return 0;
    if (load_u32(block + size - 8) != size) return 0;
    if (load_u32(block + size - 4) != state) return 0;
    return 1;
}

static int is_arena_mark(uint32_t at) {
    for (uint32_t i = 0; i < arena_marks_len; i++)
        if (arena_marks[i] == at) return 1;
    return 0;
}

static void free_list_remove(uint32_t block) {
    uint32_t next = load_u32(block + 16);
    uint32_t prev = load_u32(block + 20);
    if (prev) {
        store_u32(prev + 16, next);
    } else {
        free_head = next;
    }
    if (next) store_u32(next + 20, prev);
}

static void free_list_insert(uint32_t block) {
    uint32_t prev = 0;
    uint32_t cur = free_head;
    while (cur && cur < block) {
        prev = cur;
        cur = load_u32(cur + 16);
    }
    store_u32(block + 16, cur);
    store_u32(block + 20, prev);
    if (prev) {
        store_u32(prev + 16, block);
    } else {
        free_head = block;
    }
    if (cur) store_u32(cur + 20, block);
}

/* Insert a free block, coalescing with free neighbours
 * that are not separated by an arena watermark. */
static void free_block_insert(uint32_t block, uint32_t size) {
    uint32_t next = block + size;
    if (next < heap_frontier && !is_arena_mark(next) &&
        block_valid(next, BLOCK_FREE)) {
        free_list_remove(next);
        size += block_size(next);
    }
    if (block > heap_base && !is_arena_mark(block)) {
        uint32_t prev_size = load_u32(block - 8);
        if (prev_size >= BLOCK_MIN && prev_size <= block - heap_base) {
            uint32_t prev = block - prev_size;
            if (block_valid(prev, BLOCK_FREE) &&
                prev + prev_size == block) {
                free_list_remove(prev);
                size += prev_size;
                block = prev;
            }
        }
    }
    block_write(block, size, BLOCK_FREE, 0);
    free_list_insert(block);
}

EXPORT void gr_init(uint32_t heap_start) {
    if (heap_base) return;
    heap_base = (heap_start + 15u) & ~15u;
    heap_frontier = heap_base;
    stat_high_water = heap_base;
}

static void heap_grow(uint32_t need) {
    uint64_t want_end = (uint64_t)heap_frontier + need;
    if (want_end > 0xffff0000ull) oom();
#ifdef __wasm__
    uint32_t mem_bytes =
        (uint32_t)__builtin_wasm_memory_size(0) * 65536u;
    if (want_end > mem_bytes) {
        uint32_t pages =
            (uint32_t)((want_end - mem_bytes + 65535u) / 65536u);
        if (__builtin_wasm_memory_grow(0, pages) == (uint32_t)-1)
            oom();
    }
#endif
    uint32_t at = heap_frontier;
    heap_frontier = (uint32_t)want_end;
    if (heap_frontier > stat_high_water)
        stat_high_water = heap_frontier;
    free_block_insert(at, need);
}

/* Allocate `size` bytes, 16-aligned, reusing freed blocks
 * before growing memory. Allocation failure (size overflow
 * or the host refusing to grow) is the native clean OOM
 * fatal, not a trap. Exported to the final module as
 * grass_alloc. */
EXPORT void *gr_alloc(uint32_t size) {
    if (!heap_base) oom(); /* host allocated before main ran */
    uint64_t want64 =
        ((uint64_t)size + BLOCK_OVERHEAD + 15u) & ~15ull;
    if (want64 < BLOCK_MIN) want64 = BLOCK_MIN;
    if (want64 > 0xffff0000ull) oom();
    uint32_t want = (uint32_t)want64;
    for (;;) {
        uint32_t cur = free_head;
        while (cur) {
            uint32_t size_here = block_size(cur);
            if (size_here >= want) {
                free_list_remove(cur);
                if (size_here - want >= BLOCK_MIN) {
                    block_write(cur, want, BLOCK_USED, size);
                    free_block_insert(cur + want, size_here - want);
                } else {
                    block_write(cur, size_here, BLOCK_USED, size);
                }
                stat_live_bytes += size;
                stat_allocations++;
                return (void *)(uintptr_t)(cur + 16);
            }
            cur = load_u32(cur + 16);
        }
        uint32_t grow = want < 65536u ? 65536u : want;
        grow = (grow + 15u) & ~15u;
        heap_grow(grow);
    }
}

/* Free a block from gr_alloc. Returns 1 when freed, 0 for
 * NULL, a foreign/literal pointer, or a double-free: the
 * heap is never corrupted by a bad free. */
EXPORT int gr_free(void *ptr) {
    if (!ptr || !heap_base) return 0;
    uint32_t at = (uint32_t)(uintptr_t)ptr;
    if (at < heap_base + 16u || (at & 15u)) return 0;
    uint32_t block = at - 16u;
    if (!block_valid(block, BLOCK_USED)) return 0;
    uint32_t size = block_size(block);
    uint32_t requested = load_u32(block + 8);
    stat_live_bytes -= requested;
    stat_frees++;
    free_block_insert(block, size);
    return 1;
}

static void xfree(void *ptr) { (void)gr_free(ptr); }

/* Arena watermark: the current heap frontier. Allocations
 * after the mark are reclaimed by gr_arena_reset(mark);
 * anything the host or program still references from
 * after the mark must be copied out first. Returns 0 when
 * the mark table is full. */
EXPORT uint32_t gr_arena_mark(void) {
    if (!heap_base) return 0;
    if (!is_arena_mark(heap_frontier)) {
        if (arena_marks_len >= ARENA_MARKS_MAX) return 0;
        arena_marks[arena_marks_len++] = heap_frontier;
    }
    return heap_frontier;
}

/* Reset the arena to a watermark from gr_arena_mark:
 * truncates the heap there and rebuilds the free list
 * from the surviving blocks. Returns 1 on success, 0 for
 * an unknown or stale mark. Repeated resets to the same
 * mark are allowed (the frame-loop pattern). */
EXPORT int gr_arena_reset(uint32_t mark) {
    if (!heap_base || !is_arena_mark(mark)) return 0;
    if (mark < heap_base || mark > heap_frontier) return 0;
    /* Refuse if a surviving block straddles the mark. */
    uint32_t at = heap_base;
    while (at < mark) {
        uint32_t size = block_size(at);
        if (size < BLOCK_MIN || at + size > mark) return 0;
        at += size;
    }
    heap_frontier = mark;
    free_head = 0;
    stat_live_bytes = 0;
    at = heap_base;
    while (at < mark) {
        uint32_t size = block_size(at);
        if (load_u32(at + 4) == BLOCK_FREE) {
            block_write(at, size, BLOCK_FREE, 0);
            free_list_insert(at);
        } else {
            stat_live_bytes += load_u32(at + 8);
        }
        at += size;
    }
    uint32_t kept = 0;
    for (uint32_t i = 0; i < arena_marks_len; i++)
        if (arena_marks[i] <= mark) arena_marks[kept++] = arena_marks[i];
    arena_marks_len = kept;
    stat_resets++;
    return 1;
}

EXPORT uint32_t gr_memory_heap_bytes(void) {
    return heap_base ? heap_frontier - heap_base : 0;
}
EXPORT uint32_t gr_memory_live_bytes(void) {
    return (uint32_t)stat_live_bytes;
}
EXPORT uint32_t gr_memory_free_bytes(void) {
    uint64_t total = 0;
    uint32_t cur = free_head;
    while (cur) {
        total += block_size(cur) - BLOCK_OVERHEAD;
        cur = load_u32(cur + 16);
    }
    return (uint32_t)total;
}
EXPORT uint32_t gr_memory_high_water_bytes(void) {
    return heap_base ? stat_high_water - heap_base : 0;
}
EXPORT uint32_t gr_memory_allocations(void) {
    return (uint32_t)stat_allocations;
}
EXPORT uint32_t gr_memory_frees(void) { return (uint32_t)stat_frees; }
EXPORT uint32_t gr_memory_resets(void) {
    return (uint32_t)stat_resets;
}

static void *xalloc(size_t size) {
    if (size > 0xffff0000u) oom();
    return gr_alloc((uint32_t)size);
}

static void *xalloc_zero(size_t size) {
    void *p = xalloc(size);
    memset(p, 0, size);
    return p;
}

/* ---- Grass strings: i32 length prefix + bytes ---- */

#define STRING_CAP (16u * 1024u * 1024u)

static uint32_t str_len(const char *s) {
    uint32_t len;
    memcpy(&len, s, 4);
    return len;
}

static const char *str_data(const char *s) { return s + 4; }

static char *str_new(const char *data, size_t len) {
    char *s = (char *)xalloc(4 + len);
    uint32_t n = (uint32_t)len;
    memcpy(s, &n, 4);
    if (len) memcpy(s + 4, data, len);
    return s;
}

static char *str_from_cstr(const char *text) {
    return str_new(text, cstr_len(text));
}

static char *str_copy(const char *s) {
    return str_new(str_data(s), str_len(s));
}

static int str_eq_bytes(const char *s, const char *data, size_t len) {
    return bytes_eq(str_data(s), str_len(s), data, len);
}

/* ---- growable byte buffer (builder) ---- */

struct buf {
    char *data;
    size_t len;
    size_t cap;
};

static void buf_reserve(struct buf *b, size_t extra) {
    if (b->len + extra <= b->cap) return;
    size_t cap = b->cap ? b->cap : 64;
    while (cap < b->len + extra) {
        if (cap > (size_t)1 << 30) oom();
        cap *= 2;
    }
    char *grown = (char *)xalloc(cap);
    if (b->len) memcpy(grown, b->data, b->len);
    xfree(b->data);
    b->data = grown;
    b->cap = cap;
}

static void buf_push(struct buf *b, const char *bytes, size_t n) {
    buf_reserve(b, n);
    if (n) memcpy(b->data + b->len, bytes, n);
    b->len += n;
}

static void buf_putc(struct buf *b, char c) { buf_push(b, &c, 1); }

static void buf_free(struct buf *b) {
    xfree(b->data);
    b->data = NULL;
    b->len = 0;
    b->cap = 0;
}

static char *buf_into_string(struct buf *b) {
    char *result = str_new(b->data ? b->data : "", b->len);
    buf_free(b);
    return result;
}

static void buf_puts(struct buf *b, const char *s) {
    buf_push(b, s, cstr_len(s));
}

static void buf_put_str(struct buf *b, const char *s) {
    buf_push(b, str_data(s), str_len(s));
}

/* Decimal i64 into a buffer (i64::MIN included: magnitude
 * taken unsigned). */
static void buf_put_int(struct buf *b, word value) {
    char tmp[24];
    size_t n = 0;
    uword mag = value < 0 ? (uword)(-(value + 1)) + 1 : (uword)value;
    do {
        tmp[n++] = (char)('0' + (int)(mag % 10));
        mag /= 10;
    } while (mag);
    if (value < 0) buf_putc(b, '-');
    while (n) buf_putc(b, tmp[--n]);
}

static void buf_put_uint(struct buf *b, uword value) {
    char tmp[24];
    size_t n = 0;
    do {
        tmp[n++] = (char)('0' + (int)(value % 10));
        value /= 10;
    } while (value);
    while (n) buf_putc(b, tmp[--n]);
}

/* Fatal with a built message (dynamic parts: key, index,
 * parse position, expect_ok context). */
static void fatal_buf(struct buf *b) { fatal_text(b->data, b->len); }

/* JSON-escape a Grass string into a builder, quotes
 * included: the json_stringify rule (native write_escaped):
 * quote, backslash, \b \f \n \r \t, other control bytes as
 * \u00xx lowercase, everything else raw UTF-8. */
static void buf_put_json_escaped(struct buf *b, const char *data,
                                 size_t len) {
    static const char hex[] = "0123456789abcdef";
    buf_putc(b, '"');
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)data[i];
        switch (c) {
            case '"': buf_push(b, "\\\"", 2); break;
            case '\\': buf_push(b, "\\\\", 2); break;
            case '\b': buf_push(b, "\\b", 2); break;
            case '\f': buf_push(b, "\\f", 2); break;
            case '\n': buf_push(b, "\\n", 2); break;
            case '\r': buf_push(b, "\\r", 2); break;
            case '\t': buf_push(b, "\\t", 2); break;
            default:
                if (c < 0x20) {
                    char tmp[6] = {'\\', 'u', '0', '0',
                                   hex[c >> 4], hex[c & 15]};
                    buf_push(b, tmp, 6);
                } else {
                    buf_putc(b, (char)c);
                }
        }
    }
    buf_putc(b, '"');
}

/* ---- hash index over insertion-ordered entries ----
 * One allocation: header + slots. Slots hold the entry
 * position + 1 and the key hash. The seed is fixed (the
 * module's output must be deterministic; native seeds from
 * /dev/urandom). Stated bound: a crafted key set can
 * degrade lookups toward quadratic, where native's seeded
 * index resists precomputation; correctness and insertion
 * order are unaffected either way. */

#define INDEX_THRESHOLD 16

struct index_slot {
    uint64_t hash;
    word entry; /* entry position + 1; 0 = empty */
};
struct index {
    word cap;
    word count;
    struct index_slot slots[];
};

static uint64_t mix64(uint64_t x) {
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return x;
}

static uint64_t hash_key(const char *data, size_t len) {
    uint64_t h = 1469598103934665603ULL ^ (uint64_t)len;
    for (size_t i = 0; i < len; i++) {
        h ^= (unsigned char)data[i];
        h *= 1099511628211ULL;
    }
    return mix64(h);
}

/* Keys live at base[stride * i] as Grass string pointers. */
static word index_lookup(const struct index *idx, const word *base,
                         word stride, const char *key_data,
                         size_t key_len, uint64_t hash) {
    size_t i = (size_t)hash & (size_t)(idx->cap - 1);
    while (idx->slots[i].entry) {
        word entry = idx->slots[i].entry - 1;
        if (idx->slots[i].hash == hash) {
            const char *candidate =
                (const char *)(uintptr_t)base[stride * entry];
            if (str_eq_bytes(candidate, key_data, key_len))
                return entry;
        }
        i = (i + 1) & (size_t)(idx->cap - 1);
    }
    return -1;
}

static struct index *index_alloc(word cap) {
    struct index *idx = (struct index *)xalloc_zero(
        sizeof(struct index) + (size_t)cap * sizeof(struct index_slot));
    idx->cap = cap;
    idx->count = 0;
    return idx;
}

static struct index *index_insert(struct index *idx, uint64_t hash,
                                  word entry) {
    if ((idx->count + 1) * 10 > idx->cap * 7) {
        struct index *grown = index_alloc(idx->cap * 2);
        for (word i = 0; i < idx->cap; i++) {
            if (!idx->slots[i].entry) continue;
            size_t j = (size_t)idx->slots[i].hash &
                       (size_t)(grown->cap - 1);
            while (grown->slots[j].entry)
                j = (j + 1) & (size_t)(grown->cap - 1);
            grown->slots[j] = idx->slots[i];
        }
        grown->count = idx->count;
        xfree(idx);
        idx = grown;
    }
    size_t i = (size_t)hash & (size_t)(idx->cap - 1);
    while (idx->slots[i].entry) i = (i + 1) & (size_t)(idx->cap - 1);
    idx->slots[i].hash = hash;
    idx->slots[i].entry = entry + 1;
    idx->count++;
    return idx;
}

static struct index *index_build(const word *base, word stride,
                                 word count) {
    word cap = 32;
    while (count * 10 > cap * 7) cap *= 2;
    struct index *idx = index_alloc(cap);
    for (word i = 0; i < count; i++) {
        const char *key = (const char *)(uintptr_t)base[stride * i];
        idx = index_insert(
            idx, hash_key(str_data(key), str_len(key)), i);
    }
    return idx;
}

/* Find a key in insertion-ordered entries, through the
 * index when present, else a linear scan (small only). */
static word entries_find(const struct index *idx, const word *base,
                         word stride, word count,
                         const char *key_data, size_t key_len) {
    if (idx) {
        return index_lookup(idx, base, stride, key_data, key_len,
                            hash_key(key_data, key_len));
    }
    for (word i = 0; i < count; i++) {
        const char *candidate =
            (const char *)(uintptr_t)base[stride * i];
        if (str_eq_bytes(candidate, key_data, key_len)) return i;
    }
    return -1;
}

/* ---- arrays ----
 * [len][shape][cap][(word,tag) * cap]. push is functional
 * (a grown copy, spare capacity like native CP4); index
 * assignment mutates in place, aliases see it. */

struct array {
    word len;
    word shape;
    word cap;
    word elems[]; /* (word, tag) pairs */
};

static struct array *array_alloc(word len, word cap, word shape) {
    if (cap < len) cap = len;
    struct array *a = (struct array *)xalloc(
        sizeof(struct array) + (size_t)cap * 2 * sizeof(word));
    a->len = len;
    a->shape = shape;
    a->cap = cap;
    return a;
}

EXPORT struct array *gr_array_new(word len) {
    /* Shape starts scalar; gr_array_set raises it when a
     * counted element lands (the literal's element tag is
     * only known at runtime for polymorphic elements). */
    return array_alloc(len, len, 0);
}

EXPORT void gr_array_set(struct array *a, word index, word value,
                         word tag) {
    a->elems[2 * index] = value;
    a->elems[2 * index + 1] = tag;
    if (tag >= 0) a->shape = 2;
}

/* Tag of the most recent gr_array_get / gr_map_get result.
 * The pair return travels as (word result, gr_last_tag())
 * because the C ABI returns structs through a hidden
 * pointer; single-threaded, read immediately by wasm.rs. */
static word last_tag = -1;
EXPORT word gr_last_tag(void) { return last_tag; }

/* Index assignment: bounds-checked, in place. */
EXPORT void gr_array_assign(struct array *a, word index, word value,
                            word tag) {
    if (index < 0 || index >= a->len) {
        struct buf b = {0};
        buf_puts(&b, "grass: index ");
        buf_put_int(&b, index);
        buf_puts(&b, " out of bounds (array length ");
        buf_put_int(&b, a->len);
        buf_puts(&b, ")\n");
        fatal_buf(&b);
    }
    gr_array_set(a, index, value, tag);
}

EXPORT word gr_array_get(struct array *a, word index) {
    if (index < 0 || index >= a->len) {
        struct buf b = {0};
        buf_puts(&b, "grass: index ");
        buf_put_int(&b, index);
        buf_puts(&b, " out of bounds (array length ");
        buf_put_int(&b, a->len);
        buf_puts(&b, ")\n");
        fatal_buf(&b);
    }
    last_tag = a->elems[2 * index + 1];
    return a->elems[2 * index];
}

EXPORT struct array *gr_array_push(struct array *a, word value,
                                   word tag) {
    word cap = a->cap;
    if (cap < a->len + 1) cap = cap ? cap * 2 : 4;
    if (cap < a->len + 1) cap = a->len + 1;
    word shape = (a->shape >= 2 || tag >= 0) ? 2 : 0;
    struct array *copy = array_alloc(a->len + 1, cap, shape);
    if (a->len)
        memcpy(copy->elems, a->elems,
               (size_t)a->len * 2 * sizeof(word));
    copy->elems[2 * a->len] = value;
    copy->elems[2 * a->len + 1] = tag;
    return copy;
}

/* ---- maps ----
 * [len][shape][cap][entries][index]; entries are
 * (key, word, tag) triples in insertion order. Insert
 * appends, update keeps position, del removes in place
 * shifting the rest (the live for-walk rule: deleting the
 * current key skips the next, inserts are visited). */

struct map {
    word len;
    word shape;
    word cap;
    word *entries;
    struct index *index;
};

EXPORT struct map *gr_map_new(void) {
    struct map *m = (struct map *)xalloc(sizeof(struct map));
    m->len = 0;
    m->shape = 1;
    m->cap = 0;
    m->entries = NULL;
    m->index = NULL;
    return m;
}

static word map_find(struct map *m, const char *key) {
    return entries_find(m->index, m->entries, 3, m->len,
                        str_data(key), str_len(key));
}

EXPORT void gr_map_put(struct map *m, const char *key, word value,
                       word tag) {
    if (tag >= 0) m->shape = 3;
    word at = map_find(m, key);
    if (at >= 0) {
        m->entries[3 * at + 1] = value;
        m->entries[3 * at + 2] = tag;
        return;
    }
    if (m->len == m->cap) {
        word cap = m->cap ? m->cap * 2 : 8;
        word *entries =
            (word *)xalloc((size_t)cap * 3 * sizeof(word));
        if (m->len)
            memcpy(entries, m->entries,
                   (size_t)m->len * 3 * sizeof(word));
        xfree(m->entries);
        m->entries = entries;
        m->cap = cap;
    }
    word entry = m->len;
    m->entries[3 * entry] = (word)(uintptr_t)str_copy(key);
    m->entries[3 * entry + 1] = value;
    m->entries[3 * entry + 2] = tag;
    m->len++;
    if (m->index) {
        m->index = index_insert(
            m->index, hash_key(str_data(key), str_len(key)), entry);
    } else if (m->len >= INDEX_THRESHOLD) {
        m->index = index_build(m->entries, 3, m->len);
    }
}

EXPORT word gr_map_get(struct map *m, const char *key) {
    word at = map_find(m, key);
    if (at < 0) {
        struct buf b = {0};
        buf_puts(&b, "grass: key not found: \"");
        buf_put_str(&b, key);
        buf_puts(&b, "\"\n");
        fatal_buf(&b);
    }
    last_tag = m->entries[3 * at + 2];
    return m->entries[3 * at + 1];
}

EXPORT word gr_map_has(struct map *m, const char *key) {
    return map_find(m, key) >= 0 ? 1 : 0;
}

EXPORT word gr_map_del(struct map *m, const char *key) {
    word at = map_find(m, key);
    if (at < 0) return 0;
    for (word i = at + 1; i < m->len; i++) {
        m->entries[3 * (i - 1)] = m->entries[3 * i];
        m->entries[3 * (i - 1) + 1] = m->entries[3 * i + 1];
        m->entries[3 * (i - 1) + 2] = m->entries[3 * i + 2];
    }
    m->len--;
    /* Positions shifted: rebuild the index, or drop it
     * below the threshold (the native rule). */
    {
        struct index *old = m->index;
        m->index = m->len >= INDEX_THRESHOLD
                       ? index_build(m->entries, 3, m->len)
                       : NULL;
        xfree(old);
    }
    return 1;
}

/* Key at a position, for the live for-walk. The key string
 * is never freed, so the loop variable stays valid even
 * when the entry is deleted during the walk (native interns
 * it for the same reason). */
EXPORT const char *gr_map_key_at(struct map *m, word index) {
    return (const char *)(uintptr_t)m->entries[3 * index];
}

/* ---- JSON nodes (layout in the header) ---- */

enum {
    JK_NULL = 0,
    JK_BOOL = 1,
    JK_INT = 2,
    JK_STRING = 3,
    JK_ARRAY = 4,
    JK_OBJECT = 5,
    JK_FLOAT = 6
};

#define JSON_MAX_DEPTH 128

struct json {
    word len;
    word shape;
    word kind;
    word payload;
    word depth;
    word children[];
};

static struct json *json_new(word kind, word len, word payload,
                             word depth, word child_words) {
    struct json *node = (struct json *)xalloc(
        sizeof(struct json) + (size_t)child_words * sizeof(word));
    node->len = len;
    node->kind = kind;
    node->payload = payload;
    node->depth = depth;
    node->shape = (kind == JK_ARRAY || kind == JK_OBJECT)
                      ? 4 + 2 * depth
                      : 5;
    return node;
}

static const char *json_kind_name(word kind) {
    switch (kind) {
        case JK_NULL: return "null";
        case JK_BOOL: return "bool";
        case JK_INT: return "int";
        case JK_STRING: return "string";
        case JK_ARRAY: return "array";
        case JK_FLOAT: return "float";
        default: return "object";
    }
}

static void json_wrong_kind(const char *op, const char *want,
                            struct json *node) {
    struct buf b = {0};
    buf_puts(&b, "grass: ");
    buf_puts(&b, op);
    buf_puts(&b, " needs ");
    buf_puts(&b, want);
    buf_puts(&b, " (found ");
    buf_puts(&b, json_kind_name(node->kind));
    buf_puts(&b, ")\n");
    fatal_buf(&b);
}

static word json_obj_find(struct json *node, const char *key_data,
                          size_t key_len) {
    return entries_find(
        (struct index *)(uintptr_t)node->payload, node->children, 2,
        node->len, key_data, key_len);
}

/* ---- clone ----
 * Deep copy with sharing preserved by memo, across arrays,
 * maps and JSON in one table (a JSON value shared by two
 * array parents stays shared). Scalars/strings return
 * as-is: the tag decides, never the word's bit pattern.
 * Depth is capped where the shadow stack would otherwise
 * be the limit: native recurses on its 64 MiB thread stack;
 * here 8192 nesting levels is the stated bound, past it
 * the native recursion message, never silent corruption. */

#define CLONE_MAX_DEPTH 8192

struct memo_entry {
    void *from;
    void *to;
};
struct memo {
    struct memo_entry *entries;
    size_t cap;
    size_t count;
};

static void *memo_find(struct memo *memo, void *from) {
    size_t i = (size_t)mix64((uint64_t)(uintptr_t)from) &
               (memo->cap - 1);
    while (memo->entries[i].from) {
        if (memo->entries[i].from == from)
            return memo->entries[i].to;
        i = (i + 1) & (memo->cap - 1);
    }
    return NULL;
}

static void memo_insert(struct memo *memo, void *from, void *to) {
    if ((memo->count + 1) * 10 > memo->cap * 7) {
        size_t cap = memo->cap * 2;
        struct memo_entry *entries =
            (struct memo_entry *)xalloc_zero(
                cap * sizeof(struct memo_entry));
        for (size_t i = 0; i < memo->cap; i++) {
            if (!memo->entries[i].from) continue;
            size_t j = (size_t)mix64(
                           (uint64_t)(uintptr_t)memo->entries[i].from) &
                       (cap - 1);
            while (entries[j].from) j = (j + 1) & (cap - 1);
            entries[j] = memo->entries[i];
        }
        xfree(memo->entries);
        memo->entries = entries;
        memo->cap = cap;
    }
    size_t i = (size_t)mix64((uint64_t)(uintptr_t)from) &
               (memo->cap - 1);
    while (memo->entries[i].from) i = (i + 1) & (memo->cap - 1);
    memo->entries[i].from = from;
    memo->entries[i].to = to;
    memo->count++;
}

static void *clone_block(struct memo *memo, void *ptr, int depth) {
    if (depth > CLONE_MAX_DEPTH)
        fatal_cstr("grass: recursion too deep (stack budget "
                   "exceeded; split the recursion or use a loop)\n");
    void *seen = memo_find(memo, ptr);
    if (seen) return seen;
    word shape = ((word *)ptr)[1];
    if (shape >= 4) {
        struct json *node = (struct json *)ptr;
        if (node->kind == JK_STRING) {
            struct json *copy = json_new(
                JK_STRING, node->len,
                (word)(uintptr_t)str_copy(
                    (const char *)(uintptr_t)node->payload),
                0, 0);
            memo_insert(memo, ptr, copy);
            return copy;
        }
        if (node->kind != JK_ARRAY && node->kind != JK_OBJECT) {
            struct json *copy =
                json_new(node->kind, node->len, node->payload, 0, 0);
            memo_insert(memo, ptr, copy);
            return copy;
        }
        int is_object = node->kind == JK_OBJECT;
        struct json *copy = json_new(
            node->kind, node->len, 0, node->depth,
            is_object ? 2 * node->len : node->len);
        memo_insert(memo, ptr, copy);
        for (word i = 0; i < node->len; i++) {
            if (is_object) {
                const char *key =
                    (const char *)(uintptr_t)node->children[2 * i];
                copy->children[2 * i] =
                    (word)(uintptr_t)str_copy(key);
                copy->children[2 * i + 1] = (word)(uintptr_t)clone_block(
                    memo,
                    (void *)(uintptr_t)node->children[2 * i + 1],
                    depth + 1);
            } else {
                copy->children[i] = (word)(uintptr_t)clone_block(
                    memo, (void *)(uintptr_t)node->children[i],
                    depth + 1);
            }
        }
        if (is_object && node->len >= INDEX_THRESHOLD)
            copy->payload = (word)(uintptr_t)index_build(
                copy->children, 2, node->len);
        return copy;
    }
    if ((shape & 1) == 0) {
        struct array *a = (struct array *)ptr;
        struct array *copy = array_alloc(a->len, a->cap, a->shape);
        memo_insert(memo, ptr, copy);
        for (word i = 0; i < a->len; i++) {
            word child = a->elems[2 * i];
            word tag = a->elems[2 * i + 1];
            if (tag >= 0)
                child = (word)(uintptr_t)clone_block(
                    memo, (void *)(uintptr_t)child, depth + 1);
            copy->elems[2 * i] = child;
            copy->elems[2 * i + 1] = tag;
        }
        return copy;
    }
    struct map *m = (struct map *)ptr;
    struct map *copy = gr_map_new();
    copy->len = m->len;
    copy->shape = m->shape;
    copy->cap = m->cap;
    copy->entries =
        (word *)xalloc((size_t)(m->cap ? m->cap : 1) * 3 *
                       sizeof(word));
    memo_insert(memo, ptr, copy);
    for (word i = 0; i < m->len; i++) {
        const char *key =
            (const char *)(uintptr_t)m->entries[3 * i];
        word child = m->entries[3 * i + 1];
        word tag = m->entries[3 * i + 2];
        if (tag >= 0)
            child = (word)(uintptr_t)clone_block(
                memo, (void *)(uintptr_t)child, depth + 1);
        copy->entries[3 * i] = (word)(uintptr_t)str_copy(key);
        copy->entries[3 * i + 1] = child;
        copy->entries[3 * i + 2] = tag;
    }
    if (m->len >= INDEX_THRESHOLD)
        copy->index = index_build(copy->entries, 3, m->len);
    return copy;
}

EXPORT word gr_clone(word value, word tag) {
    if (tag < 0) return value;
    struct memo memo;
    memo.cap = 64;
    memo.count = 0;
    memo.entries = (struct memo_entry *)xalloc_zero(
        memo.cap * sizeof(struct memo_entry));
    void *copy = clone_block(&memo, (void *)(uintptr_t)value, 0);
    xfree(memo.entries);
    return (word)(uintptr_t)copy;
}

/* ---- string builtins (native caps and fatals) ---- */

/* First occurrence of needle in haystack, or -1. Empty
 * needle matches at 0 (strstr semantics). */
static word find_bytes(const char *hay, size_t hay_len,
                       const char *needle, size_t needle_len,
                       size_t from) {
    if (needle_len == 0) return (word)from;
    if (needle_len > hay_len) return -1;
    for (size_t i = from; i + needle_len <= hay_len; i++) {
        if (memcmp(hay + i, needle, needle_len) == 0)
            return (word)i;
    }
    return -1;
}

EXPORT char *gr_concat(const char *a, const char *b) {
    size_t len_a = str_len(a), len_b = str_len(b);
    if (len_a > STRING_CAP || len_b > STRING_CAP - len_a)
        fatal_cstr("grass: concat result too large (limit 16 MiB)\n");
    char *joined = (char *)xalloc(4 + len_a + len_b);
    uint32_t total = (uint32_t)(len_a + len_b);
    memcpy(joined, &total, 4);
    memcpy(joined + 4, str_data(a), len_a);
    memcpy(joined + 4 + len_a, str_data(b), len_b);
    return joined;
}

EXPORT word gr_contains(const char *a, const char *b) {
    return find_bytes(str_data(a), str_len(a), str_data(b),
                      str_len(b), 0) >= 0
               ? 1
               : 0;
}

EXPORT word gr_starts_with(const char *a, const char *b) {
    size_t len_b = str_len(b);
    return len_b <= str_len(a) &&
                   memcmp(str_data(a), str_data(b), len_b) == 0
               ? 1
               : 0;
}

EXPORT word gr_str_eq(const char *a, const char *b) {
    return bytes_eq(str_data(a), str_len(a), str_data(b),
                    str_len(b))
               ? 1
               : 0;
}

static int is_space_byte(char c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' ||
           c == '\v' || c == '\f';
}

EXPORT char *gr_trim(const char *text) {
    const char *data = str_data(text);
    size_t len = str_len(text);
    size_t lo = 0, hi = len;
    while (lo < hi && is_space_byte(data[lo])) lo++;
    while (hi > lo && is_space_byte(data[hi - 1])) hi--;
    if (hi - lo > STRING_CAP)
        fatal_cstr("grass: trim result too large (limit 16 MiB)\n");
    return str_new(data + lo, hi - lo);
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

EXPORT word gr_rng_seed(word seed) {
    word previous = (word)rng_state;
    rng_state = (uint64_t)seed;
    return previous;
}

EXPORT word gr_rng_next(void) { return (word)rng_draw(); }

EXPORT word gr_rng_range(word bound) {
    if (bound <= 0)
        fatal_cstr("grass: rng_range bound must be positive\n");
    uint64_t n = (uint64_t)bound;
    uint64_t threshold = (uint64_t)(-n) % n;
    for (;;) {
        uint64_t draw = rng_draw();
        if (draw >= threshold) return (word)(draw % n);
    }
}

EXPORT word gr_rng_float(void) {
    double value = (double)(rng_draw() >> 11) * (1.0 / 9007199254740992.0);
    word bits;
    memcpy(&bits, &value, sizeof(bits));
    return bits;
}

EXPORT char *gr_to_string(word value) {
    struct buf b = {0};
    buf_put_int(&b, value);
    return buf_into_string(&b);
}

EXPORT char *gr_float_to_string(word bits) {
    double x;
    memcpy(&x, &bits, 8);
    /* The host returns a length-prefixed string allocated
     * through grass_alloc: exactly our string shape. */
    return host_format_float(x);
}

EXPORT char *gr_substring(const char *text, word start, word end) {
    size_t len = str_len(text);
    size_t lo = start < 0 ? 0
                : (uword)start > len ? len
                                     : (size_t)start;
    size_t hi = end < 0 ? 0 : (uword)end > len ? len : (size_t)end;
    if (lo >= hi) return str_new("", 0);
    if (hi - lo > STRING_CAP)
        fatal_cstr(
            "grass: substring result too large (limit 16 MiB)\n");
    const char *data = str_data(text);
    if ((lo < len && ((unsigned char)data[lo] & 0xc0) == 0x80) ||
        (hi < len && ((unsigned char)data[hi] & 0xc0) == 0x80))
        fatal_cstr(
            "grass: substring would split a UTF-8 character\n");
    return str_new(data + lo, hi - lo);
}

EXPORT char *gr_replace(const char *text, const char *from,
                        const char *to) {
    const char *data = str_data(text);
    size_t len = str_len(text);
    size_t from_len = str_len(from);
    size_t to_len = str_len(to);
    if (from_len == 0)
        fatal_cstr(
            "grass: replace search string must not be empty\n");
    size_t count = 0;
    size_t at = 0;
    for (;;) {
        word hit = find_bytes(data, len, str_data(from), from_len, at);
        if (hit < 0) break;
        count++;
        at = (size_t)hit + from_len;
    }
    if (count == 0) {
        if (len > STRING_CAP)
            fatal_cstr(
                "grass: replace result too large (limit 16 MiB)\n");
        return str_copy(text);
    }
    size_t base = len - count * from_len;
    if (base > STRING_CAP ||
        (to_len > 0 && count > (STRING_CAP - base) / to_len))
        fatal_cstr(
            "grass: replace result too large (limit 16 MiB)\n");
    struct buf b = {0};
    size_t start = 0;
    for (;;) {
        word hit =
            find_bytes(data, len, str_data(from), from_len, start);
        if (hit < 0) break;
        buf_push(&b, data + start, (size_t)hit - start);
        buf_push(&b, str_data(to), to_len);
        start = (size_t)hit + from_len;
    }
    buf_push(&b, data + start, len - start);
    return buf_into_string(&b);
}

#define SPLIT_CAP 1000000u

EXPORT struct array *gr_split(const char *text, const char *sep) {
    const char *data = str_data(text);
    size_t len = str_len(text);
    size_t sep_len = str_len(sep);
    if (sep_len == 0)
        fatal_cstr("grass: split separator must not be empty\n");
    size_t count = 1;
    size_t at = 0;
    for (;;) {
        word hit = find_bytes(data, len, str_data(sep), sep_len, at);
        if (hit < 0) break;
        count++;
        if (count > SPLIT_CAP)
            fatal_cstr("grass: split result too large "
                       "(limit 1000000 pieces)\n");
        at = (size_t)hit + sep_len;
    }
    struct array *result = array_alloc((word)count, (word)count, 0);
    size_t start = 0;
    for (size_t i = 0; i < count; i++) {
        word hit =
            find_bytes(data, len, str_data(sep), sep_len, start);
        size_t piece_len =
            hit >= 0 ? (size_t)hit - start : len - start;
        if (piece_len > STRING_CAP)
            fatal_cstr(
                "grass: split result too large (limit 16 MiB)\n");
        result->elems[2 * i] =
            (word)(uintptr_t)str_new(data + start, piece_len);
        result->elems[2 * i + 1] = -1;
        if (hit >= 0) start = (size_t)hit + sep_len;
    }
    return result;
}

EXPORT char *gr_join(struct array *parts, const char *sep) {
    size_t sep_len = str_len(sep);
    size_t total = 0;
    for (word i = 0; i < parts->len; i++) {
        const char *piece =
            (const char *)(uintptr_t)parts->elems[2 * i];
        size_t add =
            str_len(piece) + (i + 1 < parts->len ? sep_len : 0);
        if (total > STRING_CAP || add > STRING_CAP - total)
            fatal_cstr("grass: join result too large (limit 16 MiB)\n");
        total += add;
    }
    struct buf b = {0};
    for (word i = 0; i < parts->len; i++) {
        const char *piece =
            (const char *)(uintptr_t)parts->elems[2 * i];
        buf_put_str(&b, piece);
        if (i + 1 < parts->len)
            buf_push(&b, str_data(sep), sep_len);
    }
    return buf_into_string(&b);
}

EXPORT char *gr_path_join(const char *a, const char *b) {
    size_t len_a = str_len(a), len_b = str_len(b);
    if ((len_b > 0 && str_data(b)[0] == '/') || len_a == 0) {
        if (len_b > STRING_CAP)
            fatal_cstr(
                "grass: path_join result too large (limit 16 MiB)\n");
        return str_copy(b);
    }
    if (len_b == 0) {
        if (len_a > STRING_CAP)
            fatal_cstr(
                "grass: path_join result too large (limit 16 MiB)\n");
        return str_copy(a);
    }
    while (len_a > 0 && str_data(a)[len_a - 1] == '/') len_a--;
    if (len_a >= STRING_CAP || len_b > STRING_CAP - len_a - 1)
        fatal_cstr(
            "grass: path_join result too large (limit 16 MiB)\n");
    struct buf buf = {0};
    buf_push(&buf, str_data(a), len_a);
    buf_putc(&buf, '/');
    buf_push(&buf, str_data(b), len_b);
    return str_new(buf.data, buf.len);
}

/* ---- JSON result construction helpers ---- */

static struct json *json_leaf(word kind, word payload, word len) {
    return json_new(kind, len, payload, 0, 0);
}

static struct json *result_error(const char *message) {
    struct json *node = json_new(JK_OBJECT, 1, 0, 1, 2);
    node->children[0] = (word)(uintptr_t)str_from_cstr("error");
    node->children[1] = (word)(uintptr_t)json_leaf(
        JK_STRING, (word)(uintptr_t)str_from_cstr(message),
        (word)cstr_len(message));
    return node;
}

static struct json *result_ok_leaf(const char *second_key,
                                   struct json *second_leaf) {
    word entries = second_key ? 2 : 1;
    struct json *node =
        json_new(JK_OBJECT, entries, 0, 1, 2 * entries);
    node->children[0] = (word)(uintptr_t)str_from_cstr("ok");
    node->children[1] =
        (word)(uintptr_t)json_leaf(JK_BOOL, 1, 0);
    if (second_key) {
        node->children[2] =
            (word)(uintptr_t)str_from_cstr(second_key);
        node->children[3] = (word)(uintptr_t)second_leaf;
    }
    return node;
}

/* to_int: optional surrounding whitespace, optional sign,
 * digits only, 64-bit range; error value otherwise. */
EXPORT struct json *gr_to_int(const char *text) {
    const char *data = str_data(text);
    size_t len = str_len(text);
    size_t i = 0;
    while (i < len && is_space_byte(data[i])) i++;
    int negative = 0;
    if (i < len && (data[i] == '+' || data[i] == '-')) {
        negative = data[i] == '-';
        i++;
    }
    if (i >= len || data[i] < '0' || data[i] > '9')
        return result_error("to_int failed: not an integer");
    uword limit = negative ? 9223372036854775808ull
                           : 9223372036854775807ull;
    uword magnitude = 0;
    for (; i < len && data[i] >= '0' && data[i] <= '9'; i++) {
        unsigned digit = (unsigned)(data[i] - '0');
        if (magnitude > (limit - digit) / 10)
            return result_error("to_int failed: out of range");
        magnitude = magnitude * 10 + digit;
    }
    while (i < len && is_space_byte(data[i])) i++;
    if (i != len)
        return result_error("to_int failed: not an integer");
    word value;
    if (negative)
        value = magnitude == 9223372036854775808ull
                    ? INT64_MIN
                    : -(word)magnitude;
    else
        value = (word)magnitude;
    return result_ok_leaf("value", json_leaf(JK_INT, value, 0));
}

/* format_ms: epoch ms as ISO-8601 UTC, proleptic Gregorian,
 * year 0000..=9999 or the native clean fatal. */
EXPORT char *gr_format_ms(word ms) {
    word days = ms / 86400000;
    word rem = ms % 86400000;
    if (rem < 0) {
        rem += 86400000;
        days -= 1;
    }
    word z = days + 719468;
    word era = (z >= 0 ? z : z - 146096) / 146097;
    word doe = z - era * 146097;
    word yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    word year = yoe + era * 400;
    word doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    word mp = (5 * doy + 2) / 153;
    word day = doy - (153 * mp + 2) / 5 + 1;
    word month = mp + (mp < 10 ? 3 : -9);
    if (month <= 2) year += 1;
    if (year < 0 || year > 9999)
        fatal_cstr("grass: format_ms out of range "
                   "(year 0000-9999)\n");
    char out[32];
    size_t n = 0;
    struct {
        word value;
        int width;
    } fields[7] = {{year, 4},
                   {month, 2},
                   {day, 2},
                   {rem / 3600000, 2},
                   {(rem / 60000) % 60, 2},
                   {(rem / 1000) % 60, 2},
                   {rem % 1000, 3}};
    const char seps[7] = {'-', '-', 'T', ':', ':', '.', 'Z'};
    for (int f = 0; f < 7; f++) {
        char digits[8];
        int d = 0;
        word v = fields[f].value;
        do {
            digits[d++] = (char)('0' + (int)(v % 10));
            v /= 10;
        } while (v);
        while (d < fields[f].width) digits[d++] = '0';
        while (d) out[n++] = digits[--d];
        out[n++] = seps[f];
    }
    return str_new(out, n);
}

/* ---- JSON parser ----
 * Mirrors json_runtime.c: depth cap 128, int vs float kinds
 * distinct, duplicate keys last-wins at first position,
 * \u with surrogate pairs, \u0000 rejected, raw strings
 * strict UTF-8, beyond-i64 / float-overflow / malformed are
 * clean fatals with the byte position. Float tokens are
 * converted by the host (parse_float, correctly rounded). */

struct parser {
    const unsigned char *s;
    size_t pos;
    size_t len;
    const char *error;
    size_t error_pos;
};

static int parse_fail(struct parser *p, const char *msg) {
    if (!p->error) {
        p->error = msg;
        p->error_pos = p->pos;
    }
    return 0;
}

static void skip_ws(struct parser *p) {
    while (p->pos < p->len) {
        unsigned char c = p->s[p->pos];
        if (c == ' ' || c == '\t' || c == '\n' || c == '\r')
            p->pos++;
        else
            break;
    }
}

static int consume_lit(struct parser *p, const char *literal) {
    size_t n = cstr_len(literal);
    if (p->pos + n <= p->len &&
        memcmp(p->s + p->pos, literal, n) == 0) {
        p->pos += n;
        return 1;
    }
    return 0;
}

static int hex_digit(unsigned char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static int parse_hex4(struct parser *p, unsigned *out) {
    if (p->pos + 4 > p->len)
        return parse_fail(p, "invalid unicode escape");
    unsigned v = 0;
    for (int i = 0; i < 4; i++) {
        int d = hex_digit(p->s[p->pos + i]);
        if (d < 0) return parse_fail(p, "invalid unicode escape");
        v = v * 16 + (unsigned)d;
    }
    p->pos += 4;
    *out = v;
    return 1;
}

static void buf_put_utf8(struct buf *b, unsigned cp) {
    char tmp[4];
    int n;
    if (cp < 0x80) {
        tmp[0] = (char)cp; n = 1;
    } else if (cp < 0x800) {
        tmp[0] = (char)(0xC0 | (cp >> 6));
        tmp[1] = (char)(0x80 | (cp & 0x3F)); n = 2;
    } else if (cp < 0x10000) {
        tmp[0] = (char)(0xE0 | (cp >> 12));
        tmp[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
        tmp[2] = (char)(0x80 | (cp & 0x3F)); n = 3;
    } else {
        tmp[0] = (char)(0xF0 | (cp >> 18));
        tmp[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
        tmp[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
        tmp[3] = (char)(0x80 | (cp & 0x3F)); n = 4;
    }
    buf_push(b, tmp, (size_t)n);
}

/* Length of the valid UTF-8 sequence at s[0..avail), or 0.
 * Strict RFC 3629, same table as json_runtime.c. */
static size_t utf8_seq_len(const unsigned char *s, size_t avail) {
    unsigned char c = s[0];
    size_t n;
    unsigned char lo = 0x80, hi = 0xBF;
    if (c >= 0xC2 && c <= 0xDF) {
        n = 2;
    } else if (c == 0xE0) {
        n = 3; lo = 0xA0;
    } else if (c >= 0xE1 && c <= 0xEC) {
        n = 3;
    } else if (c == 0xED) {
        n = 3; hi = 0x9F;
    } else if (c >= 0xEE && c <= 0xEF) {
        n = 3;
    } else if (c == 0xF0) {
        n = 4; lo = 0x90;
    } else if (c >= 0xF1 && c <= 0xF3) {
        n = 4;
    } else if (c == 0xF4) {
        n = 4; hi = 0x8F;
    } else {
        return 0;
    }
    if (avail < n) return 0;
    if (s[1] < lo || s[1] > hi) return 0;
    for (size_t i = 2; i < n; i++) {
        if (s[i] < 0x80 || s[i] > 0xBF) return 0;
    }
    return n;
}

/* Parse a JSON string at the opening quote into a Grass
 * string, or NULL with p->error set. */
static char *parse_json_string(struct parser *p) {
    p->pos++; /* opening quote */
    struct buf b = {0};
    for (;;) {
        if (p->pos >= p->len) {
            parse_fail(p, "unterminated string");
            return NULL;
        }
        unsigned char c = p->s[p->pos++];
        if (c == '"') break;
        if (c < 0x20) {
            p->pos--;
            parse_fail(p, "control character in string");
            return NULL;
        }
        if (c >= 0x80) {
            size_t start = p->pos - 1;
            size_t n = utf8_seq_len(p->s + start, p->len - start);
            if (!n) {
                p->pos = start;
                parse_fail(p, "invalid UTF-8 in string");
                return NULL;
            }
            buf_push(&b, (const char *)p->s + start, n);
            p->pos = start + n;
            continue;
        }
        if (c != '\\') {
            buf_putc(&b, (char)c);
            continue;
        }
        if (p->pos >= p->len) {
            parse_fail(p, "unterminated string");
            return NULL;
        }
        unsigned char e = p->s[p->pos++];
        switch (e) {
            case '"': buf_putc(&b, '"'); break;
            case '\\': buf_putc(&b, '\\'); break;
            case '/': buf_putc(&b, '/'); break;
            case 'b': buf_putc(&b, '\b'); break;
            case 'f': buf_putc(&b, '\f'); break;
            case 'n': buf_putc(&b, '\n'); break;
            case 'r': buf_putc(&b, '\r'); break;
            case 't': buf_putc(&b, '\t'); break;
            case 'u': {
                unsigned cp;
                if (!parse_hex4(p, &cp)) return NULL;
                if (cp >= 0xD800 && cp <= 0xDBFF) {
                    if (p->pos + 2 > p->len ||
                        p->s[p->pos] != '\\' ||
                        p->s[p->pos + 1] != 'u') {
                        parse_fail(p, "invalid unicode escape");
                        return NULL;
                    }
                    p->pos += 2;
                    unsigned lo;
                    if (!parse_hex4(p, &lo)) return NULL;
                    if (lo < 0xDC00 || lo > 0xDFFF) {
                        parse_fail(p, "invalid unicode escape");
                        return NULL;
                    }
                    cp = 0x10000 + ((cp - 0xD800) << 10) +
                         (lo - 0xDC00);
                } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
                    parse_fail(p, "invalid unicode escape");
                    return NULL;
                }
                if (cp == 0) {
                    parse_fail(p,
                               "string contains a NUL character "
                               "(Grass strings cannot hold NUL)");
                    return NULL;
                }
                buf_put_utf8(&b, cp);
                break;
            }
            default:
                p->pos--;
                parse_fail(p, "invalid escape in string");
                return NULL;
        }
    }
    return buf_into_string(&b);
}

static struct json *parse_value(struct parser *p, int depth);

static struct json *parse_number(struct parser *p) {
    size_t start = p->pos;
    int negative = 0;
    if (p->s[p->pos] == '-') {
        negative = 1;
        p->pos++;
        if (p->pos >= p->len) {
            parse_fail(p, "invalid number");
            return NULL;
        }
    }
    uword limit = negative ? 9223372036854775808ull
                           : 9223372036854775807ull;
    uword value = 0;
    int overflow = 0;
    if (p->s[p->pos] == '0') {
        p->pos++;
        if (p->pos < p->len && p->s[p->pos] >= '0' &&
            p->s[p->pos] <= '9') {
            parse_fail(p, "invalid number");
            return NULL;
        }
    } else if (p->s[p->pos] >= '1' && p->s[p->pos] <= '9') {
        while (p->pos < p->len && p->s[p->pos] >= '0' &&
               p->s[p->pos] <= '9') {
            unsigned digit = (unsigned)(p->s[p->pos] - '0');
            if (!overflow) {
                if (value > (limit - digit) / 10)
                    overflow = 1;
                else
                    value = value * 10 + digit;
            }
            p->pos++;
        }
    } else {
        parse_fail(p, "invalid number");
        return NULL;
    }
    int is_float = 0;
    if (p->pos < p->len && p->s[p->pos] == '.') {
        is_float = 1;
        p->pos++;
        if (p->pos >= p->len || p->s[p->pos] < '0' ||
            p->s[p->pos] > '9') {
            parse_fail(p, "invalid number");
            return NULL;
        }
        while (p->pos < p->len && p->s[p->pos] >= '0' &&
               p->s[p->pos] <= '9')
            p->pos++;
    }
    if (p->pos < p->len &&
        (p->s[p->pos] == 'e' || p->s[p->pos] == 'E')) {
        is_float = 1;
        p->pos++;
        if (p->pos < p->len &&
            (p->s[p->pos] == '+' || p->s[p->pos] == '-'))
            p->pos++;
        if (p->pos >= p->len || p->s[p->pos] < '0' ||
            p->s[p->pos] > '9') {
            parse_fail(p, "invalid number");
            return NULL;
        }
        while (p->pos < p->len && p->s[p->pos] >= '0' &&
               p->s[p->pos] <= '9')
            p->pos++;
    }
    if (is_float) {
        double x = host_parse_float((const char *)p->s + start,
                                    (int)(p->pos - start));
        word bits;
        memcpy(&bits, &x, 8);
        /* Infinity is overflow (a validated token is never
         * an inf literal); underflow to subnormal/zero is
         * accepted, as native. */
        if ((bits & 0x7ff0000000000000ll) ==
                0x7ff0000000000000ll &&
            (bits & 0x000fffffffffffffll) == 0) {
            p->pos = start;
            parse_fail(p, "float out of range "
                          "(Grass floats are finite 64-bit f64, up "
                          "to about 1.7976931348623157e308)");
            p->error_pos = start;
            return NULL;
        }
        return json_leaf(JK_FLOAT, bits, 0);
    }
    if (overflow) {
        p->pos = start;
        parse_fail(p, "integer out of range "
                      "(Grass integers are 64-bit; write a "
                      "fraction or exponent for a float)");
        p->error_pos = start;
        return NULL;
    }
    word result;
    if (negative)
        result = value == 9223372036854775808ull
                     ? INT64_MIN
                     : -(word)value;
    else
        result = (word)value;
    return json_leaf(JK_INT, result, 0);
}

struct children {
    word *items;
    size_t count;
    size_t cap;
};

static void children_push(struct children *c, word item) {
    if (c->count == c->cap) {
        size_t cap = c->cap ? c->cap * 2 : 8;
        word *items = (word *)xalloc(cap * sizeof(word));
        if (c->count)
            memcpy(items, c->items, c->count * sizeof(word));
        xfree(c->items);
        c->items = items;
        c->cap = cap;
    }
    c->items[c->count++] = item;
}

static word branch_depth(const word *items, size_t count,
                         size_t stride) {
    word deepest = -1;
    for (size_t i = 0; i < count; i++) {
        struct json *child =
            (struct json *)(uintptr_t)items[stride * i + stride - 1];
        if (child->depth > deepest) deepest = child->depth;
    }
    return deepest + 1;
}

static struct json *parse_array(struct parser *p, int depth) {
    p->pos++; /* [ */
    struct children kids = {0};
    skip_ws(p);
    if (p->pos < p->len && p->s[p->pos] == ']') {
        p->pos++;
        return json_new(JK_ARRAY, 0, 0, 0, 0);
    }
    for (;;) {
        struct json *child = parse_value(p, depth + 1);
        if (!child) return NULL;
        children_push(&kids, (word)(uintptr_t)child);
        skip_ws(p);
        if (p->pos >= p->len) {
            parse_fail(p, "unexpected end of input");
            return NULL;
        }
        if (p->s[p->pos] == ',') {
            p->pos++;
            continue;
        }
        if (p->s[p->pos] == ']') {
            p->pos++;
            break;
        }
        parse_fail(p, "expected ',' or ']' in array");
        return NULL;
    }
    struct json *node = json_new(
        JK_ARRAY, (word)kids.count, 0,
        branch_depth(kids.items, kids.count, 1), (word)kids.count);
    memcpy(node->children, kids.items, kids.count * sizeof(word));
    xfree(kids.items);
    return node;
}

static struct json *parse_object(struct parser *p, int depth) {
    p->pos++; /* { */
    struct children pairs = {0};
    struct index *index = NULL;
    skip_ws(p);
    if (p->pos < p->len && p->s[p->pos] == '}') {
        p->pos++;
        return json_new(JK_OBJECT, 0, 0, 0, 0);
    }
    for (;;) {
        skip_ws(p);
        if (p->pos >= p->len || p->s[p->pos] != '"') {
            parse_fail(p, "expected a string key in object");
            return NULL;
        }
        char *key = parse_json_string(p);
        if (!key) return NULL;
        skip_ws(p);
        if (p->pos >= p->len || p->s[p->pos] != ':') {
            parse_fail(p, "expected ':' after object key");
            return NULL;
        }
        p->pos++;
        struct json *child = parse_value(p, depth + 1);
        if (!child) return NULL;
        /* Duplicate key: last value wins, first position
         * kept (the native rule). */
        word existing = entries_find(
            index, pairs.items, 2, (word)(pairs.count / 2),
            str_data(key), str_len(key));
        if (existing >= 0) {
            pairs.items[2 * existing + 1] = (word)(uintptr_t)child;
        } else {
            word entry = (word)(pairs.count / 2);
            children_push(&pairs, (word)(uintptr_t)key);
            children_push(&pairs, (word)(uintptr_t)child);
            if (index) {
                index = index_insert(
                    index, hash_key(str_data(key), str_len(key)),
                    entry);
            } else if (entry + 1 >= INDEX_THRESHOLD) {
                index = index_build(pairs.items, 2, entry + 1);
            }
        }
        skip_ws(p);
        if (p->pos >= p->len) {
            parse_fail(p, "unexpected end of input");
            return NULL;
        }
        if (p->s[p->pos] == ',') {
            p->pos++;
            continue;
        }
        if (p->s[p->pos] == '}') {
            p->pos++;
            break;
        }
        parse_fail(p, "expected ',' or '}' in object");
        return NULL;
    }
    word count = (word)(pairs.count / 2);
    struct json *node = json_new(
        JK_OBJECT, count, (word)(uintptr_t)index,
        branch_depth(pairs.items, (size_t)count, 2),
        (word)pairs.count);
    memcpy(node->children, pairs.items,
           pairs.count * sizeof(word));
    xfree(pairs.items);
    return node;
}

static struct json *parse_value(struct parser *p, int depth) {
    if (depth > JSON_MAX_DEPTH) {
        parse_fail(p, "nesting too deep (limit 128)");
        return NULL;
    }
    skip_ws(p);
    if (p->pos >= p->len) {
        parse_fail(p, "unexpected end of input");
        return NULL;
    }
    unsigned char c = p->s[p->pos];
    if (c == '{') return parse_object(p, depth);
    if (c == '[') return parse_array(p, depth);
    if (c == '"') {
        char *text = parse_json_string(p);
        if (!text) return NULL;
        return json_leaf(JK_STRING, (word)(uintptr_t)text,
                         (word)str_len(text));
    }
    if (c == 't') {
        if (consume_lit(p, "true"))
            return json_leaf(JK_BOOL, 1, 0);
        parse_fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'f') {
        if (consume_lit(p, "false"))
            return json_leaf(JK_BOOL, 0, 0);
        parse_fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'n') {
        if (consume_lit(p, "null"))
            return json_leaf(JK_NULL, 0, 0);
        parse_fail(p, "unexpected character");
        return NULL;
    }
    if (c == '-' || (c >= '0' && c <= '9'))
        return parse_number(p);
    parse_fail(p, "unexpected character");
    return NULL;
}

/* Parse JSON text; on failure returns NULL and fills the
 * error fields. Shared by json_parse (native fatal) and
 * host responses (contract-violation fatal). */
static struct json *json_parse_text(const char *data, size_t len,
                                    const char **error,
                                    size_t *error_pos,
                                    int *trailing) {
    struct parser p = {(const unsigned char *)data, 0, len, NULL, 0};
    struct json *value = parse_value(&p, 0);
    *trailing = 0;
    if (value) {
        skip_ws(&p);
        if (p.pos != p.len) {
            *error = "trailing characters after the JSON value";
            *error_pos = p.pos;
            *trailing = 1;
            return NULL;
        }
        return value;
    }
    *error = p.error ? p.error : "invalid JSON";
    *error_pos = p.error_pos;
    return NULL;
}

EXPORT struct json *gr_json_parse(const char *text) {
    const char *error;
    size_t error_pos;
    int trailing;
    struct json *value = json_parse_text(
        str_data(text), str_len(text), &error, &error_pos, &trailing);
    if (!value) {
        struct buf b = {0};
        buf_puts(&b, "grass: json parse error at byte ");
        buf_put_uint(&b, (uword)error_pos);
        buf_puts(&b, ": ");
        buf_puts(&b, error);
        buf_putc(&b, '\n');
        fatal_buf(&b);
    }
    return value;
}

/* ---- JSON stringify ----
 * Compact form, floats through the host formatter (bit-
 * exact native format, kind preserved: 2.0 stays 2.0).
 * Float nodes are always finite by construction, so the
 * output is always valid JSON. */

static void write_json_value(struct buf *b, struct json *node) {
    switch (node->kind) {
        case JK_NULL: buf_puts(b, "null"); break;
        case JK_BOOL:
            buf_puts(b, node->payload ? "true" : "false");
            break;
        case JK_INT: buf_put_int(b, node->payload); break;
        case JK_FLOAT: {
            double x;
            memcpy(&x, &node->payload, 8);
            char *text = host_format_float(x);
            buf_put_str(b, text);
            break;
        }
        case JK_STRING: {
            const char *text =
                (const char *)(uintptr_t)node->payload;
            buf_put_json_escaped(b, str_data(text), str_len(text));
            break;
        }
        case JK_ARRAY:
            buf_putc(b, '[');
            for (word i = 0; i < node->len; i++) {
                if (i) buf_putc(b, ',');
                write_json_value(
                    b, (struct json *)(uintptr_t)node->children[i]);
            }
            buf_putc(b, ']');
            break;
        default: /* object */
            buf_putc(b, '{');
            for (word i = 0; i < node->len; i++) {
                if (i) buf_putc(b, ',');
                const char *key =
                    (const char *)(uintptr_t)node->children[2 * i];
                buf_put_json_escaped(b, str_data(key),
                                     str_len(key));
                buf_putc(b, ':');
                write_json_value(
                    b, (struct json *)(uintptr_t)
                           node->children[2 * i + 1]);
            }
            buf_putc(b, '}');
            break;
    }
}

static char *json_stringify_text(struct json *node) {
    struct buf b = {0};
    write_json_value(&b, node);
    return buf_into_string(&b);
}

EXPORT char *gr_json_stringify(struct json *node) {
    return json_stringify_text(node);
}

/* ---- JSON accessors (strict by kind, native fatals) ---- */

EXPORT char *gr_json_kind(struct json *node) {
    return str_from_cstr(json_kind_name(node->kind));
}

EXPORT struct json *gr_json_get(struct json *node, const char *key) {
    if (node->kind != JK_OBJECT)
        json_wrong_kind("json_get", "an object", node);
    word at = json_obj_find(node, str_data(key), str_len(key));
    if (at < 0) {
        struct buf b = {0};
        buf_puts(&b, "grass: json key not found: \"");
        buf_put_str(&b, key);
        buf_puts(&b, "\"\n");
        fatal_buf(&b);
    }
    return (struct json *)(uintptr_t)node->children[2 * at + 1];
}

EXPORT word gr_json_has(struct json *node, const char *key) {
    if (node->kind != JK_OBJECT)
        json_wrong_kind("json_has", "an object", node);
    return json_obj_find(node, str_data(key), str_len(key)) >= 0
               ? 1
               : 0;
}

EXPORT struct json *gr_json_at(struct json *node, word index) {
    if (node->kind != JK_ARRAY)
        json_wrong_kind("json_at", "an array", node);
    if (index < 0 || index >= node->len) {
        struct buf b = {0};
        buf_puts(&b, "grass: json index ");
        buf_put_int(&b, index);
        buf_puts(&b, " out of bounds (array length ");
        buf_put_int(&b, node->len);
        buf_puts(&b, ")\n");
        fatal_buf(&b);
    }
    return (struct json *)(uintptr_t)node->children[index];
}

EXPORT word gr_json_len(struct json *node) {
    if (node->kind != JK_ARRAY && node->kind != JK_OBJECT)
        json_wrong_kind("json_len", "an array or object", node);
    return node->len;
}

EXPORT word gr_json_as_int(struct json *node) {
    if (node->kind == JK_FLOAT)
        fatal_cstr("grass: json_as_int needs an int (found float; "
                   "use json_as_float(v), then float_to_int(...) "
                   "if truncation is intended)\n");
    if (node->kind != JK_INT)
        json_wrong_kind("json_as_int", "an int", node);
    return node->payload;
}

EXPORT word gr_json_as_float(struct json *node) {
    if (node->kind == JK_INT)
        fatal_cstr("grass: json_as_float needs a float (found int; "
                   "use to_float(json_as_int(v)) if conversion is "
                   "intended)\n");
    if (node->kind != JK_FLOAT)
        json_wrong_kind("json_as_float", "a float", node);
    return node->payload;
}

EXPORT char *gr_json_as_string(struct json *node) {
    if (node->kind != JK_STRING)
        json_wrong_kind("json_as_string", "a string", node);
    return str_copy((const char *)(uintptr_t)node->payload);
}

EXPORT word gr_json_as_bool(struct json *node) {
    if (node->kind != JK_BOOL)
        json_wrong_kind("json_as_bool", "a bool", node);
    return node->payload;
}

EXPORT word gr_json_is_null(struct json *node) {
    return node->kind == JK_NULL ? 1 : 0;
}

/* ---- JSON construction (functional shallow copy) ---- */

EXPORT struct json *gr_json_obj(void) {
    return json_new(JK_OBJECT, 0, 0, 0, 0);
}

EXPORT struct json *gr_json_arr(void) {
    return json_new(JK_ARRAY, 0, 0, 0, 0);
}

EXPORT struct json *gr_json_null(void) {
    return json_leaf(JK_NULL, 0, 0);
}

EXPORT struct json *gr_json_from_string(const char *text) {
    if (str_len(text) > STRING_CAP)
        fatal_cstr("grass: json_from_string result too large "
                   "(limit 16 MiB)\n");
    return json_leaf(JK_STRING, (word)(uintptr_t)str_copy(text),
                     (word)str_len(text));
}

EXPORT struct json *gr_json_from_int(word value) {
    return json_leaf(JK_INT, value, 0);
}

EXPORT struct json *gr_json_from_float(word bits) {
    /* JSON has no inf/nan: refuse rather than emit a value
     * stringify could not write as valid JSON. */
    if ((bits & 0x7ff0000000000000ll) == 0x7ff0000000000000ll)
        fatal_cstr("grass: json_from_float needs a finite float "
                   "(JSON has no inf/nan; check the value before "
                   "constructing)\n");
    return json_leaf(JK_FLOAT, bits, 0);
}

EXPORT struct json *gr_json_from_bool(word value) {
    return json_leaf(JK_BOOL, value ? 1 : 0, 0);
}

EXPORT struct json *gr_json_push(struct json *node,
                                 struct json *value) {
    if (node->kind != JK_ARRAY)
        json_wrong_kind("json_push", "an array", node);
    word deepest = value->depth;
    if (node->len > 0 && node->depth - 1 > deepest)
        deepest = node->depth - 1;
    if (deepest + 1 > JSON_MAX_DEPTH)
        fatal_cstr("grass: json_push result too deep (limit 128)\n");
    struct json *result =
        json_new(JK_ARRAY, node->len + 1, 0, deepest + 1,
                 node->len + 1);
    if (node->len)
        memcpy(result->children, node->children,
               (size_t)node->len * sizeof(word));
    result->children[node->len] = (word)(uintptr_t)value;
    return result;
}

EXPORT struct json *gr_json_set(struct json *node, const char *key,
                                struct json *value) {
    if (node->kind != JK_OBJECT)
        json_wrong_kind("json_set", "an object", node);
    if (str_len(key) > STRING_CAP)
        fatal_cstr(
            "grass: json_set key too large (limit 16 MiB)\n");
    word entry = json_obj_find(node, str_data(key), str_len(key));
    word result_len = node->len + (entry < 0 ? 1 : 0);
    word deepest = value->depth;
    for (word i = 0; i < node->len; i++) {
        if (i == entry) continue;
        struct json *child =
            (struct json *)(uintptr_t)node->children[2 * i + 1];
        if (child->depth > deepest) deepest = child->depth;
    }
    if (deepest + 1 > JSON_MAX_DEPTH)
        fatal_cstr("grass: json_set result too deep (limit 128)\n");
    struct json *result =
        json_new(JK_OBJECT, result_len, 0, deepest + 1,
                 2 * result_len);
    for (word i = 0; i < node->len; i++) {
        const char *old_key =
            (const char *)(uintptr_t)node->children[2 * i];
        result->children[2 * i] =
            (word)(uintptr_t)str_copy(old_key);
        result->children[2 * i + 1] =
            i == entry ? (word)(uintptr_t)value
                       : node->children[2 * i + 1];
    }
    if (entry < 0) {
        result->children[2 * node->len] =
            (word)(uintptr_t)str_copy(key);
        result->children[2 * node->len + 1] =
            (word)(uintptr_t)value;
    }
    if (result_len >= INDEX_THRESHOLD)
        result->payload = (word)(uintptr_t)index_build(
            result->children, 2, result_len);
    return result;
}

EXPORT struct json *gr_json_del(struct json *node, const char *key) {
    if (node->kind != JK_OBJECT)
        json_wrong_kind("json_del", "an object", node);
    if (str_len(key) > STRING_CAP)
        fatal_cstr(
            "grass: json_del key too large (limit 16 MiB)\n");
    word entry = json_obj_find(node, str_data(key), str_len(key));
    word result_len = node->len - (entry < 0 ? 0 : 1);
    word deepest = -1;
    for (word i = 0; i < node->len; i++) {
        if (i == entry) continue;
        struct json *child =
            (struct json *)(uintptr_t)node->children[2 * i + 1];
        if (child->depth > deepest) deepest = child->depth;
    }
    struct json *result = json_new(JK_OBJECT, result_len, 0,
                                   deepest + 1, 2 * result_len);
    word out = 0;
    for (word i = 0; i < node->len; i++) {
        if (i == entry) continue;
        const char *old_key =
            (const char *)(uintptr_t)node->children[2 * i];
        result->children[2 * out] =
            (word)(uintptr_t)str_copy(old_key);
        result->children[2 * out + 1] = node->children[2 * i + 1];
        out++;
    }
    if (result_len >= INDEX_THRESHOLD)
        result->payload = (word)(uintptr_t)index_build(
            result->children, 2, result_len);
    return result;
}

/* ---- error ergonomics ---- */

/* The message of an {"error": "msg"} value, or NULL. */
static const char *error_message_of(struct json *node) {
    if (node->kind != JK_OBJECT) return NULL;
    word at = json_obj_find(node, "error", 5);
    if (at < 0) return NULL;
    struct json *child =
        (struct json *)(uintptr_t)node->children[2 * at + 1];
    if (child->kind != JK_STRING) return NULL;
    return (const char *)(uintptr_t)child->payload;
}

EXPORT word gr_is_error(struct json *node) {
    return error_message_of(node) ? 1 : 0;
}

EXPORT char *gr_error_message(struct json *node) {
    const char *message = error_message_of(node);
    if (!message) return str_new("", 0);
    return str_copy(message);
}

EXPORT struct json *gr_with_context(struct json *node,
                                    const char *ctx) {
    const char *message = error_message_of(node);
    if (!message || str_len(ctx) == 0) return node;
    size_t ctx_len = str_len(ctx);
    size_t msg_len = str_len(message);
    if (ctx_len > STRING_CAP || msg_len > STRING_CAP ||
        ctx_len + 2 > STRING_CAP - msg_len)
        fatal_cstr("grass: with_context result too large "
                   "(limit 16 MiB)\n");
    struct buf b = {0};
    buf_put_str(&b, ctx);
    buf_puts(&b, ": ");
    buf_put_str(&b, message);
    struct json *result = json_new(JK_OBJECT, 1, 0, 1, 2);
    result->children[0] = (word)(uintptr_t)str_from_cstr("error");
    result->children[1] = (word)(uintptr_t)json_leaf(
        JK_STRING,
        (word)(uintptr_t)str_new(b.data, b.len), (word)b.len);
    return result;
}

EXPORT struct json *gr_expect_ok(struct json *node,
                                 const char *ctx) {
    const char *message = error_message_of(node);
    if (!message) return node;
    struct buf b = {0};
    buf_puts(&b, "grass: ");
    if (str_len(ctx) > 0) {
        buf_put_str(&b, ctx);
        buf_puts(&b, ": ");
    }
    buf_put_str(&b, message);
    buf_putc(&b, '\n');
    fatal_buf(&b);
    return node; /* unreachable */
}

/* ---- container print ----
 * One level, native format: [1, 2], {"a": 1} in insertion
 * order, keys quoted with quote/backslash/newline/tab
 * escaped (other bytes raw; a display format, not JSON),
 * string elements raw, bool/float/int as scalar print,
 * JSON elements in stringify form. Nested array/map print
 * is a typechecker error on both targets, so no variant
 * here handles it. Variants are split by element kind so
 * tree-shaking pulls format_float only for float elements
 * and the JSON writer only for JSON elements. */

#define ELEM_INT 0
#define ELEM_FLOAT 1
#define ELEM_STRING 2
#define ELEM_BOOL 3
#define ELEM_JSON 4

static void buf_put_map_key(struct buf *b, const char *key) {
    buf_putc(b, '"');
    const char *data = str_data(key);
    size_t len = str_len(key);
    for (size_t i = 0; i < len; i++) {
        char c = data[i];
        if (c == '"' || c == '\\') {
            buf_putc(b, '\\');
            buf_putc(b, c);
        } else if (c == '\n') {
            buf_push(b, "\\n", 2);
        } else if (c == '\t') {
            buf_push(b, "\\t", 2);
        } else {
            buf_putc(b, c);
        }
    }
    buf_putc(b, '"');
}

/* MODE is a compile-time element kind in each generated
 * variant; the dead branches (and their host imports) are
 * eliminated by the optimiser. */
#define PRINT_ELEM(MODE)                                            \
    do {                                                            \
        if (MODE == ELEM_INT) {                                     \
            buf_put_int(&b, value);                                 \
        } else if (MODE == ELEM_BOOL) {                             \
            buf_puts(&b, value ? "true" : "false");                 \
        } else if (MODE == ELEM_STRING) {                           \
            buf_put_str(&b, (const char *)(uintptr_t)value);        \
        } else if (MODE == ELEM_FLOAT) {                            \
            double x;                                               \
            memcpy(&x, &value, 8);                                  \
            buf_put_str(&b, host_format_float(x));                  \
        } else {                                                    \
            char *text = json_stringify_text(                       \
                (struct json *)(uintptr_t)value);                   \
            buf_put_str(&b, text);                                  \
        }                                                           \
    } while (0)

#define PRINT_ARRAY_VARIANT(NAME, MODE)                             \
    EXPORT void NAME(struct array *a) {                             \
        struct buf b = {0};                                         \
        buf_putc(&b, '[');                                          \
        for (word i = 0; i < a->len; i++) {                         \
            if (i) buf_push(&b, ", ", 2);                           \
            word value = a->elems[2 * i];                           \
            PRINT_ELEM(MODE);                                       \
        }                                                           \
        buf_putc(&b, ']');                                          \
        host_print_string(b.data, (int)b.len);                      \
    }

#define PRINT_MAP_VARIANT(NAME, MODE)                               \
    EXPORT void NAME(struct map *m) {                               \
        struct buf b = {0};                                         \
        buf_putc(&b, '{');                                          \
        for (word i = 0; i < m->len; i++) {                         \
            if (i) buf_push(&b, ", ", 2);                           \
            buf_put_map_key(                                        \
                &b, (const char *)(uintptr_t)m->entries[3 * i]);     \
            buf_push(&b, ": ", 2);                                  \
            word value = m->entries[3 * i + 1];                     \
            PRINT_ELEM(MODE);                                       \
        }                                                           \
        buf_putc(&b, '}');                                          \
        host_print_string(b.data, (int)b.len);                      \
    }

PRINT_ARRAY_VARIANT(gr_print_array_int, ELEM_INT)
PRINT_ARRAY_VARIANT(gr_print_array_bool, ELEM_BOOL)
PRINT_ARRAY_VARIANT(gr_print_array_string, ELEM_STRING)
PRINT_ARRAY_VARIANT(gr_print_array_float, ELEM_FLOAT)
PRINT_ARRAY_VARIANT(gr_print_array_json, ELEM_JSON)
PRINT_MAP_VARIANT(gr_print_map_int, ELEM_INT)
PRINT_MAP_VARIANT(gr_print_map_bool, ELEM_BOOL)
PRINT_MAP_VARIANT(gr_print_map_string, ELEM_STRING)
PRINT_MAP_VARIANT(gr_print_map_float, ELEM_FLOAT)
PRINT_MAP_VARIANT(gr_print_map_json, ELEM_JSON)

EXPORT void gr_print_json(struct json *node) {
    char *text = json_stringify_text(node);
    host_print_string(str_data(text), (int)str_len(text));
}

/* ---- host-dependent builtins ----
 * Request/response JSON over host_call (contract in the
 * header). Validation that native does before touching the
 * OS (empty path/command, content/argv/header caps, URL
 * shape) happens here, so the error values are identical
 * even with a minimal host; the host then performs the
 * operation with native caps and error shapes. */

static void host_protocol_fatal(void) {
    fatal_cstr("grass: host returned an invalid response "
               "(host contract violation)\n");
}

/* Send one request, parse the response. */
static struct json *host_request(const char *op, struct buf *req) {
    char *response = host_call(op, (int)cstr_len(op),
                               req->data ? req->data : "{}",
                               (int)req->len);
    if (!response) host_protocol_fatal();
    const char *error;
    size_t error_pos;
    int trailing;
    struct json *value = json_parse_text(
        str_data(response), str_len(response), &error, &error_pos,
        &trailing);
    if (!value) host_protocol_fatal();
    return value;
}

static void req_string_field(struct buf *b, const char *name,
                             const char *value, int first) {
    if (!first) buf_putc(b, ',');
    buf_put_json_escaped(b, name, cstr_len(name));
    buf_putc(b, ':');
    buf_put_json_escaped(b, str_data(value), str_len(value));
}

static struct json *host_simple(const char *op) {
    struct buf req = {0};
    buf_puts(&req, "{}");
    return host_request(op, &req);
}

static struct json *host_path(const char *op, const char *path) {
    struct buf req = {0};
    buf_putc(&req, '{');
    req_string_field(&req, "path", path, 1);
    buf_putc(&req, '}');
    return host_request(op, &req);
}

static struct json *host_path_content(const char *op,
                                      const char *path,
                                      const char *content) {
    struct buf req = {0};
    buf_putc(&req, '{');
    req_string_field(&req, "path", path, 1);
    req_string_field(&req, "content", content, 0);
    buf_putc(&req, '}');
    return host_request(op, &req);
}

/* The "ok" entry of a host response, or a protocol fatal.
 * For result-value ops the whole response is returned
 * instead; this is for ops whose Grass result is a scalar
 * extracted from {"ok": ...}. */
static struct json *host_ok_value(struct json *response) {
    if (response->kind != JK_OBJECT) host_protocol_fatal();
    word at = json_obj_find(response, "ok", 2);
    if (at < 0) host_protocol_fatal();
    return (struct json *)(uintptr_t)response->children[2 * at + 1];
}

EXPORT struct array *gr_host_args(void) {
    struct json *ok = host_ok_value(host_simple("args"));
    if (ok->kind != JK_ARRAY) host_protocol_fatal();
    struct array *result = array_alloc(ok->len, ok->len, 0);
    for (word i = 0; i < ok->len; i++) {
        struct json *child =
            (struct json *)(uintptr_t)ok->children[i];
        if (child->kind != JK_STRING) host_protocol_fatal();
        result->elems[2 * i] = (word)(uintptr_t)str_copy(
            (const char *)(uintptr_t)child->payload);
        result->elems[2 * i + 1] = -1;
    }
    return result;
}

EXPORT char *gr_host_env(const char *name) {
    struct buf req = {0};
    buf_putc(&req, '{');
    req_string_field(&req, "name", name, 1);
    buf_putc(&req, '}');
    struct json *ok = host_ok_value(host_request("env", &req));
    if (ok->kind != JK_STRING) host_protocol_fatal();
    return str_copy((const char *)(uintptr_t)ok->payload);
}

EXPORT struct json *gr_host_read_file(const char *path) {
    if (str_len(path) == 0)
        return result_error("read_file failed: empty path");
    return host_path("read_file", path);
}

EXPORT struct json *gr_host_write_file(const char *path,
                                       const char *content) {
    if (str_len(path) == 0)
        return result_error("write_file failed: empty path");
    if (str_len(content) > STRING_CAP)
        return result_error("content too large (limit 16 MiB)");
    return host_path_content("write_file", path, content);
}

EXPORT struct json *gr_host_append_file(const char *path,
                                        const char *content) {
    if (str_len(path) == 0)
        return result_error("append_file failed: empty path");
    if (str_len(content) > STRING_CAP)
        return result_error("content too large (limit 16 MiB)");
    return host_path_content("append_file", path, content);
}

EXPORT struct json *gr_host_list_dir(const char *path) {
    if (str_len(path) == 0)
        return result_error("list_dir failed: empty path");
    return host_path("list_dir", path);
}

EXPORT struct json *gr_host_mkdir(const char *path) {
    if (str_len(path) == 0)
        return result_error("mkdir failed: empty path");
    return host_path("mkdir", path);
}

EXPORT struct json *gr_host_remove_file(const char *path) {
    if (str_len(path) == 0)
        return result_error("remove_file failed: empty path");
    return host_path("remove_file", path);
}

EXPORT word gr_host_file_exists(const char *path) {
    if (str_len(path) == 0) return 0;
    struct json *ok =
        host_ok_value(host_path("file_exists", path));
    if (ok->kind != JK_BOOL) host_protocol_fatal();
    return ok->payload ? 1 : 0;
}

EXPORT struct json *gr_host_read_stdin(void) {
    return host_simple("read_stdin");
}

EXPORT word gr_host_now_ms(void) {
    struct json *ok = host_ok_value(host_simple("now_ms"));
    if (ok->kind != JK_INT) host_protocol_fatal();
    return ok->payload;
}

EXPORT word gr_host_sleep_ms(word ms) {
    word clamped = ms < 0 ? 0 : (ms > 60000 ? 60000 : ms);
    struct buf req = {0};
    buf_puts(&req, "{\"ms\":");
    buf_put_int(&req, clamped);
    buf_putc(&req, '}');
    struct json *ok = host_ok_value(host_request("sleep_ms", &req));
    if (ok->kind != JK_INT) host_protocol_fatal();
    return clamped;
}

#define EXEC_ARGS_CAP 1024
#define EXEC_ARGV_BYTES_CAP (1024u * 1024u)

EXPORT struct json *gr_host_exec(const char *cmd,
                                 struct array *args) {
    if (str_len(cmd) == 0)
        return result_error("exec failed: empty command");
    if (args->len > EXEC_ARGS_CAP)
        return result_error(
            "exec failed: too many arguments (limit 1024)");
    size_t argv_bytes = (size_t)str_len(cmd) + 1;
    for (word i = 0; i < args->len; i++) {
        const char *arg =
            (const char *)(uintptr_t)args->elems[2 * i];
        argv_bytes += (size_t)str_len(arg) + 1;
        if (argv_bytes > EXEC_ARGV_BYTES_CAP)
            return result_error(
                "exec failed: arguments too large (limit 1 MiB)");
    }
    struct buf req = {0};
    buf_putc(&req, '{');
    req_string_field(&req, "cmd", cmd, 1);
    buf_puts(&req, ",\"args\":[");
    for (word i = 0; i < args->len; i++) {
        if (i) buf_putc(&req, ',');
        const char *arg =
            (const char *)(uintptr_t)args->elems[2 * i];
        buf_put_json_escaped(&req, str_data(arg), str_len(arg));
    }
    buf_puts(&req, "]}");
    return host_request("exec", &req);
}

/* ---- HTTP validation (native http_runtime.c rules) ---- */

static int starts_with_ci(const char *data, size_t len,
                          const char *prefix) {
    size_t n = cstr_len(prefix);
    if (len < n) return 0;
    for (size_t i = 0; i < n; i++) {
        char a = data[i], b = prefix[i];
        if (a >= 'A' && a <= 'Z') a = (char)(a - 'A' + 'a');
        if (b >= 'A' && b <= 'Z') b = (char)(b - 'A' + 'a');
        if (a != b) return 0;
    }
    return 1;
}

/* The native parse_url checks, returning the native error
 * message or NULL. The host performs the request itself
 * (redirects, TLS, caps); this keeps the error values for
 * malformed URLs identical on both targets. */
static const char *validate_url(const char *url) {
    const char *data = str_data(url);
    size_t len = str_len(url);
    if (starts_with_ci(data, len, "http://"))
        return "plain http:// is not supported (https only)";
    if (!starts_with_ci(data, len, "https://"))
        return "invalid URL: only https:// URLs are supported";
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)data[i];
        if (c <= 0x20 || c == 0x7f)
            return "invalid URL: whitespace or control character";
    }
    size_t auth = 8;
    size_t auth_end = auth;
    while (auth_end < len && data[auth_end] != '/' &&
           data[auth_end] != '?' && data[auth_end] != '#')
        auth_end++;
    if (auth_end == auth) return "invalid URL: missing host";
    for (size_t i = auth; i < auth_end; i++) {
        if (data[i] == '@')
            return "invalid URL: userinfo is not supported";
    }
    size_t host_end;
    if (data[auth] == '[') {
        size_t close = auth + 1;
        while (close < auth_end && data[close] != ']') close++;
        if (close >= auth_end)
            return "invalid URL: unclosed '[' in host";
        if (close == auth + 1) return "invalid URL: missing host";
        host_end = close + 1;
        if (host_end < auth_end && data[host_end] != ':')
            return "invalid URL: junk after IPv6 host";
    } else {
        host_end = auth;
        while (host_end < auth_end && data[host_end] != ':')
            host_end++;
        if (host_end == auth) return "invalid URL: missing host";
        for (size_t i = auth; i < host_end; i++) {
            unsigned char c = (unsigned char)data[i];
            int ok = (c >= 'a' && c <= 'z') ||
                     (c >= 'A' && c <= 'Z') ||
                     (c >= '0' && c <= '9') || c == '-' ||
                     c == '.' || c == '_';
            if (!ok)
                return "invalid URL: bad character in host "
                       "(IDNA/punycode only)";
        }
    }
    if (host_end < auth_end && data[host_end] == ':') {
        size_t digits = host_end + 1;
        if (digits == auth_end) return "invalid URL: empty port";
        long port = 0;
        for (size_t i = digits; i < auth_end; i++) {
            if (data[i] < '0' || data[i] > '9')
                return "invalid URL: bad port";
            port = port * 10 + (data[i] - '0');
            if (port > 65535)
                return "invalid URL: port out of range";
        }
        if (port == 0) return "invalid URL: port out of range";
    }
    return NULL;
}

#define MAX_CUSTOM_HEADERS 64
#define CUSTOM_HEADERS_CAP (16u * 1024u)

static int header_name_ok(const char *name) {
    size_t len = str_len(name);
    if (len == 0 || len > 128) return 0;
    const char *data = str_data(name);
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)data[i];
        int ok = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                 (c >= '0' && c <= '9');
        if (!ok) {
            const char *punct = "!#$%&'*+-.^_`|~";
            int found = 0;
            for (size_t j = 0; punct[j]; j++)
                if (punct[j] == (char)c) found = 1;
            if (!found) return 0;
        }
    }
    static const char *reserved[] = {
        "host", "content-length", "transfer-encoding",
        "connection", "content-type", "user-agent", "accept",
        NULL,
    };
    for (int i = 0; reserved[i]; i++) {
        if (starts_with_ci(data, len, reserved[i]) &&
            len == cstr_len(reserved[i]))
            return 0;
    }
    return 1;
}

static int header_value_ok(const char *value) {
    size_t len = str_len(value);
    if (len > 8192) return 0;
    const char *data = str_data(value);
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)data[i];
        if ((c < 0x20 && c != '\t') || c == 0x7f) return 0;
    }
    return 1;
}

static const char *validate_headers(struct map *headers) {
    if (!headers) return NULL;
    if (headers->len > MAX_CUSTOM_HEADERS)
        return "too many custom headers (limit 64)";
    size_t total = 0;
    for (word i = 0; i < headers->len; i++) {
        const char *name =
            (const char *)(uintptr_t)headers->entries[3 * i];
        const char *value =
            (const char *)(uintptr_t)headers->entries[3 * i + 1];
        if (!header_name_ok(name))
            return "invalid custom header name "
                   "(or a reserved header Grass sets itself)";
        if (!header_value_ok(value))
            return "invalid custom header value";
        total += (size_t)str_len(name) + str_len(value) + 4;
        if (total > CUSTOM_HEADERS_CAP)
            return "custom headers too large (limit 16 KiB)";
    }
    return NULL;
}

static struct json *host_http(const char *op, const char *url,
                              const char *body,
                              struct map *headers) {
    const char *err = validate_headers(headers);
    if (err) return result_error(err);
    err = validate_url(url);
    if (err) return result_error(err);
    struct buf req = {0};
    buf_putc(&req, '{');
    req_string_field(&req, "url", url, 1);
    if (body) req_string_field(&req, "body", body, 0);
    if (headers) {
        buf_puts(&req, ",\"headers\":{");
        for (word i = 0; i < headers->len; i++) {
            const char *name =
                (const char *)(uintptr_t)headers->entries[3 * i];
            const char *value = (const char *)(uintptr_t)
                                    headers->entries[3 * i + 1];
            if (i) buf_putc(&req, ',');
            buf_put_json_escaped(&req, str_data(name),
                                 str_len(name));
            buf_putc(&req, ':');
            buf_put_json_escaped(&req, str_data(value),
                                 str_len(value));
        }
        buf_putc(&req, '}');
    }
    buf_putc(&req, '}');
    return host_request(op, &req);
}

EXPORT struct json *gr_http_get(const char *url) {
    return host_http("http_get", url, NULL, NULL);
}

EXPORT struct json *gr_http_post_json(const char *url,
                                      const char *body) {
    return host_http("http_post_json", url, body, NULL);
}

EXPORT struct json *gr_http_get_h(const char *url,
                                  struct map *headers) {
    return host_http("http_get_h", url, NULL, headers);
}

EXPORT struct json *gr_http_post_json_h(const char *url,
                                        const char *body,
                                        struct map *headers) {
    return host_http("http_post_json_h", url, body, headers);
}

/* ---- WASM FFI (v1.3, section 108) ----
 * Host-called exported functions cross the boundary as
 * scalars (i64/f64/i32 bool) or (ptr, len) byte buffers:
 * string is UTF-8 bytes, json is JSON text. Inbound
 * buffers are copied into arena-owned Grass values, so the
 * host may free/reuse its buffer as soon as the call
 * returns; outbound (ptr, len) points into the arena and
 * stays valid until an arena reset reclaims it (copy out
 * anything kept longer). Invalid inbound bytes never reach
 * Grass code: the helper returns NULL, records the reason
 * in the last-error buffer, and the generated wrapper
 * traps; the host reads grass_last_error_ptr/len after
 * catching the trap. Grass fatals inside an exported call
 * keep the usual contract (host fatal import, must not
 * return). */
static char ffi_error[256];
static uint32_t ffi_error_len;

static void ffi_set_error(const char *message) {
    size_t len = cstr_len(message);
    if (len >= sizeof(ffi_error)) len = sizeof(ffi_error) - 1;
    memcpy(ffi_error, message, len);
    ffi_error[len] = '\0';
    ffi_error_len = (uint32_t)len;
}

EXPORT const char *gr_last_error_ptr(void) { return ffi_error; }
EXPORT uint32_t gr_last_error_len(void) { return ffi_error_len; }
EXPORT void gr_ffi_clear_error(void) {
    ffi_error_len = 0;
    ffi_error[0] = '\0';
}

/* Strict UTF-8, no NUL, no overlong/surrogate/out-of-range
 * sequences: the same shape a Grass string literal holds. */
static int ffi_utf8_ok(const unsigned char *data, size_t len) {
    size_t i = 0;
    while (i < len) {
        unsigned char c = data[i];
        if (c == 0) return 0;
        if (c < 0x80) { i++; continue; }
        uint32_t cp;
        size_t extra;
        if ((c & 0xe0) == 0xc0) { cp = c & 0x1f; extra = 1; }
        else if ((c & 0xf0) == 0xe0) { cp = c & 0x0f; extra = 2; }
        else if ((c & 0xf8) == 0xf0) { cp = c & 0x07; extra = 3; }
        else return 0;
        if (i + extra >= len) return 0;
        for (size_t k = 1; k <= extra; k++) {
            unsigned char cc = data[i + k];
            if ((cc & 0xc0) != 0x80) return 0;
            cp = (cp << 6) | (cc & 0x3f);
        }
        uint32_t min_cp = extra == 1 ? 0x80u
                          : extra == 2 ? 0x800u : 0x10000u;
        if (cp < min_cp || cp > 0x10ffffu) return 0;
        if (cp >= 0xd800u && cp <= 0xdfffu) return 0;
        i += extra + 1;
    }
    return 1;
}

/* Inbound (ptr, len) is host-supplied and untrusted
 * (audit D2): validate it against the current memory
 * size in 64-bit before any read, so an out-of-range or
 * wrapping pair records a last-error and traps cleanly
 * instead of reading past the buffer or trapping with no
 * reason. A zero-length buffer at exactly the end of
 * memory is in bounds. */
static int ffi_bounds_ok(const char *bytes, uint32_t len) {
#ifdef __wasm__
    uint64_t mem_bytes =
        (uint64_t)__builtin_wasm_memory_size(0) * 65536u;
    uint64_t ptr = (uint64_t)(uintptr_t)bytes;
    return ptr <= mem_bytes && (uint64_t)len <= mem_bytes - ptr;
#else
    (void)bytes;
    (void)len;
    return 1;
#endif
}

EXPORT char *gr_ffi_string(const char *bytes, uint32_t len) {
    if (!ffi_bounds_ok(bytes, len)) {
        ffi_set_error("grass ffi: string argument is outside module memory");
        return NULL;
    }
    if (len > 16u * 1024u * 1024u) {
        ffi_set_error("grass ffi: string argument over 16 MiB");
        return NULL;
    }
    if (!ffi_utf8_ok((const unsigned char *)bytes, len)) {
        ffi_set_error("grass ffi: string argument is not valid UTF-8 (or contains NUL)");
        return NULL;
    }
    return str_new(bytes, len);
}

EXPORT struct json *gr_ffi_json(const char *bytes, uint32_t len) {
    if (!ffi_bounds_ok(bytes, len)) {
        ffi_set_error("grass ffi: json argument is outside module memory");
        return NULL;
    }
    if (len > 16u * 1024u * 1024u) {
        ffi_set_error("grass ffi: json argument over 16 MiB");
        return NULL;
    }
    const char *error;
    size_t error_pos;
    int trailing;
    struct json *value =
        json_parse_text(bytes, len, &error, &error_pos, &trailing);
    if (!value) {
        /* Bounded message: position + parser reason. */
        struct buf b = {0};
        buf_puts(&b, "grass ffi: invalid json argument at byte ");
        buf_put_uint(&b, (uword)error_pos);
        buf_puts(&b, ": ");
        buf_puts(&b, error);
        if (b.len >= sizeof(ffi_error)) b.len = sizeof(ffi_error) - 1;
        memcpy(ffi_error, b.data, b.len);
        ffi_error[b.len] = '\0';
        ffi_error_len = (uint32_t)b.len;
        buf_free(&b);
        return NULL;
    }
    return value;
}

EXPORT char *gr_ffi_json_text(struct json *node) {
    return json_stringify_text(node);
}
