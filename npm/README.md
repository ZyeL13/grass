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
for the same version, verifies the archive against the release
`SHA256SUMS`, and caches the verified pair under
`~/.cache/grass-lang/<version>/<target>` (or
`$XDG_CACHE_HOME/grass-lang/...`; set `GRASS_NPM_CACHE_DIR` to choose
another cache root). Later runs use the cache and do not download.

Prebuilt targets are Linux x64, Linux arm64, and Android arm64
(Termux). Grass still links programs through the system C compiler,
so compiling a program needs `cc` (Termux: `pkg install clang`;
HTTP programs also need `pkg install openssl ca-certificates`).

Documentation: https://zyel13.github.io/grass/

Source and releases: https://github.com/ZyeL13/grass
