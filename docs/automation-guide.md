# Automation guide

Grass is for the script you would otherwise write in Python and
then not quite trust: read a file, process some JSON, call an
API, handle failure, write state, exit with a code a scheduler
can see — without escaping to another language. This page is
that workflow. Every bound stated here is part of the contract;
the full per-builtin table is the
[builtin reference](reference/builtins.md).

The discipline is uniform:

- **Failure is a value.** HTTP, file, stdin, and parse failures
  return `{"error": "..."}` and the program keeps running, so it
  can retry, degrade, or stop explicitly with `expect_ok`.
- **Bounds are hard.** An oversized response or file is an
  error, never a truncation. A deadline is a deadline.
- **Secrets are never echoed.** No error message echoes a path,
  file content, header value, or env value.
- **There is no sandbox.** A Grass program runs with your own
  permissions, like the shell that launched it. The power is
  explicit in the source, where a reader can see exactly what
  will run.

## Arguments and environment

```grass
fn main() {
    print(args())
    print(env("HOME"))
}
```

`args()` returns the program arguments (no program name) as a
fresh array of strings on every call; mutating it affects
nothing else, and a non-UTF-8 argument reads as `""`.
`env(name)` returns the variable, or `""` when unset or not
valid UTF-8. Grass code cannot set environment variables. Read
secrets from the environment, never from source, and never print
them:

```grass
fn main() {
    key := env("API_KEY")
    if len(key) == 0 {
        written := eprint("API_KEY is not set")
        done := exit_code(1)
    }
    print("key present")
}
```

`exit_code(n)` clamps to 0..=255, flushes output, and never
returns. It is the one explicit exit, so cron and shell
pipelines can see failure. `eprint(s)` writes one line to stderr
and returns `len(s)`; stdout stays the program's actual output.

## Files

```grass
fn main() {
    w := expect_ok(write_file("state.json", "{\"ok\":true}"), "writing state")
    r := expect_ok(read_file("state.json"), "reading state")
    print(json_as_string(json_get(r, "content")))
}
```

- `read_file(path)` — `{"ok": true, "content": "..."}` or
  `{"error": "..."}`. At most 4 MiB; larger is an error, not a
  truncation. Content must be valid UTF-8 without NUL bytes. A
  non-regular target (FIFO, device, directory) is an error
  value — a FIFO read never blocks forever.
- `write_file(path, content)` — `{"ok": true}` or
  `{"error": ...}`, at most 16 MiB, **atomic**: temp file in the
  same directory, fsync, rename. A crash mid-write leaves the
  old state intact. An existing regular file's permissions are
  preserved; a new file is 0600. The rename replaces a symlink
  itself rather than following it, and an existing non-regular
  target is refused. Atomic rename breaks hardlinks and drops
  xattrs; directory fsync is best-effort, so power-loss
  durability of the rename itself is not guaranteed.
- `append_file(path, content)` — the log-line half of
  `write_file`: `O_APPEND`, fsync, at most 16 MiB, new files
  0600. A symlink is refused outright, because append has no
  atomic-replace form and following a planted link could
  redirect log lines into a file the script never named. Append
  is **not atomic**: on failure, some or all of the content may
  already be appended.
- `list_dir(path)` — `{"ok": true, "entries": [...]}` sorted
  bytewise, names only. Over 10,000 entries or a non-UTF-8 name
  is an error value.
- `file_exists(path)`, `mkdir(path)` (single level, idempotent
  for an existing directory), `remove_file(path)` (refuses
  directories; a symlink to a directory removes the link).
- `read_stdin()` — all of stdin until EOF, at most 4 MiB, valid
  UTF-8 without NUL. It is not a line reader; on a terminal it
  waits for Ctrl-D. A second call after EOF reads `""`.

State files deserve one caution, stated in
`examples/monitor.grass`: if you store a full API response and
the API echoes your key or other secrets in its body, they land
in state too. Treat the state file as sensitive.

## HTTPS

```grass
fn main() {
    key := env("API_KEY")
    r := http_get_h("https://api.example.com/v1/status", {"Authorization": concat("Bearer ", key)})
    if is_error(r) {
        print(error_message(r))
    } else {
        print(json_as_int(json_get(r, "status")))
        print(json_as_string(json_get(r, "body")))
    }
}
```

`http_get(url)`, `http_post_json(url, body)`, and the header
forms `http_get_h(url, headers)` /
`http_post_json_h(url, body, headers)` (headers a map of
strings) return a JSON value: `{"status": 200, "body": "..."}`
for any server answer — a non-2xx status is an answer, not an
error — or `{"error": "..."}` for a network/protocol failure.
The program keeps running either way.

What Grass refuses here is the point:

- **HTTPS only.** Plain `http://` is an error value, and an
  https-to-http redirect downgrade is refused.
