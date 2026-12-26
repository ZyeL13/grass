/* Grass JSON runtime (v2.2; construction v3.7, json_del and
 * clone v3.16): parser, stringifier, accessors, constructors.
 *
 * Linked into a Grass program only when it uses a json_* builtin
 * (codegen writes this file next to the object and the system cc
 * compiles it with the link). The node layout is shared with the
 * Cranelift release helper; see ir.rs:
 *
 *   word 0: refcount
 *   word 1: length (child/entry count; string byte length)
 *   word 2: shape (5 = leaf; branch = 4 + 2 * depth, where
 *           depth is edges to the deepest leaf, empty
 *           branch/leaf = 0, capped at 128 — v3.7 encodes
 *           the depth here so json_set/json_push check the
 *           cap in O(1) from child headers, never by walking
 *           a shared subtree)
 *   word 3: kind (0 null, 1 bool, 2 int, 3 string, 4 array,
 *           5 object, 6 float)
 *   word 4: payload (int/bool value, owned string copy, or for
 *            objects a heap hash index over the keys, NULL for
 *            small objects; arrays keep 0)
 *   word 5+: array child node pointers, or object [key][child]
 *            pairs in insertion order (keys are owned copies)
 *
 * Object key lookup (duplicate detection at parse time,
 * json_get/json_has) and string interning use open-addressing
 * hash tables with a per-process randomized seed, so externally
 * supplied keys cannot trivially flood one bucket and degrade
 * lookups back to quadratic. The index is ONE allocation
 * (header + slots contiguous), so the release helper freeing
 * a branch node's payload frees the whole index; parse-error
 * cleanup (free_tree) frees it too. (Two allocations leaked
 * the slots array on every release — audit v2.2.2.) Strings in the input must
 * be valid UTF-8; invalid sequences are a clean parse error.
 *
 * Ownership: json_parse returns a fresh tree (every node rc=1).
 * json_get/json_at retain the child before returning it, so the
 * result is an owned reference that survives the parent. The
 * v3.6 error-ergonomics builtins (is_error/error_message/
 * with_context/expect_ok) follow the same rule; see their
 * section at the end of this file. Construction (v3.7, CP2)
 * is functional, like Grass push: json_set/json_push return
 * a shallow copy retaining every child they store, so the
 * original and its aliases never change, a value set into
 * itself becomes a child of the copy (a DAG, never a cycle),
 * and refcounts always reach zero. Strings returned to Grass (json_stringify,
 * json_as_string) are interned in a process-lifetime table:
 * Grass strings are never freed, so returning a fresh malloc'd
 * string per call would leak per call; interning bounds the
 * memory by the number of distinct strings returned, the same
 * trade-off as interned map keys. json_kind returns a literal.
 *
 * Numbers (v3.10, CP5): no fraction/exponent is a 64-bit
 * integer kind; a fraction or exponent is a distinct float
 * kind holding the f64 bit pattern, so 2 and 2.0 stay
 * different values and stringify round-trips each kind.
 * Accessors are strict by kind (json_as_int on a float and
 * json_as_float on an int are clean fatals naming the fix):
 * converting silently would truncate or lose precision.
 * An integer outside i64 and a float overflowing f64 are
 * clean parse errors, never a silent conversion/infinity.
 * Nesting is bounded at 128
 * with a clean error, so adversarial input cannot overflow the
 * stack in parse, stringify or release.
 */
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

typedef int64_t word;

enum {
    KIND_NULL = 0,
    KIND_BOOL = 1,
    KIND_INT = 2,
    KIND_STRING = 3,
    KIND_ARRAY = 4,
    KIND_OBJECT = 5,
    KIND_FLOAT = 6
};

#define SHAPE_LEAF 5
#define MAX_DEPTH 128
#define JSON_STRING_CAP (16u * 1024u * 1024u)

static void oom(void) {
    fflush(stdout); /* merged-pipe ordering (v3.4) */
    fputs("grass: out of memory\n", stderr);
    exit(1);
}

static void *xmalloc(size_t n) {
    void *p = malloc(n ? n : 1);
    if (!p) oom();
    return p;
}

static void *xrealloc(void *p, size_t n) {
    void *q = realloc(p, n ? n : 1);
    if (!q) oom();
    return q;
}

static const char *kind_name(word kind) {
    switch (kind) {
        case KIND_NULL: return "null";
        case KIND_BOOL: return "bool";
        case KIND_INT: return "int";
        case KIND_STRING: return "string";
        case KIND_ARRAY: return "array";
        case KIND_FLOAT: return "float";
        default: return "object";
    }
}

/* ---- seeded hashing ----
 * The seed is drawn once per process from /dev/urandom (with a
 * pointer/time/pid fallback), so keys in externally supplied
 * JSON cannot be precomputed to collide in one bucket. */
static uint64_t hash_seed;
static int hash_seed_ready = 0;

static uint64_t mix64(uint64_t x) {
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return x;
}

static void ensure_hash_seed(void) {
    if (hash_seed_ready) return;
    hash_seed_ready = 1;
    uint64_t seed = 0;
    FILE *f = fopen("/dev/urandom", "rb");
    if (f) {
        size_t got = fread(&seed, 1, sizeof(seed), f);
        fclose(f);
        if (got != sizeof(seed)) seed = 0;
    }
    if (!seed) {
        seed = (uint64_t)(uintptr_t)&hash_seed;
        seed ^= (uint64_t)time(NULL) * 0x9e3779b97f4a7c15ULL;
        seed ^= (uint64_t)(unsigned)getpid() * 0xbf58476d1ce4e5b9ULL;
        seed ^= (uint64_t)clock() * 0x94d049bb133111ebULL;
    }
    hash_seed = mix64(seed ^ 0x9e3779b97f4a7c15ULL);
}

static uint64_t hash_bytes(const char *text, size_t len) {
    ensure_hash_seed();
    uint64_t h = hash_seed ^ (uint64_t)len * 0x9e3779b97f4a7c15ULL;
    for (size_t i = 0; i < len; i++) {
        h ^= (unsigned char)text[i];
        h *= 1099511628211ULL; /* FNV prime */
    }
    return mix64(h);
}

/* ---- interned result strings (never freed; see header) ----
 * Open addressing, power-of-two capacity, grown before the
 * load factor passes 0.7. */
