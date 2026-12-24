/* Grass HTTP runtime (v2.3): http_get / http_post_json over
 * HTTPS, linked against the system OpenSSL (-lssl -lcrypto).
 *
 * Linked into a Grass program only when it uses an http_*
 * builtin (codegen writes this file next to the object and the
 * system cc compiles it with the link, like json_runtime.c).
 * On Termux the dependency is `pkg install openssl
 * ca-certificates`; non-HTTP programs have no new dependency.
 *
 * The return value is a JSON value built directly in the node
 * layout shared with json_runtime.c / the Cranelift release
 * helper (see ir.rs): success is {"status": N, "body": "..."},
 * any network/protocol failure is {"error": "..."}. A non-2xx
 * status is a server answer, not an error. Network failure
 * never exits the process: an agent script must be able to
 * retry. The body string is an owned copy inside the JSON
 * tree, freed when the tree's refcount reaches zero — it is
 * NOT interned, so a fetch loop does not grow the intern
 * table. (Extracting it with json_as_string follows the JSON
 * rule: interned, bounded by distinct strings.)
 *
 * Security properties, none of them switchable from Grass:
 * HTTPS only (plain http:// is an error value, and an
 * https->http redirect downgrade is refused), certificate
 * verification always on (system CA bundle; hostname checked
 * against the certificate, SNI sent), TLS 1.2 minimum. There
 * is no insecure flag. Custom headers (v2.4, http_get_h /
 * http_post_json_h) come from a map of strings: at most 64
 * headers, 16 KiB total, token names, no CR/LF/control in
 * values, and the framing headers Grass sets itself (Host,
 * Content-Length, Transfer-Encoding, Connection,
 * Content-Type, User-Agent, Accept) are refused. Header
 * values are never echoed into error messages. On a
 * redirect to a different origin (host or port) the
 * Authorization header is stripped; same-origin redirects
 * keep all headers.
 * Trust anchors come from OpenSSL's default verify paths,
 * which honor the process environment (SSL_CERT_FILE /
 * SSL_CERT_DIR, and OpenSSL config generally), unioned with
 * $PREFIX/etc/tls/cert.pem when PREFIX is set (Termux). The
 * environment can therefore add or redirect anchors — the
 * standard OpenSSL surface, stated here because the v2.3.1
 * audit found it wider than the docs claimed — but it
 * cannot disable verification, and Grass code has no way to
 * set environment variables. Empty/garbage anchor sources
 * fail closed.
 *
 * Hard bounds: 30s total deadline across DNS/connect/TLS/all
 * redirects, 4 MiB response body cap, 64 KiB header cap
 * counting the status line, interim 1xx blocks, headers,
 * and trailers together, at most 5 redirects. Response
 * parsing is strict: HTTP/1.0 or 1.1 status line, exactly
 * one numeric Content-Length value (identical duplicates
 * tolerated, differing rejected), Transfer-Encoding only
 * as the single token "chunked", chunk sizes hex with
 * optional extensions and no trailing junk. Oversized/
 * slow/hostile responses are
 * error values, never OOM or a hang. The body must be valid
 * UTF-8 text without NUL bytes (the JSON string invariant);
 * binary bodies are an error value naming the limit.
 * Content-Encoding other than identity is refused (we do not
 * ask for gzip). HTTP is read-only by nature here; anything
 * that signs or sends a transaction stays behind the
 * caller's preview + explicit yes.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <openssl/err.h>
#include <openssl/ssl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

typedef int64_t word;

#define KIND_INT 2
#define KIND_STRING 3
#define KIND_OBJECT 5
/* Branch shape encodes depth (v3.7): 4 + 2 * depth,
 * depth = edges to the deepest leaf (see
 * json_runtime.c). Result trees here are shallow;
 * each construction site states its exact depth. */
#define SHAPE_BRANCH_DEPTH(d) (4 + 2 * (d))
#define SHAPE_LEAF 5

#define TOTAL_TIMEOUT_MS 30000
#define BODY_CAP (4u * 1024u * 1024u)
#define HEADER_CAP (64u * 1024u)
#define MAX_REDIRECTS 5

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

static char *xstrndup(const char *s, size_t n) {
    if (!s) oom();
    char *copy = xmalloc(n + 1);
    memcpy(copy, s, n);
    copy[n] = '\0';
    return copy;
}

static char *xstrdup(const char *s) { return xstrndup(s, strlen(s)); }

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
    node[3] = KIND_OBJECT;
    node[4] = 0; /* no hash index (small object) */
    node[5] = (word)(intptr_t)xstrdup("error");
    node[6] = (word)(intptr_t)new_leaf(
        KIND_STRING, (word)(intptr_t)xstrdup(message),
        (word)strlen(message));
    return node;
}

/* Takes ownership of `body` (malloc'd, NUL-terminated). */
static word *result_ok(word status, char *body, size_t body_len) {
    word *node = xmalloc((5 + 4) * sizeof(word));
    node[0] = 1;
    node[1] = 2;
    node[2] = SHAPE_BRANCH_DEPTH(1);
    node[3] = KIND_OBJECT;
    node[4] = 0;
    node[5] = (word)(intptr_t)xstrdup("status");
    node[6] = (word)(intptr_t)new_leaf(KIND_INT, status, 0);
    node[7] = (word)(intptr_t)xstrdup("body");
    node[8] = (word)(intptr_t)new_leaf(
        KIND_STRING, (word)(intptr_t)body, (word)body_len);
    return node;
}

/* ---- deadline ---- */

static int64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* Milliseconds left, or <= 0 when the deadline has passed. */
static int64_t remaining_ms(int64_t deadline) {
    return deadline - now_ms();
}

/* ---- growable buffer ---- */

struct buf {
    char *data;
    size_t len;
    size_t cap;
};

