/* Grass clone runtime (v3.16): clone(x), a deep copy of an
 * array, map or JSON value.
 *
 * Linked into a Grass program only when it uses clone(...)
 * (codegen writes this file next to the object and the system
 * cc compiles it with the link; the JSON runtime is linked
 * alongside, for JSON children). The block layouts are shared
 * with the Cranelift release helper; see ir.rs:
 *
 *   array: [refcount][length][shape][capacity][elem...]
 *          shape 0 (scalar elements) or 2 (counted elements)
 *   map:   [refcount][length][shape][capacity][entries][index]
 *          shape 1 (scalar values) or 3 (counted values);
 *          entries is a separate buffer of [key][value] pairs
 *          in insertion order (keys are map-owned copies);
 *          index is NULL below 16 entries, else one allocation
 *          [index_capacity][entry position + 1, ...] over the
 *          entry positions (seeded hash, CP4)
 *   JSON:  shape >= 4; cloned by grass_json_clone in
 *          json_runtime.c, which owns that layout.
 *
 * Sharing inside the value is preserved: a memo table maps
 * each original block to its copy, so a child shared by two
 * parents stays shared in the copy (a write through one
 * alias of the copy is visible through the other, exactly
 * as in the original), and a DAG built by repeated sharing
 * (json_set self-store, [x, x] nesting) clones in time
 * linear in the number of distinct blocks, never expanded
 * into a tree. No part of the copy aliases the original:
 * every array/map block, entries buffer, hash index and map
 * key is a fresh allocation, and counted children are
 * cloned recursively. Strings are interned process-lifetime
 * values and copy as words, like every scalar.
 *
 * Ownership: grass_clone returns one owned (+1) reference.
 * Each further reference to an already-cloned block (a memo
 * hit) retains the copy once, so the refcount invariant —
 * count equals live references — holds for the copy exactly
 * as it did for the original. Capacity is preserved, so a
 * cloned array/map keeps its spare room (and its push/insert
 * cost profile). Recursion depth is the value's nesting
 * depth, the same bound the release helper already recurses
 * to. Allocation failure is the clean out-of-memory fatal.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int64_t word;

/* JSON deep copy (json_runtime.c, linked alongside). */
word *grass_json_clone(word *node);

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

/* ---- memo: original block -> its copy ----
 * Open addressing over the pointer itself (splitmix64
 * finalizer, so allocator-aligned addresses spread over the
 * table), power-of-two capacity, grown before load passes
 * 0.7. One table per grass_clone call, freed on return; the
 * copies it points at are owned by the result value. */
struct memo_entry {
    word *from; /* NULL = empty slot */
    word *to;
};
struct memo {
    struct memo_entry *entries;
    size_t cap;
    size_t count;
};

static uint64_t mix64(uint64_t x) {
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return x;
}

static word *memo_find(const struct memo *memo, const word *from) {
    size_t i = (size_t)mix64((uint64_t)(uintptr_t)from) & (memo->cap - 1);
    while (memo->entries[i].from) {
        if (memo->entries[i].from == from) return memo->entries[i].to;
        i = (i + 1) & (memo->cap - 1);
    }
    return NULL;
}