struct intern_entry {
    uint64_t hash;
    char *text; /* NULL = empty slot */
    size_t len;
};
static struct intern_entry *intern_table = NULL;
static size_t intern_cap = 0;
static size_t intern_count = 0;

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
    char *copy = xmalloc(len + 1);
    memcpy(copy, text, len);
    copy[len] = '\0';
    intern_table[i].hash = hash;
    intern_table[i].text = copy;
    intern_table[i].len = len;
    intern_count++;
    return copy;
}

/* ---- object key index ----
 * Stored in an object node's payload word once the object has
 * at least OBJ_INDEX_THRESHOLD entries (smaller objects scan
 * linearly and keep payload 0). Slots hold the entry position
 * (insertion order in the node body is untouched) plus the
 * key hash, so rehashing never re-reads keys. Open addressing,
 * power-of-two capacity, grown before load passes 0.7. */
#define OBJ_INDEX_THRESHOLD 16

struct obj_slot {
    uint64_t hash;
    word entry; /* entry position + 1; 0 = empty */
};
struct obj_index {
    size_t cap;
    size_t count;
    struct obj_slot *slots;
};

/* pairs points at the first key word: key i is pairs[2*i]. It
 * is the parser's growable array during parsing (passed fresh
 * per call, since it may realloc) and &node[5] afterwards. */
static size_t obj_index_lookup(const struct obj_index *idx,
                               const word *pairs, const char *key,
                               uint64_t hash) {
    size_t i = (size_t)hash & (idx->cap - 1);
    while (idx->slots[i].entry) {
        size_t entry = (size_t)idx->slots[i].entry - 1;
        if (idx->slots[i].hash == hash &&
            strcmp((const char *)(intptr_t)pairs[2 * entry], key) == 0)
            return entry;
        i = (i + 1) & (idx->cap - 1);
    }
    return SIZE_MAX;
}

/* The index is a single allocation: header followed by the
 * slots array, so one free(payload) in the Grass release
 * helper releases all of it. Growth reallocates the whole
 * block and returns the (possibly moved) index. */
static struct obj_index *obj_index_alloc(size_t cap) {
    struct obj_index *idx =
        xmalloc(sizeof(*idx) + cap * sizeof(struct obj_slot));
    idx->cap = cap;
    idx->count = 0;
    idx->slots = (struct obj_slot *)(idx + 1);
    memset(idx->slots, 0, cap * sizeof(*idx->slots));
    return idx;
}

static struct obj_index *obj_index_insert(struct obj_index *idx,
                                          uint64_t hash, size_t entry) {
    if ((idx->count + 1) * 10 > idx->cap * 7) {
        struct obj_index *grown = obj_index_alloc(idx->cap * 2);
        for (size_t i = 0; i < idx->cap; i++) {
            if (!idx->slots[i].entry) continue;
            size_t j = (size_t)idx->slots[i].hash & (grown->cap - 1);
            while (grown->slots[j].entry) j = (j + 1) & (grown->cap - 1);
            grown->slots[j] = idx->slots[i];
        }
        grown->count = idx->count;
        free(idx);
        idx = grown;
    }
    size_t i = (size_t)hash & (idx->cap - 1);
    while (idx->slots[i].entry) i = (i + 1) & (idx->cap - 1);
    idx->slots[i].hash = hash;
    idx->slots[i].entry = (word)(entry + 1);
    idx->count++;
    return idx;
}

static struct obj_index *obj_index_build(const word *pairs, size_t count) {
    size_t cap = 32;
    while (count * 10 > cap * 7) cap *= 2;
    struct obj_index *idx = obj_index_alloc(cap);
    for (size_t i = 0; i < count; i++) {
        const char *key = (const char *)(intptr_t)pairs[2 * i];
        idx = obj_index_insert(idx, hash_bytes(key, strlen(key)), i);
    }
    return idx;
}

static void free_obj_index(void *ptr) {
    /* Single allocation (header + slots): one free. */
    free(ptr);
}

/* ---- node construction ---- */
/* Depth of a node from its shape word (see header): leaf 0,
 * branch (shape - 4) / 2. Every JSON source maintains it:
 * the parser computes it bottom-up, sys/http result trees
 * are shallow and stated at their construction sites, and
 * json_set/json_push recompute it from child headers. */
static word node_depth(const word *node) {
    return node[2] == SHAPE_LEAF ? 0 : (node[2] - 4) / 2;
}

static word *new_node(word kind, word len, word payload,
                      size_t child_words, word depth) {
    if (child_words > (SIZE_MAX / sizeof(word)) - 5) oom();
    word *node = xmalloc((5 + child_words) * sizeof(word));
    node[0] = 1; /* refcount */
    node[1] = len;
    node[2] = (kind == KIND_ARRAY || kind == KIND_OBJECT)
                  ? 4 + 2 * depth
                  : SHAPE_LEAF;
    node[3] = kind;
    node[4] = payload;
    return node;
}

/* Depth of a branch over children already in a word array:
 * 0 when empty, else 1 + the deepest child. `stride` is 1
 * for array children, 2 for object [key][child] pairs (the
 * child is the second word). O(children), reading headers
 * only — shared subtrees are never walked. */
static word branch_depth(const word *items, size_t count,
                         size_t stride) {
    word deepest = -1;
    for (size_t i = 0; i < count; i++) {
        word d = node_depth(
            (const word *)(intptr_t)items[stride * i + (stride - 1)]);
        if (d > deepest) deepest = d;
    }
    return deepest + 1;
}

/* Free a fresh parse tree (every node rc=1, children owned).
 * Used only on parse-error cleanup; live values are released by
 * the Grass release helper. Depth is bounded by MAX_DEPTH. */
static void free_tree(word *node) {
    if (!node) return;
    word len = node[1], kind = node[3];
    if (kind == KIND_STRING) {
        free((void *)(intptr_t)node[4]);
    } else if (kind == KIND_ARRAY) {
        for (word i = 0; i < len; i++)
            free_tree((word *)(intptr_t)node[5 + i]);
    } else if (kind == KIND_OBJECT) {
        free_obj_index((void *)(intptr_t)node[4]);
        for (word i = 0; i < len; i++) {
            free((void *)(intptr_t)node[5 + 2 * i]);
            free_tree((word *)(intptr_t)node[6 + 2 * i]);
        }
    }
    free(node);
}

