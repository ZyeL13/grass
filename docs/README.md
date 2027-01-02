# Grass documentation

> **Memory safe. Developer sane. Touch grass.**

Grass is a compiled scripting language for automation that runs
where you actually are: on your phone. It is built, tested, and
debugged first-class in Termux on Android — no root, no Docker, no
laptop required — and it compiles to a native executable, not a
script handed to an interpreter you have to keep alive.

This directory is the structured guide. The top-level
[README](https://github.com/ZyeL13/grass/blob/main/README.md) remains the project front page and the
long-form record of design decisions; these pages organise the
same material by what a reader is trying to do, and link back to
the README, [BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md), and
[ROADMAP.md](https://github.com/ZyeL13/grass/blob/main/ROADMAP.md) where the evidence lives.

Current version: **v1.4.0**. The public release line restarted at
v1.0.0; v1.1.0 added the WASM free-list allocator and arena
watermarks (§106), v1.2.0 the math builtins (§107), v1.3.0
the WASM FFI (§108), v1.3.1 the audit fix round (§109),
v1.3.2 the remaining cache-plant/empty-pin/env-gate
findings (§110), v1.3.3 the decoy-enum glob MEDIUM and
publish-gate/sparse-cache/TOCTOU LOWs (§111), v1.4.0 the
explicit-seed deterministic RNG (§112). Programs written against v1.0.0 keep compiling and
meaning the same thing across the 1.x line, additions may land in
minor versions, and any breaking change ships only as a new major
version. Stable means the surface stops moving under you, not
that the limits vanished — see [Honest limits](limits.md).

## Start here

| If you want to… | Read |
| --- | --- |
| Install Grass and run a first program | [Getting started](getting-started.md) |
| Learn the language | [Language guide](language-guide.md) |
| Write a real automation script (files, JSON, HTTPS, `exec`) | [Automation guide](automation-guide.md) |
| See complete programs | [Examples](examples.md) |
| Look up a command | [CLI reference](reference/cli.md) |
| Look up a builtin | [Builtin reference](reference/builtins.md) |
| Check exact syntax | [Grammar reference](reference/grammar.md) |
| Use the formatter, tests, lockfile, LSP, WASM target | [Tooling](tooling.md) |
| Know what Grass refuses and where it stops | [Honest limits](limits.md) |
| Understand how it is built and verified | [Architecture and evidence](architecture.md) |

## The idea in one page

Grass is built for two authors: a person in a mobile terminal,
and an AI agent drafting code that person will run. When an agent
writes the code, the compiler is the last thing standing between a
plausible-looking program and a memory bug nobody reviewed. So
Grass's first rule is that **the compiler must be trustworthy
before an agent is given the ability to run what it generates.**

Three commitments follow from that:

- **A language that asks before it assumes.** Where a decision
  genuinely belongs to the programmer, Grass surfaces it instead
  of guessing. Where it can decide safely on your behalf, it may
  — but it may not hide the cost of the decision. A human
  confirmation is never a substitute for a memory-safety proof.
- **The foundation is proven, not promised.** Grass grew by
  audit: independent reviewers attacked each version, findings
  were fixed at the mechanism level rather than patched
  per-trigger, and the claims in these docs are bounded by what
  the test suite and the proof harness actually check.
  Exhaustive-to-a-bound, stated as such — never dressed up as
  formal proof.
- **The phone is not a port.** Android/Termux (AArch64, Bionic
  libc) is a first-class target. If Grass cannot be built, used,
  and debugged from a mobile terminal, that is a bug in Grass.

The feel: the simplicity of a scripting language, explicit and
predictable semantics, safety guarantees in the spirit of — not
equivalent to — Rust's, and lightweight native execution. Braces,
not indentation. No type annotations; the compiler infers. No
garbage collector; ownership is exact reference counting.

That also makes Grass **fast for AI agents** in the specific
sense that matters here: a short, checkable loop between drafting
a program and knowing whether it is safe to run. No type
annotations to invent, diagnostics that name the file, line,
column, and fix, error values instead of exits for the outside
world, cached tests, cached C runtime objects, and read-only
diagnostics behind LSP-lite. This is a secondary positioning, not
a speed crown: Grass does not claim to be the fastest language
for agents and ships no comparative benchmark against other
agent-first languages. Fast means fewer unverified steps, not
fewer checks.

```grass
fn main() {
    r := http_get("https://example.com/")
    if is_error(r) {
        print(error_message(r))
    } else {
        print(json_as_int(json_get(r, "status")))
    }
}
```

That is a whole program. Fetching is HTTPS-only with certificate
verification that cannot be switched off, a network failure comes
back as a value your program can retry on instead of an exit, and
the result is a JSON value you take apart explicitly. (Needs the
system OpenSSL at link time; on Termux:
`pkg install openssl ca-certificates`.)

## How to read these docs

- Code blocks marked `grass` that contain `fn main()` are
  complete programs unless the surrounding text says otherwise.
  Fragments are labelled as fragments, and programs that are
  supposed to fail say so before the block.
- Bounds are stated next to the feature they bound: caps,
  deadlines, and costs are part of the contract, not fine print.
- Where a claim rests on measurement or audit, the page links to
  the section of [BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md) that
  records it. If a doc and the code ever disagree, the code and
  its tests win, and the doc is the bug.

## This site

These pages are plain Markdown in `docs/`, rendered as a
website by [Docsify](https://docsify.js.org/) with no build
step: `docs/index.html` is the shell, `docs/_sidebar.md` is the
navigation, and every page stays readable as Markdown on GitHub.
There is no bundler for the site and nothing to install to edit a
page — change the Markdown and the site is the change. (The
`package.json` under `npm/` is the `grass-lang` installer wrapper,
unrelated to rendering these pages.)

Preview locally from the repo root:

```bash
python3 -m http.server --directory docs 3000
# open http://localhost:3000
```

Publish with GitHub Pages: repository **Settings → Pages →
Build and deployment → Source: Deploy from a branch**, branch
`main`, folder `/docs`. The `.nojekyll` file in `docs/` keeps
Pages from running Jekyll over the Markdown, so `_sidebar.md`
and `_navbar.md` are served as-is. Enabling Pages is a
repository setting, not something the tree can switch on by
itself; until it is enabled, the same pages read fine on GitHub.

## Project records

- [README](https://github.com/ZyeL13/grass/blob/main/README.md) — front page, tour, status, evidence
- [TERMUX.md](https://github.com/ZyeL13/grass/blob/main/TERMUX.md) — exact phone steps
- [ROADMAP.md](https://github.com/ZyeL13/grass/blob/main/ROADMAP.md) — principles, pipeline, version plan
- [BUILD-REPORT.md](https://github.com/ZyeL13/grass/blob/main/BUILD-REPORT.md) — what was verified, and how
- [OWNERSHIP-FOUNDATION.md](https://github.com/ZyeL13/grass/blob/main/OWNERSHIP-FOUNDATION.md) — the
  foundation audit and reference-counting design record
- [editors/README.md](https://github.com/ZyeL13/grass/blob/main/editors/README.md) — vim, nano, VS Code, LSP
- [harness/README.md](https://github.com/ZyeL13/grass/blob/main/harness/README.md) — the proof harness
