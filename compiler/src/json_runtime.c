/* Grass JSON runtime (v2.2): parser, stringifier, accessors.
 *
 * Linked into a Grass program only when it uses a json_* builtin
 * (codegen writes this file next to the object and the system cc
 * compiles it with the link). The node layout is shared with the
 * Cranelift release helper; see ir.rs:
 *
 *   word 0: refcount
 *   word 1: length (child/entry count; string byte length)
 *   word 2: shape (5 = leaf, 4 = branch)
 *   word 3: kind (0 null, 1 bool, 2 int, 3 string, 4 array,
 *           5 object)
 *   word 4: payload (int/bool value, or owned string copy)
 *   word 5+: array child node pointers, or object [key][child]
 *            pairs in insertion order (keys are owned copies)
 *
 * Ownership: json_parse returns a fresh tree (every node rc=1).
 * json_get/json_at retain the child before returning it, so the
 * result is an owned reference that survives the parent. There
 * is no mutation API, so trees are acyclic and refcounts always
 * reach zero. Strings returned to Grass (json_stringify,
 * json_as_string) are interned in a process-lifetime table:
 * Grass strings are never freed, so returning a fresh malloc'd
 * string per call would leak per call; interning bounds the
 * memory by the number of distinct strings returned, the same
 * trade-off as interned map keys. json_kind returns a literal.
 *
 * Numbers are 64-bit integers only (Grass has no float type):
 * a fraction or exponent is a clean parse error naming the
 * limit, never a silent truncation. Nesting is bounded at 128
 * with a clean error, so adversarial input cannot overflow the
 * stack in parse, stringify or release.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int64_t word;

enum {
    KIND_NULL = 0,
    KIND_BOOL = 1,
    KIND_INT = 2,
    KIND_STRING = 3,
    KIND_ARRAY = 4,
    KIND_OBJECT = 5
};

#define SHAPE_BRANCH 4
#define SHAPE_LEAF 5
#define MAX_DEPTH 128

static void oom(void) {
    puts("grass: out of memory");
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
        default: return "object";
    }
}

/* ---- interned result strings (never freed; see header) ---- */
struct intern_node {
    char *text;
    struct intern_node *next;
};
static struct intern_node *intern_head = NULL;

static const char *intern(const char *text, size_t len) {
    for (struct intern_node *n = intern_head; n; n = n->next) {
        if (strlen(n->text) == len && memcmp(n->text, text, len) == 0)
            return n->text;
    }
    struct intern_node *n = xmalloc(sizeof(*n));
    n->text = xmalloc(len + 1);
    memcpy(n->text, text, len);
    n->text[len] = '\0';
    n->next = intern_head;
    intern_head = n;
    return n->text;
}

/* ---- node construction ---- */
static word *new_node(word kind, word len, word payload, size_t child_words) {
    if (child_words > (SIZE_MAX / sizeof(word)) - 5) oom();
    word *node = xmalloc((5 + child_words) * sizeof(word));
    node[0] = 1; /* refcount */
    node[1] = len;
    node[2] = (kind == KIND_ARRAY || kind == KIND_OBJECT) ? SHAPE_BRANCH
                                                          : SHAPE_LEAF;
    node[3] = kind;
    node[4] = payload;
    return node;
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

/* Parse a JSON string starting at the opening quote. On success
 * returns a malloc'd NUL-terminated copy and its byte length. */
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
    if (p->pos < p->len &&
        (p->s[p->pos] == '.' || p->s[p->pos] == 'e' || p->s[p->pos] == 'E')) {
        p->error_pos = start;
        fail(p, "non-integer numbers are not supported "
                "(Grass numbers are 64-bit integers)");
        p->error_pos = start;
        return NULL;
    }
    if (overflow) {
        p->error_pos = start;
        fail(p, "integer out of range "
                "(Grass numbers are 64-bit integers)");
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
    return new_node(KIND_INT, 0, result, 0);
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
        word *node = new_node(KIND_ARRAY, 0, 0, 0);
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
        word *node = new_node(KIND_ARRAY, (word)kids.count, 0, kids.count);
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
    skip_ws(p);
    if (p->pos < p->len && p->s[p->pos] == '}') {
        p->pos++;
        return new_node(KIND_OBJECT, 0, 0, 0);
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
         * (the same rule as a Grass map literal). */
        size_t existing = SIZE_MAX;
        for (size_t i = 0; i < pairs.count; i += 2) {
            if (strcmp((const char *)(intptr_t)pairs.items[i], key) == 0) {
                existing = i;
                break;
            }
        }
        if (existing != SIZE_MAX) {
            free_tree((word *)(intptr_t)pairs.items[existing + 1]);
            pairs.items[existing + 1] = (word)(intptr_t)child;
            free(key);
        } else {
            children_push(&pairs, (word)(intptr_t)key);
            children_push(&pairs, (word)(intptr_t)child);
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
        word *node = new_node(KIND_OBJECT, (word)(pairs.count / 2), 0,
                              pairs.count);
        memcpy(&node[5], pairs.items, pairs.count * sizeof(word));
        free(pairs.items);
        return node;
    }
fail:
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
        return new_node(KIND_STRING, (word)len, (word)(intptr_t)text, 0);
    }
    if (c == 't') {
        if (consume(p, "true")) return new_node(KIND_BOOL, 0, 1, 0);
        fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'f') {
        if (consume(p, "false")) return new_node(KIND_BOOL, 0, 0, 0);
        fail(p, "unexpected character");
        return NULL;
    }
    if (c == 'n') {
        if (consume(p, "null")) return new_node(KIND_NULL, 0, 0, 0);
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
            printf("grass: json parse error at byte %zu: "
                   "trailing characters after the JSON value\n",
                   p.pos);
            exit(1);
        }
        return value;
    }
    printf("grass: json parse error at byte %zu: %s\n", p.error_pos,
           p.error ? p.error : "invalid JSON");
    exit(1);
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
    char tmp[32];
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
    printf("grass: %s needs %s (found %s)\n", op, want,
           kind_name(node[3]));
    exit(1);
}

const char *grass_json_kind(const word *node) {
    return kind_name(node[3]);
}

word *grass_json_get(word *node, const char *key) {
    if (node[3] != KIND_OBJECT) wrong_kind("json_get", "an object", node);
    for (word i = 0; i < node[1]; i++) {
        if (strcmp((const char *)(intptr_t)node[5 + 2 * i], key) == 0) {
            word *child = (word *)(intptr_t)node[6 + 2 * i];
            child[0]++; /* owned reference for the caller */
            return child;
        }
    }
    printf("grass: json key not found: \"%s\"\n", key);
    exit(1);
}

word grass_json_has(const word *node, const char *key) {
    if (node[3] != KIND_OBJECT) wrong_kind("json_has", "an object", node);
    for (word i = 0; i < node[1]; i++) {
        if (strcmp((const char *)(intptr_t)node[5 + 2 * i], key) == 0)
            return 1;
    }
    return 0;
}

word *grass_json_at(word *node, word index) {
    if (node[3] != KIND_ARRAY) wrong_kind("json_at", "an array", node);
    if (index < 0 || index >= node[1]) {
        printf("grass: json index %lld out of bounds "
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
    if (node[3] != KIND_INT) wrong_kind("json_as_int", "an int", node);
    return node[4];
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