static void buf_push(struct buf *b, const char *bytes, size_t n) {
    if (b->len + n + 1 > b->cap) {
        size_t cap = b->cap ? b->cap : 4096;
        while (cap < b->len + n + 1) cap *= 2;
        b->data = xrealloc(b->data, cap);
        b->cap = cap;
    }
    memcpy(b->data + b->len, bytes, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void buf_puts(struct buf *b, const char *s) {
    buf_push(b, s, strlen(s));
}

/* ---- URL parsing ---- */

struct url {
    char *host; /* no brackets for IPv6 */
    int is_ipv6;
    int port;       /* 443 default */
    int explicit_port;
    char *path;     /* always starts with '/', includes query */
};

/* Parse an https URL. On failure returns NULL and sets *err to
 * a malloc'd message. Plain http:// gets its own message:
 * rejected by design, not by accident. */
static struct url *parse_url(const char *text, char **err) {
    *err = NULL;
    /* Scheme is case-insensitive (RFC 3986): HTTPS:// is
     * https, HTTP:// is the plain-http refusal. */
    if (strncasecmp(text, "http://", 7) == 0) {
        *err = xstrdup("plain http:// is not supported (https only)");
        return NULL;
    }
    if (strncasecmp(text, "https://", 8) != 0) {
        *err = xstrdup("invalid URL: only https:// URLs are supported");
        return NULL;
    }
    const char *p = text + 8;
    /* No whitespace/control anywhere in the URL. */
    for (const unsigned char *s = (const unsigned char *)text; *s; s++) {
        if (*s <= 0x20 || *s == 0x7f) {
            *err = xstrdup("invalid URL: whitespace or control character");
            return NULL;
        }
    }
    /* Authority ends at '/', '?' or '#'. */
    const char *auth_end = p;
    while (*auth_end && *auth_end != '/' && *auth_end != '?' &&
           *auth_end != '#')
        auth_end++;
    if (auth_end == p) {
        *err = xstrdup("invalid URL: missing host");
        return NULL;
    }
    if (memchr(p, '@', (size_t)(auth_end - p))) {
        *err = xstrdup("invalid URL: userinfo is not supported");
        return NULL;
    }
    struct url *u = xmalloc(sizeof(*u));
    memset(u, 0, sizeof(*u));
    u->port = 443;
    const char *host_end = auth_end;
    if (*p == '[') {
        const char *close = memchr(p, ']', (size_t)(auth_end - p));
        if (!close) {
            free(u);
            *err = xstrdup("invalid URL: unclosed '[' in host");
            return NULL;
        }
        u->is_ipv6 = 1;
        u->host = xstrndup(p + 1, (size_t)(close - (p + 1)));
        host_end = close + 1;
        if (host_end < auth_end && *host_end != ':') {
            free(u->host);
            free(u);
            *err = xstrdup("invalid URL: junk after IPv6 host");
            return NULL;
        }
    } else {
        const char *colon = memchr(p, ':', (size_t)(auth_end - p));
        host_end = colon ? colon : auth_end;
        u->host = xstrndup(p, (size_t)(host_end - p));
        for (const unsigned char *s = (const unsigned char *)u->host;
             *s; s++) {
            if (!isalnum(*s) && *s != '-' && *s != '.' && *s != '_') {
                free(u->host);
                free(u);
                *err = xstrdup("invalid URL: bad character in host "
                               "(IDNA/punycode only)");
                return NULL;
            }
        }
    }
    if (u->host[0] == '\0') {
        free(u->host);
        free(u);
        *err = xstrdup("invalid URL: missing host");
        return NULL;
    }
    if (host_end < auth_end && *host_end == ':') {
        const char *digits = host_end + 1;
        if (digits == auth_end) {
            free(u->host);
            free(u);
            *err = xstrdup("invalid URL: empty port");
            return NULL;
        }
        long port = 0;
        for (const char *s = digits; s < auth_end; s++) {
            if (!isdigit((unsigned char)*s)) {
                free(u->host);
                free(u);
                *err = xstrdup("invalid URL: bad port");
                return NULL;
            }
            port = port * 10 + (*s - '0');
            if (port > 65535) {
                free(u->host);
                free(u);
                *err = xstrdup("invalid URL: port out of range");
                return NULL;
            }
        }
        if (port == 0) {
            free(u->host);
            free(u);
            *err = xstrdup("invalid URL: port out of range");
            return NULL;
        }
        u->port = (int)port;
        u->explicit_port = 1;
    }
    /* Path + query; fragment is dropped (never sent). */
    struct buf path = {0};
    if (*auth_end == '/') {
        const char *end = auth_end;
        while (*end && *end != '#') end++;
        buf_push(&path, auth_end, (size_t)(end - auth_end));
    } else if (*auth_end == '?') {
        buf_puts(&path, "/");
        const char *end = auth_end;
        while (*end && *end != '#') end++;
        buf_push(&path, auth_end, (size_t)(end - auth_end));
    } else {
        buf_puts(&path, "/");
    }
    u->path = path.data;
    return u;
}

static void free_url(struct url *u) {
    if (!u) return;
    free(u->host);
    free(u->path);
    free(u);
}

/* Resolve a redirect Location against the current URL.
 * Returns a malloc'd absolute URL string or NULL + *err. */
static char *resolve_location(const struct url *base,
                              const char *location, char **err) {
    *err = NULL;
    if (strncasecmp(location, "https://", 8) == 0 ||
        strncasecmp(location, "http://", 7) == 0)
        return xstrdup(location); /* parse_url judges the scheme */
    /* Any other scheme-like Location (ftp:, file:, ...) is
     * absolute, never a relative path on the original host:
     * hand it to parse_url, which rejects it fail-closed.
     * A relative reference's first segment cannot contain
     * ':' (RFC 3986), so this cannot misfire on one. */
    if (isalpha((unsigned char)location[0])) {
        const char *s = location + 1;
        while (isalnum((unsigned char)*s) || *s == '+' ||
               *s == '-' || *s == '.')
            s++;
        if (*s == ':') return xstrdup(location);
    }
    struct buf out = {0};
    buf_puts(&out, "https://");
    if (base->is_ipv6) buf_puts(&out, "[");
    buf_puts(&out, base->host);
    if (base->is_ipv6) buf_puts(&out, "]");
    if (base->explicit_port) {
        char tmp[16];
        snprintf(tmp, sizeof(tmp), ":%d", base->port);
        buf_puts(&out, tmp);
    }
    if (strncmp(location, "//", 2) == 0) {
        /* Scheme-relative: keep https, take the new authority. */
        free(out.data);
        struct buf b = {0};
        buf_puts(&b, "https:");
        buf_puts(&b, location);
        return b.data;
    }
    if (location[0] == '/') {
        buf_puts(&out, location);
        return out.data;
    }
    if (location[0] == '?') {
        /* Same path, new query: base path up to '?'. */
        const char *q = strchr(base->path, '?');
        buf_push(&out, base->path,
                 q ? (size_t)(q - base->path) : strlen(base->path));
        buf_puts(&out, location);
        return out.data;
    }
    if (location[0] == '\0' || location[0] == '#') {
        buf_puts(&out, base->path);
        return out.data;
    }
    /* Relative: merge into the base path's directory, then
     * normalise '.' / '..' segments simply. */
    const char *q = strchr(base->path, '?');
    size_t base_len = q ? (size_t)(q - base->path) : strlen(base->path);
    size_t dir_len = base_len;
    while (dir_len > 0 && base->path[dir_len - 1] != '/') dir_len--;
    struct buf merged = {0};
    buf_push(&merged, base->path, dir_len);
    buf_puts(&merged, location);
    /* Split query back off for segment normalisation. */
    char *query = strchr(merged.data, '?');
    char *query_copy = query ? xstrdup(query) : NULL;
    if (query) *query = '\0';
    /* Segment stack over the merged path, grown as needed:
     * a fixed 256-entry stack silently truncated deeper
     * paths (v2.3.1 audit static LOW). The merged path is
     * bounded by the header cap, so this stays small. */
    char **segments = NULL;
    size_t count = 0, segments_cap = 0;
    char *save = NULL;
    for (char *tok = strtok_r(merged.data, "/", &save); tok;
         tok = strtok_r(NULL, "/", &save)) {
        if (strcmp(tok, ".") == 0) continue;
        if (strcmp(tok, "..") == 0) {
            if (count > 0) count--;
            continue;
        }
        if (count == segments_cap) {
            segments_cap = segments_cap ? segments_cap * 2 : 16;
            segments = xrealloc(segments,
                                segments_cap * sizeof(*segments));
        }
        segments[count++] = tok;
    }
    for (size_t i = 0; i < count; i++) {
        buf_puts(&out, "/");
        buf_puts(&out, segments[i]);
    }
    free(segments);
    if (count == 0) buf_puts(&out, "/");
    if (query_copy) {
        buf_puts(&out, query_copy);
        free(query_copy);
    }
    free(merged.data);
    return out.data;
}

/* ---- UTF-8 validation (strict, no NUL) ---- */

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

/* ---- connection ---- */

static int set_socket_timeout(int fd, int64_t deadline) {
    int64_t left = remaining_ms(deadline);
    if (left <= 0) return -1;
    struct timeval tv;
    tv.tv_sec = (time_t)(left / 1000);
    tv.tv_usec = (suseconds_t)((left % 1000) * 1000);
    if (tv.tv_sec == 0 && tv.tv_usec == 0) tv.tv_usec = 1000;
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
    return 0;
}

/* Connect to host:port within the deadline. Returns fd or -1
 * with *err set. */
static int connect_host(const char *host, int port, int64_t deadline,
                        char **err) {
    char port_text[16];
    snprintf(port_text, sizeof(port_text), "%d", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_family = AF_UNSPEC;
    struct addrinfo *addrs = NULL;
    /* getaddrinfo has no deadline API; it is bounded by the
     * resolver's own timeouts, and everything after it checks
     * the deadline. Stated in the README. */
    int gai = getaddrinfo(host, port_text, &hints, &addrs);
    if (gai != 0) {
        struct buf b = {0};
        buf_puts(&b, "dns lookup failed for ");
        buf_puts(&b, host);
        *err = b.data;
        return -1;
    }
    int fd = -1;
    for (struct addrinfo *ai = addrs; ai; ai = ai->ai_next) {
        int64_t left = remaining_ms(deadline);
        if (left <= 0) break;
        fd = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (fd < 0) continue;
        int flags = fcntl(fd, F_GETFL, 0);
        fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        int rc = connect(fd, ai->ai_addr, ai->ai_addrlen);
        if (rc != 0 && errno == EINPROGRESS) {
            struct pollfd pfd = {.fd = fd, .events = POLLOUT};
            rc = poll(&pfd, 1, left > 60000 ? 60000 : (int)left);
            if (rc > 0) {
                int so_err = 0;
                socklen_t len = sizeof(so_err);
                getsockopt(fd, SOL_SOCKET, SO_ERROR, &so_err, &len);
                rc = so_err == 0 ? 0 : -1;
            } else {
                rc = -1;
            }
        }
        if (rc == 0) {
            fcntl(fd, F_SETFL, flags);
            break;
        }
        close(fd);
        fd = -1;
    }
    freeaddrinfo(addrs);
    if (fd < 0) {
        if (remaining_ms(deadline) <= 0)
            *err = xstrdup("timeout after 30s");
        else {
            struct buf b = {0};
            buf_puts(&b, "connect failed to ");
            buf_puts(&b, host);
            *err = b.data;
        }
    }
    return fd;
}

/* Build the TLS context. Verification is always on; there is
 * no Grass-visible way to disable it. The context is built
 * ONCE per process (shared_ctx below), not per http_* call:
 * building it parses the whole CA bundle, and doing that per
 * fetch cost ~70ms and arena growth per call on the phone
 * (v2.3.0 gate red, BUILD-REPORT §47). The CA bundle is
 * therefore read once, at the first fetch. */
static SSL_CTX *make_ctx(char **err) {
    ERR_clear_error();
    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    if (!ctx) {
        ERR_clear_error();
        *err = xstrdup("tls setup failed");
        return NULL;
    }
    SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    /* The context now lives for the process; bound its
     * session cache (default 10240 entries) so a fetch loop
     * over many hosts cannot grow it without limit. */
    SSL_CTX_sess_set_cache_size(ctx, 32);
    int loaded = SSL_CTX_set_default_verify_paths(ctx);
    /* Termux keeps the bundle under $PREFIX/etc/tls; the
     * packaged OpenSSL usually finds it by default, but check
     * explicitly so a phone without the default path still
     * verifies instead of failing every request. */
    const char *prefix = getenv("PREFIX");
    if (prefix && prefix[0]) {
        struct buf b = {0};
        buf_puts(&b, prefix);
        buf_puts(&b, "/etc/tls/cert.pem");
        if (SSL_CTX_load_verify_locations(ctx, b.data, NULL))
            loaded = 1;
        free(b.data);
    }
    if (!loaded) {
        static const char *fallbacks[] = {
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/ssl/cert.pem",
            NULL,
        };
        for (int i = 0; fallbacks[i]; i++) {
            if (SSL_CTX_load_verify_locations(ctx, fallbacks[i],
                                              NULL)) {
                loaded = 1;
                break;
            }
        }
    }
    if (!loaded) {
        SSL_CTX_free(ctx);
        ERR_clear_error();
        *err = xstrdup("no CA bundle found (Termux: pkg install "
                       "ca-certificates)");
        return NULL;
    }
    /* Failed optional loads above (e.g. a missing $PREFIX
     * bundle) leave entries on the error queue; do not let
     * them leak into a later handshake's diagnostics. */
    ERR_clear_error();
    return ctx;
}

static SSL_CTX *shared_ctx_value;
static char *shared_ctx_err;
static pthread_once_t shared_ctx_once = PTHREAD_ONCE_INIT;

static void init_shared_ctx(void) {
    shared_ctx_value = make_ctx(&shared_ctx_err);
}

/* Process-lifetime context (never freed; the OS reclaims it
 * at exit, like the intern table). On failure *err is a
 * malloc'd copy of the setup error. */
static SSL_CTX *shared_ctx(char **err) {
    pthread_once(&shared_ctx_once, init_shared_ctx);
    if (!shared_ctx_value)
        *err = xstrdup(shared_ctx_err ? shared_ctx_err
                                      : "tls setup failed");
    return shared_ctx_value;
}

/* ---- buffered TLS reader ---- */

struct reader {
    SSL *ssl;
    int64_t deadline;
    char buf[16384];
    size_t start;
    size_t end;
    int eof;
};

/* Fill the buffer. Returns 1 = data, 0 = clean EOF, -1 error
 * (*err set). */
static int reader_fill(struct reader *r, char **err) {
    if (r->start < r->end) return 1;
    if (r->eof) return 0;
    if (set_socket_timeout(SSL_get_fd(r->ssl), r->deadline) != 0) {
        *err = xstrdup("timeout after 30s");
        return -1;
    }
    int n = SSL_read(r->ssl, r->buf, (int)sizeof(r->buf));
    if (n > 0) {
        r->start = 0;
        r->end = (size_t)n;
        return 1;
    }
    int ssl_err = SSL_get_error(r->ssl, n);
    if (ssl_err == SSL_ERROR_ZERO_RETURN ||
        (ssl_err == SSL_ERROR_SYSCALL && n == 0)) {
        r->eof = 1;
        return 0;
    }
    if (remaining_ms(r->deadline) <= 0)
        *err = xstrdup("timeout after 30s");
    else
        *err = xstrdup("connection lost while reading response");
    return -1;
}

/* Read exactly n bytes into out (appended). 1 ok, 0 EOF early,
 * -1 error. */
static int reader_read_exact(struct reader *r, struct buf *out,
                             size_t n, char **err) {
    size_t got = 0;
    while (got < n) {
        int fill = reader_fill(r, err);
        if (fill <= 0) return fill;
        size_t avail = r->end - r->start;
        size_t take = avail < n - got ? avail : n - got;
        buf_push(out, r->buf + r->start, take);
        r->start += take;
        got += take;
    }
    return 1;
}

/* Read one CRLF (or LF) terminated line, without terminator.
 * Returns malloc'd line, or NULL on EOF/error (*err set on
 * error, NULL with *err NULL on clean EOF before any byte).
 * *len_out is the raw byte length. A NUL byte anywhere in
 * the line is an invalid response: before v2.4 the header
 * cap counted strlen(line), so bytes after an embedded NUL
 * were not counted and ~6 MB of NUL-padded headers passed
 * the 64 KiB cap (v2.3.2 audit residual). Counting the raw
 * length and rejecting NUL closes both halves. */
static char *reader_read_line(struct reader *r, size_t cap,
                              char **err, size_t *len_out) {
    struct buf line = {0};
    for (;;) {
        int fill = reader_fill(r, err);
        if (fill < 0) {
            free(line.data);
            return NULL;
        }
        if (fill == 0) {
            if (line.len == 0) {
                free(line.data);
                return NULL;
            }
            break;
        }
        char c = r->buf[r->start++];
        if (c == '\n') break;
        buf_push(&line, &c, 1);
        if (line.len > cap) {
            free(line.data);
            *err = xstrdup("response headers too large (limit 64 KiB)");
            return NULL;
        }
    }
    if (line.len > 0 && line.data[line.len - 1] == '\r')
        line.data[--line.len] = '\0';
    if (!line.data) {
        *len_out = 0;
        return xstrdup("");
    }
    if (memchr(line.data, '\0', line.len)) {
        free(line.data);
        *err = xstrdup("invalid response from server");
        return NULL;
    }
    *len_out = line.len;
    return line.data;
}


/* ---- custom headers (v2.4) ---- */

/* The headers argument is a Grass map of strings:
 * header [refcount][length][shape][capacity][entries][index],
 * entries a buffer of [key][value] word pairs in insertion
 * order (see ir.rs); the index word is not read here. The
 * runtime only reads it. Validation
 * happens once, before any connection: at most 64 headers,
 * 16 KiB of name+value total, token names, values without
 * CR/LF/control bytes (header injection), and none of the
 * framing headers Grass sets itself. Error messages never
 * echo a name or value (values may be secrets). Two blocks
 * are built: the full block, and one without Authorization
 * / Proxy-Authorization for cross-origin redirects. Other
 * credential headers (X-Api-Key and friends) are the
 * caller's responsibility and are forwarded; see README. */
#define MAX_CUSTOM_HEADERS 64
#define CUSTOM_HEADERS_CAP (16u * 1024u)

static int header_name_ok(const char *name) {
    size_t len = strlen(name);
    if (len == 0 || len > 128) return 0;
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)name[i];
        if (!isalnum(c) && !strchr("!#$%&'*+-.^_`|~", c)) return 0;
    }
    static const char *reserved[] = {
        "host", "content-length", "transfer-encoding",
        "connection", "content-type", "user-agent", "accept",
        NULL,
    };
    for (int i = 0; reserved[i]; i++)
        if (strcasecmp(name, reserved[i]) == 0) return 0;
    return 1;
}

static int header_value_ok(const char *value) {
    if (strlen(value) > 8192) return 0;
    for (const unsigned char *v = (const unsigned char *)value;
         *v; v++) {
        if ((*v < 0x20 && *v != '\t') || *v == 0x7f) return 0;
    }
    return 1;
}

/* Build the two header blocks from the map (NULL map = no
 * custom headers, both blocks empty). Returns 0, or -1 with
 * *err set. Caller frees both blocks. */
static int build_header_blocks(const word *map, char **full,
                               char **no_auth, char **err) {
    struct buf all = {0};
    struct buf stripped = {0};
    *full = NULL;
    *no_auth = NULL;
    if (map) {
        word count = map[1];
        const word *entries = (const word *)(intptr_t)map[4];
        if (count < 0 || count > MAX_CUSTOM_HEADERS) {
            *err = xstrdup("too many custom headers (limit 64)");
            return -1;
        }
        size_t total = 0;
        for (word i = 0; i < count; i++) {
            const char *name = (const char *)(intptr_t)entries[2 * i];
            const char *value =
                (const char *)(intptr_t)entries[2 * i + 1];
            if (!header_name_ok(name)) {
                free(all.data);
                free(stripped.data);
                *err = xstrdup("invalid custom header name "
                               "(or a reserved header Grass sets itself)");
                return -1;
            }
            if (!header_value_ok(value)) {
                free(all.data);
                free(stripped.data);
                *err = xstrdup("invalid custom header value");
                return -1;
            }
            total += strlen(name) + strlen(value) + 4;
            if (total > CUSTOM_HEADERS_CAP) {
                free(all.data);
                free(stripped.data);
                *err = xstrdup("custom headers too large "
                               "(limit 16 KiB)");
                return -1;
            }
            buf_puts(&all, name);
            buf_puts(&all, ": ");
            buf_puts(&all, value);
            buf_puts(&all, "\r\n");
            if (strcasecmp(name, "authorization") != 0 &&
                strcasecmp(name, "proxy-authorization") != 0) {
                buf_puts(&stripped, name);
                buf_puts(&stripped, ": ");
                buf_puts(&stripped, value);
                buf_puts(&stripped, "\r\n");
            }
        }
    }
    *full = all.data ? all.data : xstrdup("");
    *no_auth = stripped.data ? stripped.data : xstrdup("");
    return 0;
}

/* ---- one request/response exchange ---- */

struct response {
    int status;
    char *location; /* malloc'd or NULL */
    char *body;     /* malloc'd or NULL on redirect/error */
    size_t body_len;
};


/* Validate transfer-parameter tail ("; x=1; y=\"a b\""):
 * each parameter is token, optionally = token or
 * quoted-string. Garbage parameters are a differential-
 * parsing risk, so they reject like any other bad TE. */
static int te_params_ok(const char *p, size_t len) {
    size_t i = 0;
    while (i < len) {
        while (i < len && (p[i] == ' ' || p[i] == '\t')) i++;
        if (i >= len) return 1;
        if (p[i] != ';') return 0;
        i++;
        while (i < len && (p[i] == ' ' || p[i] == '\t')) i++;
        size_t start = i;
        while (i < len && (isalnum((unsigned char)p[i]) ||
                           strchr("!#$%&'*+-.^_`|~", p[i])))
            i++;
        if (i == start) return 0;
        while (i < len && (p[i] == ' ' || p[i] == '\t')) i++;
        /* v3.3.1: parameter must carry =value; a bare token
         * ("chunked; x") is malformed, not ignored. */
        if (i >= len || p[i] != '=') return 0;
        {
            i++;
            while (i < len && (p[i] == ' ' || p[i] == '\t')) i++;
            if (i < len && p[i] == '"') {
                i++;
                int closed = 0;
                while (i < len) {
                    if (p[i] == '\\' && i + 1 < len) { i += 2; continue; }
                    if (p[i] == '"') { closed = 1; i++; break; }
                    if ((unsigned char)p[i] < 0x20) return 0;
                    i++;
                }
                if (!closed) return 0;
            } else {
                start = i;
                while (i < len && (isalnum((unsigned char)p[i]) ||
                                   strchr("!#$%&'*+-.^_`|~", p[i])))
                    i++;
                if (i == start) return 0;
            }
        }
    }
    return 1;
}

/* Case-insensitive header-name compare against a line. */
static int header_is(const char *line, const char *name,
                     const char **value) {
    size_t n = strlen(name);
    if (strncasecmp(line, name, n) != 0 || line[n] != ':') return 0;
    const char *v = line + n + 1;
    while (*v == ' ' || *v == '\t') v++;
    *value = v;
    return 1;
}

static int write_all(SSL *ssl, const char *data, size_t len,
                     int64_t deadline, char **err) {
    size_t sent = 0;
    while (sent < len) {
        if (set_socket_timeout(SSL_get_fd(ssl), deadline) != 0) {
            *err = xstrdup("timeout after 30s");
            return -1;
        }
        int n = SSL_write(ssl, data + sent,
                          (int)(len - sent > 16384 ? 16384
                                                     : len - sent));
        if (n <= 0) {
            if (remaining_ms(deadline) <= 0)
                *err = xstrdup("timeout after 30s");
            else
                *err = xstrdup("connection lost while sending request");
            return -1;
        }
        sent += (size_t)n;
    }
    return 0;
}

/* Perform one exchange (no redirect following). Returns 0 and
 * fills *resp (body may be NULL when location is set and the
 * status is a redirect we will follow), or -1 with *err. */
static int exchange(SSL_CTX *ctx, const struct url *u,
                    const char *method, const char *post_body,
                    const char *header_block,
                    int64_t deadline, struct response *resp,
                    char **err) {
    memset(resp, 0, sizeof(*resp));
    ERR_clear_error();
    int fd = connect_host(u->host, u->port, deadline, err);
    if (fd < 0) return -1;
    SSL *ssl = SSL_new(ctx);
    if (!ssl) {
        ERR_clear_error();
        close(fd);
        *err = xstrdup("tls setup failed");
        return -1;
    }
    SSL_set_fd(ssl, fd);
    /* SNI for names, hostname verification for names and IPs.
     * Setter returns are checked: a failed hostname setter
     * must never degrade into an unverified-name handshake. */
    struct in_addr a4;
    struct in6_addr a6;
    int is_ip = inet_pton(AF_INET, u->host, &a4) == 1 ||
                inet_pton(AF_INET6, u->host, &a6) == 1;
    if ((!is_ip && SSL_set_tlsext_host_name(ssl, u->host) != 1) ||
        SSL_set1_host(ssl, u->host) != 1) {
        ERR_clear_error();
        SSL_free(ssl);
        close(fd);
        *err = xstrdup("tls setup failed");
        return -1;
    }
    if (set_socket_timeout(fd, deadline) != 0 ||
        SSL_connect(ssl) != 1) {
        if (remaining_ms(deadline) <= 0) {
            *err = xstrdup("timeout after 30s");
        } else {
            unsigned long e = ERR_get_error();
            const char *reason = e ? ERR_reason_error_string(e) : NULL;
            struct buf b = {0};
            buf_puts(&b, "tls handshake failed");
            if (reason) {
                buf_puts(&b, ": ");
                buf_puts(&b, reason);
            }
            *err = b.data;
        }
        ERR_clear_error();
        SSL_free(ssl);
        close(fd);
        return -1;
    }
    if (SSL_get_verify_result(ssl) != X509_V_OK) {
        ERR_clear_error();
        *err = xstrdup("tls certificate verification failed");
        SSL_free(ssl);
        close(fd);
        return -1;
    }

    /* Request. Custom headers (v2.4) were validated and
     * built by build_header_blocks before connecting. */
    struct buf req = {0};
    buf_puts(&req, method);
    buf_puts(&req, " ");
    buf_puts(&req, u->path);
    buf_puts(&req, " HTTP/1.1\r\nHost: ");
    if (u->is_ipv6) buf_puts(&req, "[");
    buf_puts(&req, u->host);
    if (u->is_ipv6) buf_puts(&req, "]");
    if (u->explicit_port) {
        char tmp[16];
        snprintf(tmp, sizeof(tmp), ":%d", u->port);
        buf_puts(&req, tmp);
    }
    buf_puts(&req, "\r\nUser-Agent: grass\r\n"
                   "Accept: */*\r\n"
                   "Connection: close\r\n");
    buf_puts(&req, header_block);
    if (post_body) {
        char tmp[96];
        snprintf(tmp, sizeof(tmp),
                 "Content-Type: application/json\r\n"
                 "Content-Length: %zu\r\n",
                 strlen(post_body));
        buf_puts(&req, tmp);
    }
    buf_puts(&req, "\r\n");
    if (post_body) buf_puts(&req, post_body);
    int rc = write_all(ssl, req.data, req.len, deadline, err);
    free(req.data);
    if (rc != 0) {
        SSL_free(ssl);
        close(fd);
        return -1;
    }

    struct reader r = {.ssl = ssl, .deadline = deadline};
    /* Status line + headers; skip interim 1xx (except 101).
     * header_total counts EVERYTHING header-shaped in this
     * response — status lines, interim blocks, headers, and
     * (below) trailers — against the one 64 KiB cap. Before
     * v2.3.2 only the final block's header lines counted,
     * for an effective ~128 KiB bound (v2.3.1 audit LOW). */
    int status = 0;
    char *location = NULL;
    long long content_length = -1;
    int chunked = 0;
    char *content_encoding = NULL;
    size_t header_total = 0;
    size_t line_len = 0;
    for (;;) {
        char *line = reader_read_line(&r, HEADER_CAP, err, &line_len);
        if (!line) {
            if (!*err)
                *err = xstrdup("empty response from server");
            goto fail;
        }
        header_total += line_len + 2;
        if (header_total > HEADER_CAP) {
            free(line);
            *err = xstrdup("response headers too large "
                           "(limit 64 KiB)");
            goto fail;
        }
        /* Strict status line: HTTP/1.0 or HTTP/1.1, one
         * space, exactly three digits, then end-of-line or
         * space + reason. No sscanf (its %d overflow on a
         * huge number was formal UB) and no "HTTP/999.999"
         * or "200OK" laxness. */
        int code = 0;
        int status_ok =
            strncmp(line, "HTTP/1.", 7) == 0 &&
            (line[7] == '0' || line[7] == '1') && line[8] == ' ' &&
            isdigit((unsigned char)line[9]) &&
            isdigit((unsigned char)line[10]) &&
            isdigit((unsigned char)line[11]) &&
            (line[12] == '\0' || line[12] == ' ');
        if (status_ok) {
            code = (line[9] - '0') * 100 + (line[10] - '0') * 10 +
                   (line[11] - '0');
            status_ok = code >= 100;
        }
        free(line);
        if (!status_ok) {
            *err = xstrdup("invalid response from server");
            goto fail;
        }
        status = code;
        free(location);
        location = NULL;
        free(content_encoding);
        content_encoding = NULL;
        content_length = -1;
        chunked = 0;
        int te_seen = 0, te_tokens = 0, te_bad = 0;
        for (;;) {
            line = reader_read_line(&r, HEADER_CAP, err, &line_len);
            if (!line) {
                if (!*err)
                    *err = xstrdup("connection lost in response headers");
                goto fail;
            }
            header_total += line_len + 2;
            if (header_total > HEADER_CAP) {
                free(line);
                *err = xstrdup("response headers too large "
                               "(limit 64 KiB)");
                goto fail;
            }
            if (line[0] == '\0') {
                free(line);
                break;
            }
            /* Strip trailing optional whitespace. */
            line_len = strlen(line);
            while (line_len > 0 &&
                   (line[line_len - 1] == ' ' ||
                    line[line_len - 1] == '\t'))
                line[--line_len] = '\0';
            /* Field shape: token name, colon, value. A line
             * without a colon, with whitespace before the
             * colon ("Content-Length : 4" — unrecognized at
             * v2.3.2, body fell back to EOF framing), or with
             * leading whitespace (obs-fold) is an invalid
             * response, never silently ignored. */
            const char *colon = strchr(line, ':');
            int shape_ok = colon != NULL && colon != line;
            for (const char *n = line; shape_ok && n < colon; n++) {
                unsigned char c = (unsigned char)*n;
                if (!isalnum(c) && !strchr("!#$%&'*+-.^_`|~", c))
                    shape_ok = 0;
            }
            if (!shape_ok) {
                free(line);
                *err = xstrdup("invalid response from server");
                goto fail;
            }
            const char *value = NULL;
            if (header_is(line, "location", &value)) {
                free(location);
                location = xstrdup(value);
            } else if (header_is(line, "content-length", &value)) {
                /* Digits only, no sign, no trailing junk.
                 * Identical duplicates tolerated; differing
                 * duplicates rejected (RFC 9112). */
                unsigned long long n = 0;
                int bad = value[0] == '\0';
                for (const char *d = value; *d && !bad; d++) {
                    if (!isdigit((unsigned char)*d)) {
                        bad = 1;
                    } else if (n > (18446744073709551615ULL -
                                      (unsigned long long)(*d - '0')) /
                                         10) {
                        /* Pre-multiply bound: at v2.3.2 the
                         * >2^62 check ran after n*10+d, so
                         * 2^64+4 wrapped to 4 and passed (and
                         * wrap-equivalent duplicates defeated
                         * differing-duplicate detection). */
                        bad = 1;
                    } else {
                        n = n * 10 + (unsigned long long)(*d - '0');
                        if (n > (1ULL << 62)) bad = 1;
                    }
                }
                if (bad ||
                    (content_length >= 0 &&
                     (unsigned long long)content_length != n)) {
                    free(line);
                    *err = xstrdup("invalid response from server");
                    goto fail;
                }
                content_length = (long long)n;
            } else if (header_is(line, "transfer-encoding", &value)) {
                /* Token-exact: the only supported coding is a
                 * single "chunked". Substring matches
                 * ("xchunked") and other codings ("gzip,
                 * chunked" — we cannot decode gzip) are
                 * rejected below, never silently ignored. */
                te_seen = 1;
                const char *tok = value;
                for (;;) {
                    const char *comma = strchr(tok, ',');
                    size_t tok_len =
                        comma ? (size_t)(comma - tok) : strlen(tok);
                    while (tok_len > 0 &&
                           (tok[0] == ' ' || tok[0] == '\t')) {
                        tok++;
                        tok_len--;
                    }
                    while (tok_len > 0 &&
                           (tok[tok_len - 1] == ' ' ||
                            tok[tok_len - 1] == '\t'))
                        tok_len--;
                    te_tokens++;
                    /* Transfer parameters ("chunked; x=1",
                     * RFC 9112) are accepted and ignored; the
                     * coding itself must still be exactly the
                     * single token "chunked". */
                    size_t coding_len = tok_len;
                    const char *semi = memchr(tok, ';', tok_len);
                    if (semi) coding_len = (size_t)(semi - tok);
                    while (coding_len > 0 &&
                           (tok[coding_len - 1] == ' ' ||
                            tok[coding_len - 1] == '\t'))
                        coding_len--;
                    if (coding_len == 7 &&
                        strncasecmp(tok, "chunked", 7) == 0 &&
                        te_params_ok(tok + coding_len,
                                     tok_len - coding_len))
                        chunked = 1;
                    else
                        te_bad = 1;
                    if (!comma) break;
                    tok = comma + 1;
                }
            } else if (header_is(line, "content-encoding", &value)) {
                free(content_encoding);
                content_encoding = xstrdup(value);
            }
            free(line);
        }
        if (te_seen && (te_bad || te_tokens != 1 || !chunked)) {
            *err = xstrdup("unsupported transfer-encoding");
            goto fail;
        }
        if (status >= 100 && status < 200 && status != 101)
            continue; /* interim response; read the real one */
        break;
    }
    resp->status = status;
    resp->location = location;
    location = NULL;

    if (content_encoding &&
        strcasecmp(content_encoding, "identity") != 0) {
        struct buf b = {0};
        buf_puts(&b, "unsupported content-encoding: ");
        buf_puts(&b, content_encoding);
        *err = b.data;
        free(content_encoding);
        content_encoding = NULL;
        goto fail_resp;
    }
    free(content_encoding);
    content_encoding = NULL;

    /* Redirects we follow need no body; drain nothing, the
     * connection closes anyway. */
    int is_redirect = (status == 301 || status == 302 ||
                       status == 303 || status == 307 ||
                       status == 308) &&
                      resp->location != NULL;
    struct buf body = {0};
    if (!is_redirect && status != 204 && status != 304) {
        if (chunked) {
            for (;;) {
                size_t chunk_line_len = 0;
                char *line = reader_read_line(&r, 1024, err, &chunk_line_len);
                if (!line) {
                    if (!*err)
                        *err = xstrdup("connection lost in response body");
                    free(body.data);
                    goto fail_resp;
                }
                /* Chunk size: hex digits, then optional
                 * whitespace and/or ";extension", nothing
                 * else. Parsed in 64-bit with an early cap
                 * check, so no 32-bit size_t wrap and no
                 * strtol saturation games. */
                unsigned long long size = 0;
                const char *d = line;
                int bad = !isxdigit((unsigned char)*d);
                int too_large = 0;
                for (; isxdigit((unsigned char)*d); d++) {
                    int digit = isdigit((unsigned char)*d)
                                    ? *d - '0'
                                    : (tolower((unsigned char)*d) -
                                       'a' + 10);
                    if (size <= BODY_CAP) {
                        size = size * 16 + (unsigned long long)digit;
                        if (size > BODY_CAP) too_large = 1;
                    }
                }
                while (*d == ' ' || *d == '\t') d++;
                if (*d == ';') {
                    while (*d && *d != '\r' && *d != '\n') d++;
                }
                if (*d != '\0') bad = 1;
                free(line);
                if (bad) {
                    *err = xstrdup("invalid response from server");
                    free(body.data);
                    goto fail_resp;
                }
                if (too_large) {
                    *err = xstrdup("response too large (limit 4 MiB)");
                    free(body.data);
                    goto fail_resp;
                }
                if (size == 0) {
                    /* Trailers until empty line, counted
                     * against the same header cap. */
                    for (;;) {
                        line = reader_read_line(&r, HEADER_CAP, err, &line_len);
                        if (!line) {
                            if (!*err)
                                *err = xstrdup(
                                    "connection lost in response body");
                            free(body.data);
                            goto fail_resp;
                        }
                        header_total += line_len + 2;
                        int empty = line[0] == '\0';
                        free(line);
                        if (header_total > HEADER_CAP) {
                            *err = xstrdup(
                                "response headers too large "
                                "(limit 64 KiB)");
                            free(body.data);
                            goto fail_resp;
                        }
                        if (empty) break;
                    }
                    break;
                }
                if (body.len + (size_t)size > BODY_CAP) {
                    *err = xstrdup("response too large (limit 4 MiB)");
                    free(body.data);
                    goto fail_resp;
                }
                int got = reader_read_exact(&r, &body, (size_t)size,
                                            err);
                if (got != 1) {
                    if (got == 0)
                        *err = xstrdup("connection lost in response body");
                    free(body.data);
                    goto fail_resp;
                }
                char crlf[2];
                struct buf tail = {0};
                got = reader_read_exact(&r, &tail, 2, err);
                if (got == 1) memcpy(crlf, tail.data, 2);
                free(tail.data);
                if (got != 1 || crlf[0] != '\r' || crlf[1] != '\n') {
                    if (got == 1)
                        *err = xstrdup("invalid response from server");
                    else if (got == 0)
                        *err = xstrdup("connection lost in response body");
                    free(body.data);
                    goto fail_resp;
                }
            }
        } else if (content_length >= 0) {
            if (content_length > (long long)BODY_CAP) {
                *err = xstrdup("response too large (limit 4 MiB)");
                goto fail_resp;
            }
            int got = reader_read_exact(&r, &body,
                                        (size_t)content_length, err);
            if (got != 1) {
                if (got == 0)
                    *err = xstrdup("connection lost in response body");
                free(body.data);
                goto fail_resp;
            }
        } else {
            /* Read to EOF (Connection: close). */
            for (;;) {
                int fill = reader_fill(&r, err);
                if (fill < 0) {
                    free(body.data);
                    goto fail_resp;
                }
                if (fill == 0) break;
                if (body.len + (r.end - r.start) > BODY_CAP) {
                    *err = xstrdup("response too large (limit 4 MiB)");
                    free(body.data);
                    goto fail_resp;
                }
                buf_push(&body, r.buf + r.start, r.end - r.start);
                r.start = r.end;
            }
        }
    }
    if (!body.data) body.data = xstrdup("");
    resp->body = body.data;
    resp->body_len = body.len;
    SSL_shutdown(ssl);
    ERR_clear_error();
    SSL_free(ssl);
    close(fd);
    return 0;

fail_resp:
    free(resp->location);
    resp->location = NULL;
fail:
    ERR_clear_error();
    free(location);
    free(content_encoding);
    SSL_free(ssl);
    close(fd);
    return -1;
}

/* ---- entry points ---- */

static word *http_request(const char *url_text, const char *method,
                          const char *post_body,
                          const word *headers_map) {
    signal(SIGPIPE, SIG_IGN);
    char *err = NULL;
    char *headers_full = NULL;
    char *headers_no_auth = NULL;
    if (build_header_blocks(headers_map, &headers_full,
                            &headers_no_auth, &err) != 0) {
        word *node = result_error(err);
        free(err);
        return node;
    }
    struct url *u = parse_url(url_text, &err);
    if (!u) {
        word *node = result_error(err);
        free(err);
        free(headers_full);
        free(headers_no_auth);
        return node;
    }
    SSL_CTX *ctx = shared_ctx(&err);
    if (!ctx) {
        free_url(u);
        word *node = result_error(err);
        free(err);
        free(headers_full);
        free(headers_no_auth);
        return node;
    }
    /* The first origin: Authorization is stripped once a
     * redirect leaves it (different host or port). */
    char *origin_host = xstrdup(u->host);
    int origin_port = u->port;
    int64_t deadline = now_ms() + TOTAL_TIMEOUT_MS;
    const char *cur_method = method;
    const char *cur_body = post_body;
    word *result = NULL;
    for (int redirects = 0;; redirects++) {
        struct response resp;
        const char *header_block =
            (strcasecmp(u->host, origin_host) == 0 &&
             u->port == origin_port)
                ? headers_full
                : headers_no_auth;
        if (exchange(ctx, u, cur_method, cur_body, header_block,
                     deadline, &resp, &err) != 0) {
            result = result_error(err);
            free(err);
            break;
        }
        int is_redirect = (resp.status == 301 || resp.status == 302 ||
                           resp.status == 303 || resp.status == 307 ||
                           resp.status == 308) &&
                          resp.location != NULL;
        if (!is_redirect) {
            if (!valid_utf8_text((const unsigned char *)resp.body,
                                 resp.body_len)) {
                free(resp.body);
                free(resp.location);
                result = result_error(
                    "response body is not valid UTF-8 text");
            } else {
                result = result_ok(resp.status, resp.body,
                                   resp.body_len);
                free(resp.location);
            }
            break;
        }
        if (redirects >= MAX_REDIRECTS) {
            free(resp.body);
            free(resp.location);
            result = result_error("too many redirects (limit 5)");
            break;
        }
        char *next_text = resolve_location(u, resp.location, &err);
        free(resp.body);
        free(resp.location);
        if (!next_text) {
            result = result_error(err);
            free(err);
            break;
        }
        struct url *next = parse_url(next_text, &err);
        free(next_text);
        if (!next) {
            /* parse_url's http:// message is the downgrade
             * refusal; make that explicit. */
            if (err && strstr(err, "plain http://")) {
                free(err);
                err = xstrdup("redirect to plain http:// refused "
                              "(https only)");
            }
            result = result_error(err);
            free(err);
            break;
        }
        /* 301/302/303 turn a POST into a GET (browser/RFC
         * practice); 307/308 preserve method and body. */
        if (resp.status == 301 || resp.status == 302 ||
            resp.status == 303) {
            cur_method = "GET";
            cur_body = NULL;
        }
        free_url(u);
        u = next;
    }
    free_url(u);
    free(origin_host);
    free(headers_full);
    free(headers_no_auth);
    /* ctx is the shared process-lifetime context: not freed. */
    return result;
}

word *grass_http_get(const char *url) {
    return http_request(url, "GET", NULL, NULL);
}

word *grass_http_post_json(const char *url, const char *body) {
    return http_request(url, "POST", body, NULL);
}

word *grass_http_get_h(const char *url, const word *headers) {
    return http_request(url, "GET", NULL, headers);
}

word *grass_http_post_json_h(const char *url, const char *body,
                             const word *headers) {
    return http_request(url, "POST", body, headers);
}