static void memo_insert(struct memo *memo, word *from, word *to) {
    if ((memo->count + 1) * 10 > memo->cap * 7) {
        size_t cap = memo->cap * 2;
        struct memo_entry *entries = xmalloc(cap * sizeof(*entries));
        memset(entries, 0, cap * sizeof(*entries));
        for (size_t i = 0; i < memo->cap; i++) {
            if (!memo->entries[i].from) continue;
            size_t j = (size_t)mix64((uint64_t)(uintptr_t)memo->entries[i].from) &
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

static char *dup_key(const char *key) {
    size_t len = strlen(key);
    char *copy = xmalloc(len + 1);
    memcpy(copy, key, len + 1);
    return copy;
}

/* Deep-copy one counted block, returning one owned (+1)
 * reference to the copy. */
static word *clone_block(struct memo *memo, word *node) {
    word *seen = memo_find(memo, node);
    if (seen) {
        seen[0]++; /* this reference owns a count */
        return seen;
    }
    word len = node[1], shape = node[2];
    if (shape >= 4) {
        /* JSON node: its own runtime clones the tree (with
         * its own memo for sharing inside it); memoising
         * here too keeps a JSON value shared by two parents
         * shared in the copy. */
        word *copy = grass_json_clone(node);
        memo_insert(memo, node, copy);
        return copy;
    }
    int counted = shape >= 2;
    if ((shape & 1) == 0) {
        /* Array: preserve length, shape and capacity. */
        word cap = node[3];
        if (cap < len) cap = len; /* defensive; never by construction */
        if ((uint64_t)cap > (uint64_t)(SIZE_MAX / sizeof(word)) - 4) oom();
        word *copy = xmalloc((size_t)(4 + cap) * sizeof(word));
        copy[0] = 1;
        copy[1] = len;
        copy[2] = shape;
        copy[3] = cap;
        /* Memoise before cloning children, so a shared child
         * (or, hypothetically, a cycle the type checker
         * already rejects) resolves to this copy. */
        memo_insert(memo, node, copy);
        for (word i = 0; i < len; i++) {
            copy[4 + i] = counted
                              ? (word)(intptr_t)clone_block(
                                    memo, (word *)(intptr_t)node[4 + i])
                              : node[4 + i];
        }
        return copy;
    }
    /* Map: fresh header, entries buffer, key copies and hash
     * index. The index is copied verbatim: it stores entry
     * positions and seeded key hashes, and the copy's entries
     * sit at the same positions with equal keys, so every
     * slot stays valid in the same process. */
    word cap = node[3];
    if (cap < len) cap = len;
    if ((uint64_t)cap > (uint64_t)(SIZE_MAX / (2 * sizeof(word)))) oom();
    const word *entries = (const word *)(intptr_t)node[4];
    word *copy = xmalloc(6 * sizeof(word));
    word *copy_entries = xmalloc((size_t)(cap ? cap : 1) * 2 * sizeof(word));
    copy[0] = 1;
    copy[1] = len;
    copy[2] = shape;
    copy[3] = cap;
    copy[4] = (word)(intptr_t)copy_entries;
    copy[5] = 0;
    const word *index = (const word *)(intptr_t)node[5];
    if (index) {
        word index_cap = index[0];
        if ((uint64_t)index_cap > (uint64_t)(SIZE_MAX / sizeof(word)) - 1)
            oom();
        word *copy_index = xmalloc((size_t)(index_cap + 1) * sizeof(word));
        memcpy(copy_index, index, (size_t)(index_cap + 1) * sizeof(word));
        copy[5] = (word)(intptr_t)copy_index;
    }
    memo_insert(memo, node, copy);
    for (word i = 0; i < len; i++) {
        copy_entries[2 * i] =
            (word)(intptr_t)dup_key((const char *)(intptr_t)entries[2 * i]);
        copy_entries[2 * i + 1] =
            counted ? (word)(intptr_t)clone_block(
                          memo, (word *)(intptr_t)entries[2 * i + 1])
                    : entries[2 * i + 1];
    }
    return copy;
}

/* clone(x): tag is the argument's shape tag. Negative means
 * a scalar/string (only reachable through a polymorphic
 * value; a statically known scalar is a compile error) —
 * scalars already copy freely, so the word returns as-is.
 * Otherwise the value is a counted block and deep-copies. */
word grass_clone(word value, word tag) {
    if (tag < 0) return value;
    struct memo memo;
    memo.cap = 64;
    memo.count = 0;
    memo.entries = xmalloc(memo.cap * sizeof(*memo.entries));
    memset(memo.entries, 0, memo.cap * sizeof(*memo.entries));
    word *copy = clone_block(&memo, (word *)(intptr_t)value);
    free(memo.entries);
    return (word)(intptr_t)copy;
}