/* ---- parser ---- */
struct parser {
    const unsigned char *s;
    size_t pos;
    size_t len;
    const char *error;
    size_t error_pos;
};

static word *parse_value(struct parser *p, int depth);

static int fail(struct parser *p, const char *msg) {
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

static int consume(struct parser *p, const char *literal) {
    size_t n = strlen(literal);
    if (p->pos + n <= p->len && memcmp(p->s + p->pos, literal, n) == 0) {
        p->pos += n;
        return 1;
    }
    return 0;
}

/* Growable byte buffer for decoded strings. */
struct buf {
    char *data;
    size_t len;
    size_t cap;
};

static void buf_push(struct buf *b, const char *bytes, size_t n) {
    if (b->len + n + 1 > b->cap) {
        size_t cap = b->cap ? b->cap : 32;
        while (cap < b->len + n + 1) {
            if (cap > SIZE_MAX / 2) oom();
            cap *= 2;
        }
        b->data = xrealloc(b->data, cap);
        b->cap = cap;
    }
    memcpy(b->data + b->len, bytes, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void buf_putc(struct buf *b, char c) { buf_push(b, &c, 1); }

static int hex_digit(unsigned char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static int parse_hex4(struct parser *p, unsigned *out) {
    if (p->pos + 4 > p->len) return fail(p, "invalid unicode escape");
    unsigned v = 0;
    for (int i = 0; i < 4; i++) {
        int d = hex_digit(p->s[p->pos + i]);
        if (d < 0) return fail(p, "invalid unicode escape");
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

/* Length of the valid UTF-8 sequence at s[0..avail), or 0 if
 * invalid. Strict (RFC 3629): rejects lone continuation bytes,
 * overlong forms (0xC0/0xC1 leads, restricted second byte after
 * 0xE0/0xF0), UTF-8-encoded surrogates (0xED with second byte
 * above 0x9F), code points above U+10FFFF (0xF4 with second
 * byte above 0x8F, 0xF5-0xFF leads) and truncated sequences. */
static size_t utf8_seq_len(const unsigned char *s, size_t avail) {
    unsigned char c = s[0];
    size_t n;
    unsigned char lo = 0x80, hi = 0xBF; /* second-byte range */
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

/* Parse a JSON string starting at the opening quote. On success
 * returns a malloc'd NUL-terminated copy and its byte length.
 * Raw bytes must be valid UTF-8 (valid multi-byte sequences
 * pass through byte-exact); \u escapes are decoded as before. */
static char *parse_string(struct parser *p, size_t *out_len) {
    p->pos++; /* opening quote */
    struct buf b = {0};
    for (;;) {
        if (p->pos >= p->len) {
            fail(p, "unterminated string");
            free(b.data);
            return NULL;
        }
        unsigned char c = p->s[p->pos++];
        if (c == '"') break;
        if (c < 0x20) {
            p->pos--;
            fail(p, "control character in string");
            free(b.data);
            return NULL;
        }
        if (c >= 0x80) {
            size_t start = p->pos - 1;
            size_t n = utf8_seq_len(p->s + start, p->len - start);
            if (!n) {
                p->pos = start;
                fail(p, "invalid UTF-8 in string");
                free(b.data);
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
            fail(p, "unterminated string");
            free(b.data);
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
                if (!parse_hex4(p, &cp)) { free(b.data); return NULL; }
                if (cp >= 0xD800 && cp <= 0xDBFF) {
                    /* High surrogate: a low one must follow. */
                    if (p->pos + 2 > p->len || p->s[p->pos] != '\\' ||
                        p->s[p->pos + 1] != 'u') {
                        fail(p, "invalid unicode escape");
                        free(b.data);
                        return NULL;
                    }
                    p->pos += 2;
                    unsigned lo;
                    if (!parse_hex4(p, &lo)) { free(b.data); return NULL; }
                    if (lo < 0xDC00 || lo > 0xDFFF) {
                        fail(p, "invalid unicode escape");
                        free(b.data);
                        return NULL;
                    }
                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
                    fail(p, "invalid unicode escape");
                    free(b.data);
                    return NULL;
                }
                if (cp == 0) {
                    fail(p, "string contains a NUL character "
                            "(Grass strings cannot hold NUL)");
                    free(b.data);
                    return NULL;
                }
                buf_put_utf8(&b, cp);
                break;
            }
            default:
                p->pos--;
                fail(p, "invalid escape in string");
                free(b.data);
                return NULL;
        }
    }
    if (!b.data) {
        b.data = xmalloc(1);
        b.data[0] = '\0';
    }
    *out_len = b.len;
    return b.data;
}

static word *parse_number(struct parser *p) {
    size_t start = p->pos;
    int negative = 0;
    if (p->s[p->pos] == '-') {
        negative = 1;
        p->pos++;
        if (p->pos >= p->len) {
            fail(p, "invalid number");
            return NULL;
        }
    }
    /* Magnitude limit: 2^63 for negatives (i64 min), 2^63-1 else. */
    unsigned long long limit = negative ? 9223372036854775808ULL
                                        : 9223372036854775807ULL;
    unsigned long long value = 0;
    int overflow = 0;
    if (p->s[p->pos] == '0') {
        p->pos++;
        if (p->pos < p->len && p->s[p->pos] >= '0' && p->s[p->pos] <= '9') {
            fail(p, "invalid number");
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
        fail(p, "invalid number");
        return NULL;
    }
    /* Fraction and/or exponent (v3.10, CP5): a distinct float
     * kind. Grammar is strict JSON: '.' needs a digit after
     * it, 'e'/'E' an optional sign then a digit. The integer
     * magnitude overflow above is irrelevant here (1e999 is
     * judged as a float, 999...9.0 likewise). */
    int is_float = 0;
    if (p->pos < p->len && p->s[p->pos] == '.') {
        is_float = 1;
        p->pos++;
        if (p->pos >= p->len || p->s[p->pos] < '0' ||
            p->s[p->pos] > '9') {
            fail(p, "invalid number");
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
            fail(p, "invalid number");
            return NULL;
        }
        while (p->pos < p->len && p->s[p->pos] >= '0' &&
               p->s[p->pos] <= '9')
            p->pos++;
    }
    if (is_float) {
        /* The validated token is a prefix of the NUL-terminated
         * input and the next character cannot extend a JSON
         * number, so strtod stops exactly at the token end.
         * Correctly rounded by libc; -0.0 keeps its sign.
         * Underflow to a subnormal or zero is accepted. */
        double x = strtod((const char *)p->s + start, NULL);
        if (isinf(x)) {
            p->error_pos = start;
            fail(p, "float out of range "
                    "(Grass floats are finite 64-bit f64, up to "
                    "about 1.7976931348623157e308)");
            p->error_pos = start;
            return NULL;
        }
        word bits;
        memcpy(&bits, &x, sizeof bits);
        return new_node(KIND_FLOAT, 0, bits, 0, 0);
    }
    if (overflow) {
        p->error_pos = start;
        fail(p, "integer out of range "
                "(Grass integers are 64-bit; write a fraction "
                "or exponent for a float)");
        p->error_pos = start;
        return NULL;
    }
    word result;
    if (negative) {
        result = (value == 9223372036854775808ULL) ? INT64_MIN
                                                   : -(word)value;
    } else {
        result = (word)value;
    }
    return new_node(KIND_INT, 0, result, 0, 0);
}

struct children {
    word *items; /* child pointers (array) or key/child pairs */
    size_t count;
    size_t cap;
};

static void children_push(struct children *c, word item) {
    if (c->count == c->cap) {
        c->cap = c->cap ? c->cap * 2 : 8;
        c->items = xrealloc(c->items, c->cap * sizeof(word));
    }
    c->items[c->count++] = item;
}

static word *parse_array(struct parser *p, int depth) {
    p->pos++; /* [ */
    struct children kids = {0};
    skip_ws(p);
    if (p->pos < p->len && p->s[p->pos] == ']') {
        p->pos++;
        word *node = new_node(KIND_ARRAY, 0, 0, 0, 0);
        return node;
    }
    for (;;) {
        word *child = parse_value(p, depth + 1);
        if (!child) goto fail;
        children_push(&kids, (word)(intptr_t)child);
        skip_ws(p);
        if (p->pos >= p->len) {
            fail(p, "unexpected end of input");
            goto fail;
        }
        if (p->s[p->pos] == ',') {
            p->pos++;
            continue;
        }
        if (p->s[p->pos] == ']') {
            p->pos++;
            break;
        }
        fail(p, "expected ',' or ']' in array");
        goto fail;
    }
    {
        word *node = new_node(KIND_ARRAY, (word)kids.count, 0,
                              kids.count,
                              branch_depth(kids.items, kids.count, 1));
        memcpy(&node[5], kids.items, kids.count * sizeof(word));
        free(kids.items);
        return node;
    }
fail:
    for (size_t i = 0; i < kids.count; i++)
        free_tree((word *)(intptr_t)kids.items[i]);
    free(kids.items);
    return NULL;
}

static word *parse_object(struct parser *p, int depth) {
    p->pos++; /* { */
    struct children pairs = {0}; /* alternating key, child */
    struct obj_index *index = NULL; /* built at the threshold */
    skip_ws(p);
    if (p->pos < p->len && p->s[p->pos] == '}') {
        p->pos++;
        return new_node(KIND_OBJECT, 0, 0, 0, 0);
    }
    for (;;) {
        skip_ws(p);
        if (p->pos >= p->len || p->s[p->pos] != '"') {
            fail(p, "expected a string key in object");
            goto fail;
        }
        size_t key_len;
        char *key = parse_string(p, &key_len);
        if (!key) goto fail;
        skip_ws(p);
        if (p->pos >= p->len || p->s[p->pos] != ':') {
            free(key);
            fail(p, "expected ':' after object key");
            goto fail;
        }
        p->pos++;
        word *child = parse_value(p, depth + 1);
        if (!child) {
            free(key);
            goto fail;
        }
        /* Duplicate key: last value wins, first position kept
         * (the same rule as a Grass map literal). Small objects
         * scan linearly; at the threshold an index is built and
         * duplicate detection (and later json_get/json_has)
         * goes through it, keeping parse ~linear. */
        size_t existing = SIZE_MAX;
        uint64_t key_hash = 0;
        if (index) {
            key_hash = hash_bytes(key, key_len);
            size_t entry = obj_index_lookup(index, pairs.items, key,
                                            key_hash);
            if (entry != SIZE_MAX) existing = 2 * entry;
        } else {
            for (size_t i = 0; i < pairs.count; i += 2) {
                if (strcmp((const char *)(intptr_t)pairs.items[i],
                           key) == 0) {
                    existing = i;
                    break;
                }
            }
        }
        if (existing != SIZE_MAX) {
            free_tree((word *)(intptr_t)pairs.items[existing + 1]);
            pairs.items[existing + 1] = (word)(intptr_t)child;
            free(key);
        } else {
            size_t entry = pairs.count / 2;
            children_push(&pairs, (word)(intptr_t)key);
            children_push(&pairs, (word)(intptr_t)child);
            if (index) {
                index = obj_index_insert(index, key_hash, entry);
            } else if (entry + 1 >= OBJ_INDEX_THRESHOLD) {
                index = obj_index_build(pairs.items, entry + 1);
            }
        }
        skip_ws(p);
        if (p->pos >= p->len) {
            fail(p, "unexpected end of input");
            goto fail;
        }
        if (p->s[p->pos] == ',') {
            p->pos++;
            continue;
        }
        if (p->s[p->pos] == '}') {
            p->pos++;
            break;
        }
        fail(p, "expected ',' or '}' in object");
        goto fail;
    }
    {
        word *node = new_node(
            KIND_OBJECT, (word)(pairs.count / 2),
            (word)(intptr_t)index, pairs.count,
            branch_depth(pairs.items, pairs.count / 2, 2));
        memcpy(&node[5], pairs.items, pairs.count * sizeof(word));
        free(pairs.items);
        return node;
    }
fail:
    free_obj_index(index);
    for (size_t i = 0; i < pairs.count; i += 2) {
        free((void *)(intptr_t)pairs.items[i]);
        free_tree((word *)(intptr_t)pairs.items[i + 1]);
    }
    free(pairs.items);
    return NULL;
}

static word *parse_value(struct parser *p, int depth) {
    if (depth > MAX_DEPTH) {
        fail(p, "nesting too deep (limit 128)");
        return NULL;
    }
    skip_ws(p);
    if (p->pos >= p->len) {
        fail(p, "unexpected end of input");
        return NULL;
    }
    unsigned char c = p->s[p->pos];
    if (c == '{') return parse_object(p, depth);
    if (c == '[') return parse_array(p, depth);
    if (c == '"') {
        size_t len;
        char *text = parse_string(p, &len);
        if (!text) return NULL;
        return new_node(KIND_STRING, (word)len, (word)(intptr_t)text, 0, 0);
    }
    if (c == 't') {
        if (consume(p, "true")) return new_node(KIND_BOOL, 0, 1, 0, 0);
        fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'f') {
        if (consume(p, "false")) return new_node(KIND_BOOL, 0, 0, 0, 0);
        fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'n') {
        if (consume(p, "null")) return new_node(KIND_NULL, 0, 0, 0, 0);
        fail(p, "unexpected character");
        return NULL;
    }
    if (c == '-' || (c >= '0' && c <= '9')) return parse_number(p);
    fail(p, "unexpected character");
    return NULL;
}

word *grass_json_parse(const char *text) {
    struct parser p = {(const unsigned char *)text, 0, strlen(text),
                       NULL, 0};
    word *value = parse_value(&p, 0);
    if (value) {
        skip_ws(&p);
        if (p.pos != p.len) {
            free_tree(value);
            fflush(stdout);
            fprintf(stderr, "grass: json parse error at byte %zu: "
                   "trailing characters after the JSON value\n",
                   p.pos);
            exit(1);
        }
        return value;
    }
    fflush(stdout);
    fprintf(stderr, "grass: json parse error at byte %zu: %s\n", p.error_pos,
           p.error ? p.error : "invalid JSON");
    exit(1);
}

/* ---- float formatting (v3.10, CP5) ----
 * The same shortest-round-trip algorithm as float_runtime.c
 * (print) and harness/oracle.py, so print, json_stringify
 * and the oracle agree byte for byte and a float always
 * stringifies with a fraction or exponent (2.0, 1e+16),
 * preserving its kind on reparse. Float nodes are always
 * finite (parse rejects overflow, json_from_float rejects
 * non-finite), so stringify never emits invalid JSON. */
static double bits_to_double(word bits) {
    double x;
    memcpy(&x, &bits, sizeof x);
    return x;
}

static word double_to_bits(double x) {
    word bits;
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

/* ---- stringify ---- */
static void write_escaped(struct buf *b, const char *text) {
    buf_putc(b, '"');
    for (const unsigned char *s = (const unsigned char *)text; *s; s++) {
        unsigned char c = *s;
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
                    char tmp[8];
                    int n = snprintf(tmp, sizeof(tmp), "\\u%04x", c);
                    buf_push(b, tmp, (size_t)n);
                } else {
                    buf_putc(b, (char)c);
                }
        }
    }
    buf_putc(b, '"');
}

static void write_value(struct buf *b, const word *node) {
    word len = node[1], kind = node[3];
    char tmp[64];
    switch (kind) {
        case KIND_NULL:
            buf_push(b, "null", 4);
            break;
        case KIND_BOOL:
            if (node[4]) buf_push(b, "true", 4);
            else buf_push(b, "false", 5);
            break;
        case KIND_INT: {
            int n = snprintf(tmp, sizeof(tmp), "%lld",
                             (long long)node[4]);
            buf_push(b, tmp, (size_t)n);
            break;
        }
        case KIND_FLOAT: {
            format_float(bits_to_double(node[4]), tmp, sizeof(tmp));
            buf_push(b, tmp, strlen(tmp));
            break;
        }
        case KIND_STRING:
            write_escaped(b, (const char *)(intptr_t)node[4]);
            break;
        case KIND_ARRAY:
            buf_putc(b, '[');
            for (word i = 0; i < len; i++) {
                if (i) buf_putc(b, ',');
                write_value(b, (const word *)(intptr_t)node[5 + i]);
            }
            buf_putc(b, ']');
            break;
        default: /* object */
            buf_putc(b, '{');
            for (word i = 0; i < len; i++) {
                if (i) buf_putc(b, ',');
                write_escaped(b, (const char *)(intptr_t)node[5 + 2 * i]);
                buf_putc(b, ':');
                write_value(b,
                            (const word *)(intptr_t)node[6 + 2 * i]);
            }
            buf_putc(b, '}');
            break;
    }
}

const char *grass_json_stringify(const word *node) {
    struct buf b = {0};
    write_value(&b, node);
    const char *result = intern(b.data ? b.data : "", b.len);
    free(b.data);
    return result;
}

/* ---- accessors ---- */
static void wrong_kind(const char *op, const char *want,
                       const word *node) {
    fflush(stdout);
    fprintf(stderr, "grass: %s needs %s (found %s)\n", op, want,
           kind_name(node[3]));
    exit(1);
}

const char *grass_json_kind(const word *node) {
    return kind_name(node[3]);
}

/* Entry position of key in an object node, or SIZE_MAX. Uses
 * the payload hash index when present, else a linear scan
 * (small objects only, by construction). */
static size_t obj_find(const word *node, const char *key) {
    const struct obj_index *index =
        (const struct obj_index *)(intptr_t)node[4];
    if (index) {
        return obj_index_lookup(index, &node[5], key,
                                hash_bytes(key, strlen(key)));
    }
    for (word i = 0; i < node[1]; i++) {
        if (strcmp((const char *)(intptr_t)node[5 + 2 * i], key) == 0)
            return (size_t)i;
    }
    return SIZE_MAX;
}

word *grass_json_get(word *node, const char *key) {
    if (node[3] != KIND_OBJECT) wrong_kind("json_get", "an object", node);
    size_t entry = obj_find(node, key);
    if (entry != SIZE_MAX) {
        word *child = (word *)(intptr_t)node[6 + 2 * (word)entry];
        child[0]++; /* owned reference for the caller */
        return child;
    }
    fflush(stdout);
    fprintf(stderr, "grass: json key not found: \"%s\"\n", key);
    exit(1);
}

word grass_json_has(const word *node, const char *key) {
    if (node[3] != KIND_OBJECT) wrong_kind("json_has", "an object", node);
    return obj_find(node, key) != SIZE_MAX ? 1 : 0;
}

word *grass_json_at(word *node, word index) {
    if (node[3] != KIND_ARRAY) wrong_kind("json_at", "an array", node);
    if (index < 0 || index >= node[1]) {
        fflush(stdout);
        fprintf(stderr, "grass: json index %lld out of bounds "
               "(array length %lld)\n",
               (long long)index, (long long)node[1]);
        exit(1);
    }
    word *child = (word *)(intptr_t)node[5 + index];
    child[0]++; /* owned reference for the caller */
    return child;
}

word grass_json_len(const word *node) {
    if (node[3] != KIND_ARRAY && node[3] != KIND_OBJECT)
        wrong_kind("json_len", "an array or object", node);
    return node[1];
}

word grass_json_as_int(const word *node) {
    if (node[3] == KIND_FLOAT) {
        /* Strict by kind (CP5): converting would truncate /
         * saturate silently, so name the explicit fix. */
        fflush(stdout);
        fputs("grass: json_as_int needs an int (found float; "
              "use json_as_float(v), then float_to_int(...) if "
              "truncation is intended)\n", stderr);
        exit(1);
    }
    if (node[3] != KIND_INT) wrong_kind("json_as_int", "an int", node);
    return node[4];
}

word grass_json_as_float(const word *node) {
    if (node[3] == KIND_INT) {
        fflush(stdout);
        fputs("grass: json_as_float needs a float (found int; "
              "use to_float(json_as_int(v)) if conversion is "
              "intended)\n", stderr);
        exit(1);
    }
    if (node[3] != KIND_FLOAT)
        wrong_kind("json_as_float", "a float", node);
    return node[4]; /* f64 bit pattern in the scalar word */
}

const char *grass_json_as_string(const word *node) {
    if (node[3] != KIND_STRING)
        wrong_kind("json_as_string", "a string", node);
    const char *text = (const char *)(intptr_t)node[4];
    return intern(text, strlen(text));
}

word grass_json_as_bool(const word *node) {
    if (node[3] != KIND_BOOL) wrong_kind("json_as_bool", "a bool", node);
    return node[4];
}

word grass_json_is_null(const word *node) {
    return node[3] == KIND_NULL ? 1 : 0;
}

/* ---- construction (v3.7, CP2) ----
 * json_obj/json_arr/json_null/json_from_* allocate a fresh
 * node (rc=1). json_set/json_push are functional, like
 * Grass push(a, v): each returns a shallow copy of the base
 * retaining every child it stores (copied children and the
 * new value), so the base and its aliases are unchanged, a
 * stored value survives its own variable being reassigned,
 * and setting a value into itself stores the old value as a
 * child of the copy — a DAG, never a cycle, so refcounts
 * still reach zero and stringify/release terminate. There
 * is deliberately no in-place mutation: alias-visible
 * writes plus a self-store would create exactly the cycle
 * RC cannot reclaim.
 *
 * Bounds, consistent with the existing JSON limits: the
 * result depth (edges to the deepest leaf) is capped at
 * MAX_DEPTH 128, the same limit json_parse enforces, so a
 * constructed value stringifies/releases within the same
 * stack bound as a parsed one; a constructed string leaf
 * and a json_set key are capped at 16 MiB like other string
 * results (exactly the cap succeeds). Over either bound is
 * a clean fatal naming the op, stdout flushed first, exit
 * 1 — the same convention as wrong-kind access above.
 * There is no element/entry count cap, matching json_parse,
 * Grass array push and map insert; the copy is O(children)
 * per call, so building by repeated json_push/json_set is
 * O(n^2) in the final size, stated in README like push.
 * Allocation failure is the existing clean OOM fatal. */

static void construct_fatal(const char *message) {
    fflush(stdout); /* merged-pipe ordering (v3.4) */
    fputs(message, stderr);
    exit(1);
}

static char *dup_bytes(const char *text, size_t len) {
    char *copy = xmalloc(len + 1);
    memcpy(copy, text, len);
    copy[len] = '\0';
    return copy;
}

word *grass_json_obj(void) {
    return new_node(KIND_OBJECT, 0, 0, 0, 0);
}

word *grass_json_arr(void) {
    return new_node(KIND_ARRAY, 0, 0, 0, 0);
}

word *grass_json_null(void) {
    return new_node(KIND_NULL, 0, 0, 0, 0);
}

word *grass_json_from_string(const char *text) {
    size_t len = strlen(text);
    if (len > JSON_STRING_CAP)
        construct_fatal(
            "grass: json_from_string result too large (limit 16 MiB)\n");
    return new_node(KIND_STRING, (word)len,
                    (word)(intptr_t)dup_bytes(text, len), 0, 0);
}

word *grass_json_from_int(word value) {
    return new_node(KIND_INT, 0, value, 0, 0);
}

word *grass_json_from_float(word bits) {
    /* JSON has no inf/nan (CP5): refuse rather than emit a
     * value stringify could not write as valid JSON. */
    if (!isfinite(bits_to_double(bits)))
        construct_fatal(
            "grass: json_from_float needs a finite float "
            "(JSON has no inf/nan; check the value before "
            "constructing)\n");
    return new_node(KIND_FLOAT, 0, bits, 0, 0);
}

word *grass_json_from_bool(word value) {
    return new_node(KIND_BOOL, 0, value ? 1 : 0, 0, 0);
}

word *grass_json_push(word *node, word *value) {
    if (node[3] != KIND_ARRAY) wrong_kind("json_push", "an array", node);
    /* Result depth from child headers only: the deepest
     * existing child is node_depth(node) - 1 (or none), the
     * new child is value. Exact, O(1) beyond the copy. */
    word deepest = node_depth(value);
    if (node[1] > 0 && node_depth(node) - 1 > deepest)
        deepest = node_depth(node) - 1;
    if (deepest + 1 > MAX_DEPTH)
        construct_fatal("grass: json_push result too deep (limit 128)\n");
    word *result = new_node(KIND_ARRAY, node[1] + 1, 0,
                            (size_t)(node[1] + 1), deepest + 1);
    for (word i = 0; i < node[1]; i++) {
        word *child = (word *)(intptr_t)node[5 + i];
        child[0]++; /* the copy owns a reference */
        result[5 + i] = (word)(intptr_t)child;
    }
    value[0]++; /* the copy owns a reference */
    result[5 + node[1]] = (word)(intptr_t)value;
    return result;
}

word *grass_json_set(word *node, const char *key, word *value) {
    if (node[3] != KIND_OBJECT)
        wrong_kind("json_set", "an object", node);
    size_t key_len = strlen(key);
    if (key_len > JSON_STRING_CAP)
        construct_fatal("grass: json_set key too large (limit 16 MiB)\n");
    size_t entry = obj_find(node, key);
    word result_len = node[1] + (entry == SIZE_MAX ? 1 : 0);
    /* Result depth exact from child headers: the deepest
     * retained child (a replaced entry no longer counts)
     * or the new value, whichever is deeper. O(entries),
     * the same order as the copy below. */
    word deepest = node_depth(value);
    for (word i = 0; i < node[1]; i++) {
        if ((size_t)i == entry) continue;
        word d = node_depth((const word *)(intptr_t)node[6 + 2 * i]);
        if (d > deepest) deepest = d;
    }
    if (deepest + 1 > MAX_DEPTH)
        construct_fatal("grass: json_set result too deep (limit 128)\n");
    word *result = new_node(KIND_OBJECT, result_len, 0,
                            (size_t)(2 * result_len), deepest + 1);
    for (word i = 0; i < node[1]; i++) {
        const char *old_key = (const char *)(intptr_t)node[5 + 2 * i];
        result[5 + 2 * i] =
            (word)(intptr_t)dup_bytes(old_key, strlen(old_key));
        word *child = (size_t)i == entry
                          ? value
                          : (word *)(intptr_t)node[6 + 2 * i];
        child[0]++; /* the copy owns a reference */
        result[6 + 2 * i] = (word)(intptr_t)child;
    }
    if (entry == SIZE_MAX) {
        result[5 + 2 * node[1]] =
            (word)(intptr_t)dup_bytes(key, key_len);
        value[0]++; /* the copy owns a reference */
        result[6 + 2 * node[1]] = (word)(intptr_t)value;
    }
    /* Same hash-index rule as the parser: at the threshold
     * the copy carries an index over its own key copies, so
     * json_get/json_has stay ~linear on constructed objects
     * and the release helper frees it with the node. */
    if (result_len >= OBJ_INDEX_THRESHOLD) {
        result[4] = (word)(intptr_t)obj_index_build(
            &result[5], (size_t)result_len);
    }
    return result;
}

/* ---- error ergonomics (v3.6, CP1) ----
 * An error value is an object whose "error" entry is a
 * string: {"error": "msg"}, the shape every host/network
 * failure already returns. Extra entries do not disqualify
 * it; a non-object, a missing key, or a non-string "error"
 * entry is not an error value. Ownership follows the
 * accessors above: error_message interns like
 * json_as_string, with_context returns a fresh owned tree
 * when it adds context and retains its argument when it
 * passes it through, and expect_ok retains its argument on
 * the success path, so every JSON result is one owned
 * reference the caller releases exactly once. */

/* The message of an error value, or NULL if node is not
 * one. *out_len is the message byte length (node[1] of the
 * string child; Grass strings hold no NUL). */
static const char *error_message_of(const word *node, size_t *out_len) {
    if (node[3] != KIND_OBJECT) return NULL;
    size_t entry = obj_find(node, "error");
    if (entry == SIZE_MAX) return NULL;
    const word *child = (const word *)(intptr_t)node[6 + 2 * (word)entry];
    if (child[3] != KIND_STRING) return NULL;
    *out_len = (size_t)child[1];
    return (const char *)(intptr_t)child[4];
}

word grass_is_error(const word *node) {
    size_t len;
    return error_message_of(node, &len) ? 1 : 0;
}

const char *grass_error_message(const word *node) {
    size_t len;
    const char *message = error_message_of(node, &len);
    if (!message) return intern("", 0);
    return intern(message, len);
}

word *grass_with_context(word *node, const char *ctx) {
    size_t msg_len;
    const char *message = error_message_of(node, &msg_len);
    if (!message || ctx[0] == '\0') {
        node[0]++; /* owned reference for the caller */
        return node;
    }
    size_t ctx_len = strlen(ctx);
    /* The constructed "ctx: msg" is capped at 16 MiB like
     * other string results; exactly the cap succeeds. The
     * checks are ordered so no addition can overflow. */
    if (ctx_len > JSON_STRING_CAP || msg_len > JSON_STRING_CAP ||
        ctx_len + 2 > JSON_STRING_CAP - msg_len) {
        fflush(stdout);
        fputs("grass: with_context result too large (limit 16 MiB)\n",
              stderr);
        exit(1);
    }
    size_t total = ctx_len + 2 + msg_len;
    char *joined = xmalloc(total + 1);
    memcpy(joined, ctx, ctx_len);
    memcpy(joined + ctx_len, ": ", 2);
    memcpy(joined + ctx_len + 2, message, msg_len);
    joined[total] = '\0';
    /* A fresh {"error": "ctx: msg"} tree (extra entries of
     * the original are not carried over), built like
     * sys_runtime.c's result_error: owned key copy, owned
     * message string, no hash index for one entry. */
    char *key = xmalloc(6);
    memcpy(key, "error", 6);
    word *leaf = new_node(KIND_STRING, (word)total,
                          (word)(intptr_t)joined, 0, 0);
    word *result = new_node(KIND_OBJECT, 1, 0, 2, 1);
    result[5] = (word)(intptr_t)key;
    result[6] = (word)(intptr_t)leaf;
    return result;
}

word *grass_expect_ok(word *node, const char *ctx) {
    size_t msg_len;
    const char *message = error_message_of(node, &msg_len);
    if (!message) {
        node[0]++; /* owned reference for the caller */
        return node;
    }
    /* The one explicit fatal in the error-ergonomics set:
     * the caller asked to stop here. Flush stdout first so
     * a merged 2>&1 pipe keeps earlier output ahead of the
     * fatal (v3.4 ordering rule). */
    fflush(stdout);
    if (ctx[0] != '\0')
        fprintf(stderr, "grass: %s: %s\n", ctx, message);
    else
        fprintf(stderr, "grass: %s\n", message);
    exit(1);
}

/* ---- json_del + clone (v3.16) ----
 * json_del(obj, key) is functional like json_set: a shallow
 * copy without the entry, children retained, order of the
 * rest preserved, depth recomputed from the remaining
 * children. A missing key is still a copy, never an error
 * (deleting what is not there changes nothing, and the
 * result must not alias the base's top level). The key cap
 * matches json_set's. The hash index is rebuilt at the
 * usual threshold, so deleting down across it drops the
 * index like the map runtime's rebuild does.
 *
 * grass_json_clone is the JSON leg of clone(x) (see
 * clone_runtime.c): a deep copy with sharing preserved by
 * memo, so a DAG from repeated json_set self-store clones
 * in time linear in distinct nodes. String leaves and
 * object keys are fresh copies; shape (hence depth) is
 * preserved exactly. */
word *grass_json_del(word *node, const char *key) {
    if (node[3] != KIND_OBJECT)
        wrong_kind("json_del", "an object", node);
    if (strlen(key) > JSON_STRING_CAP)
        construct_fatal("grass: json_del key too large (limit 16 MiB)\n");
    size_t entry = obj_find(node, key);
    word result_len = node[1] - (entry == SIZE_MAX ? 0 : 1);
    word deepest = -1;
    for (word i = 0; i < node[1]; i++) {
        if ((size_t)i == entry) continue;
        word d = node_depth((const word *)(intptr_t)node[6 + 2 * i]);
        if (d > deepest) deepest = d;
    }
    word *result = new_node(KIND_OBJECT, result_len, 0,
                            (size_t)(2 * result_len), deepest + 1);
    word out = 0;
    for (word i = 0; i < node[1]; i++) {
        if ((size_t)i == entry) continue;
        const char *old_key = (const char *)(intptr_t)node[5 + 2 * i];
        result[5 + 2 * out] =
            (word)(intptr_t)dup_bytes(old_key, strlen(old_key));
        word *child = (word *)(intptr_t)node[6 + 2 * i];
        child[0]++; /* the copy owns a reference */
        result[6 + 2 * out] = (word)(intptr_t)child;
        out++;
    }
    if (result_len >= OBJ_INDEX_THRESHOLD) {
        result[4] = (word)(intptr_t)obj_index_build(
            &result[5], (size_t)result_len);
    }
    return result;
}

struct clone_memo_entry {
    word *from; /* NULL = empty slot */
    word *to;
};
struct clone_memo {
    struct clone_memo_entry *entries;
    size_t cap;
    size_t count;
};

static word *clone_memo_find(const struct clone_memo *memo,
                             const word *from) {
    size_t i = (size_t)mix64((uint64_t)(uintptr_t)from) & (memo->cap - 1);
    while (memo->entries[i].from) {
        if (memo->entries[i].from == from) return memo->entries[i].to;
        i = (i + 1) & (memo->cap - 1);
    }
    return NULL;
}

static void clone_memo_insert(struct clone_memo *memo, word *from,
                              word *to) {
    if ((memo->count + 1) * 10 > memo->cap * 7) {
        size_t cap = memo->cap * 2;
        struct clone_memo_entry *entries =
            xmalloc(cap * sizeof(*entries));
        memset(entries, 0, cap * sizeof(*entries));
        for (size_t i = 0; i < memo->cap; i++) {
            if (!memo->entries[i].from) continue;
            size_t j =
                (size_t)mix64((uint64_t)(uintptr_t)memo->entries[i].from) &
                (cap - 1);
            while (entries[j].from) j = (j + 1) & (cap - 1);
            entries[j] = memo->entries[i];
        }
        free(memo->entries);
        memo->entries = entries;
        memo->cap = cap;
    }
    size_t i = (size_t)mix64((uint64_t)(uintptr_t)from) & (memo->cap - 1);
    while (memo->entries[i].from) i = (i + 1) & (memo->cap - 1);
    memo->entries[i].from = from;
    memo->entries[i].to = to;
    memo->count++;
}

static word *clone_node(struct clone_memo *memo, word *node) {
    word *seen = clone_memo_find(memo, node);
    if (seen) {
        seen[0]++; /* this reference owns a count */
        return seen;
    }
    word len = node[1], kind = node[3];
    if (kind == KIND_STRING) {
        word *copy = new_node(
            KIND_STRING, len,
            (word)(intptr_t)dup_bytes(
                (const char *)(intptr_t)node[4], (size_t)len),
            0, 0);
        clone_memo_insert(memo, node, copy);
        return copy;
    }
    if (kind != KIND_ARRAY && kind != KIND_OBJECT) {
        /* Leaf int/float/bool/null: payload is a plain value. */
        word *copy = new_node(kind, len, node[4], 0, 0);
        clone_memo_insert(memo, node, copy);
        return copy;
    }
    int is_object = kind == KIND_OBJECT;
    word *copy = new_node(kind, len, 0,
                          (size_t)(is_object ? 2 * len : len),
                          node_depth(node));
    /* Memoise before cloning children (see clone_runtime.c). */
    clone_memo_insert(memo, node, copy);
    for (word i = 0; i < len; i++) {
        if (is_object) {
            const char *old_key = (const char *)(intptr_t)node[5 + 2 * i];
            copy[5 + 2 * i] =
                (word)(intptr_t)dup_bytes(old_key, strlen(old_key));
            copy[6 + 2 * i] = (word)(intptr_t)clone_node(
                memo, (word *)(intptr_t)node[6 + 2 * i]);
        } else {
            copy[5 + i] = (word)(intptr_t)clone_node(
                memo, (word *)(intptr_t)node[5 + i]);
        }
    }
    if (is_object && len >= OBJ_INDEX_THRESHOLD) {
        copy[4] = (word)(intptr_t)obj_index_build(&copy[5], (size_t)len);
    }
    return copy;
}

word *grass_json_clone(word *node) {
    struct clone_memo memo;
    memo.cap = 64;
    memo.count = 0;
    memo.entries = xmalloc(memo.cap * sizeof(*memo.entries));
    memset(memo.entries, 0, memo.cap * sizeof(*memo.entries));
    word *copy = clone_node(&memo, node);
    free(memo.entries);
    return copy;
}
