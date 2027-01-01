# grass-lang

Grass is a compiled scripting language for automation on Android.
Memory safe. Developer sane. Touch grass.

## Run with npx

```bash
npx grass-lang version
npx grass-lang run hello.grass
```

## Install globally

```bash
npm install -g grass-lang
grass version
grass run hello.grass
```

The npm package is a small, dependency-free wrapper. On first use it
downloads the matching `grass` + `grassc` pair from the GitHub release
for the same version and verifies the archive and both binaries
against the SHA256 hashes pinned inside this package
(`pinned-hashes.json`, copied from the release before publish,
with publish gated on a complete pin set; the release
`SHA256SUMS` is a cross-check, never the sole authority). The
verified pair is cached under
`~/.cache/grass-lang/<version>/<target>` (or
`$XDG_CACHE_HOME/grass-lang/...`; set `GRASS_NPM_CACHE_DIR` to choose
another cache root) and runs from cache only when both binaries
still hash to the pinned values — a planted, swapped,
symlinked, or informed-plant cache entry (forged marker copying
the public pins) is reinstalled, never executed. Later runs use
the verified cache and do not download.

Prebuilt targets are Linux x64, Linux arm64, and Android arm64
(Termux). Grass still links programs through the system C compiler,
so compiling a program needs `cc` (Termux: `pkg install clang`;
HTTP programs also need `pkg install openssl ca-certificates`).

Documentation: https://zyel13.github.io/grass/

Source and releases: https://github.com/ZyeL13/grass