- **Certificate verification is always on** — system CA bundle,
  hostname checked, SNI sent, TLS 1.2 minimum — and **cannot be
  disabled from Grass**. There is no insecure flag, environment
  variable, or API. Trust anchors come from OpenSSL's default
  verify paths unioned with the Termux bundle; the environment
  can add or redirect anchors but cannot disable verification,
  and empty/garbage anchor sources fail closed.
- **Custom headers are validated before connecting**: at most
  64 headers, 16 KiB total, token names, no CR/LF/control in
  values, framing headers Grass sets itself refused, values
  never echoed into errors. On a redirect to a different origin,
  `Authorization` and `Proxy-Authorization` are stripped. Other
  credential headers (`X-Api-Key` and friends) are **not**
  stripped — Grass cannot know which custom header carries your
  secret, so do not send one to a URL that may redirect
  cross-origin.
- **Hard bounds:** 30s total deadline across DNS/connect/TLS and
  all redirects (DNS itself is bounded by the resolver's own
  timeouts; the deadline is checked after it), 4 MiB response
  body cap, 64 KiB header cap per response, at most 5 redirects
  (301/302/303 turn a POST into a GET; 307/308 preserve method
  and body). The body must be valid UTF-8 without NUL bytes;
  binary bodies and non-identity `Content-Encoding` (Grass never
  asks for gzip) are error values, never smuggled bytes.

HTTP in Grass is read-and-post by nature; anything that signs or
sends a transaction stays behind the caller's preview plus
explicit yes. For EVM contract calls specifically,
`grass verify-contract` is an offline, read-only preview that
never signs and never sends — see [Tooling](tooling.md).

Needs the system OpenSSL at link time; on Termux:
`pkg install openssl ca-certificates`. See
`examples/http.grass` and `examples/usable.grass`.

## Running other programs

```grass
fn main() {
    r := exec("git", ["status", "--short"])
    if is_error(r) {
        print(error_message(r))
    } else {
        print(json_as_string(json_get(r, "stdout")))
        print(json_as_int(json_get(r, "code")))
    }
}
```

`exec(cmd, args)` runs a program by **argv array**, never
through a shell. There is no shell-string form —
`exec("git status")` is a parse error and `exec("git", "status")`
is a type error naming the array — so metacharacters in
`cmd`/`args` (`;`, `|`, `$(...)`, globs, quotes) are literal
bytes handed to the program, not syntax. `cmd` with a slash is a
path; without one, `execvp` searches `PATH`, stated not hidden.
The child inherits the environment and working directory (Grass
cannot set either), reads stdin from `/dev/null`, and starts
with the usual termination signals reset to default.

The result is `{"ok": true, "code": n, "stdout": s, "stderr": s}`
when the program ran — a nonzero code is data, not an error, and
death by signal reports `128 + signal` — or `{"error": ...}`
when it could not run or be captured. Bounds: a 30-second wall
deadline for the whole capture, after which the child and its
descendants are killed and the child reaped; stdout and stderr
each capped at 4 MiB, past which the tree is killed and the
result is an error, never a truncation; at most 1024 arguments
and 1 MiB of argv bytes; output must be valid UTF-8 without NUL
bytes. A grandchild that calls `setsid`/`setpgid` escapes a
group kill, and one that double-forks to init escapes the
timeout scan too — stated, as with every process-group timeout.
See `examples/exec.grass`.

## Time

`now_ms()` is wall-clock epoch milliseconds for timestamps and
coarse elapsed checks; a wall clock can step backwards, so it is
not a monotonic guarantee. `format_ms(ms)` renders epoch
milliseconds as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS.mmmZ`) for
log lines; a year outside 0000–9999 is a clean exit naming
`format_ms`, never a clamp. `sleep_ms(n)` clamps to
0..=60000 per call and returns the clamped value.

```grass
fn main() {
    print(format_ms(now_ms()))
    print(sleep_ms(0))
}
```

## The monitor pattern

`examples/monitor.grass` is the complete shape, and the
practical test Grass sets itself: a CLI that reads a file,
processes JSON, calls an API, handles failure, and outputs
results without escaping to Python.

- Flags parsed from `args()` (`--config PATH`,
  `--config=PATH`, `--state`, `--help`), with usage on stderr
  and exit 1 on a bad flag.
- Config read with `read_file`, parsed with `json_parse`, every
  failure wrapped with `with_context` so the message says which
  step failed.
- The API key read from the environment variable the config
  names, sent as an `Authorization` header, never printed.
- State written with `write_file`, so a crash mid-write leaves
  the previous state intact.
- A summary on stdout, errors on stderr, exit nonzero on
  failure — a scheduler can tell the difference.

Copy that structure before inventing your own. The
[examples catalog](examples.md) lists the smaller programs each
piece comes from.

## Scheduling

Grass has no daemon and no built-in scheduler, on purpose.
Build a standalone executable with `grass build` and let the
system schedule it — cron, a Termux job, a systemd timer — or
run it under `grass watch` while you develop. The exit code is
the contract: 0 means the work happened, nonzero means it did
not, and the error value that caused it was printed with context
before the stop.
