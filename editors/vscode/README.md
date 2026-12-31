# Grass for VS Code (v3.29.4)

VS Code extension for `.grass` files: TextMate
syntax highlighting
(`syntaxes/grass.tmLanguage.json`), language
configuration (`#` comments, brackets, auto-closing,
indentation), snippets, and — since v3.28.0 — an LSP
client (`extension.js`) that wires `grass lsp`
diagnostics, hover and completion into the editor.
The client is dependency-free plain CommonJS with a
hand-rolled JSON-RPC layer (no
`vscode-languageclient`, no TypeScript, no build
step), so what ships is exactly what a reader sees.
The keyword/builtin lists in the grammar mirror
`compiler/src/lexer.rs` (81 keywords) and are gated
both ways by the Go test
`TestVSCodeGrammarCoversLexerKeywords`, the same
discipline as the vim/nano files; the manifest and
client wiring are gated by
`TestVSCodeExtensionManifest` and
`TestVSCodeLspClientWiring`.

**Not published to the Marketplace.** Install it
locally, either way:

```bash
# Option A: package a .vsix (needs Node + vsce), then
# Extensions view -> ... -> Install from VSIX
cd editors/vscode
npx @vscode/vsce package
code --install-extension grass-3.29.4.vsix

# Option B: copy the folder into your extensions dir
# (VS Code picks it up on restart; the folder name
# must be <publisher>.<name>-<version>)
cp -r editors/vscode ~/.vscode/extensions/zyel.grass-3.29.4
```

Highlighting covers: control/declaration/boolean
keywords, all builtins, `#` comments, double-quoted
strings (only the four escapes the lexer accepts —
`\"`, `\\`, `\n`, `\t` — are valid; any other escape
is marked illegal), integer and float literals
(`1`, `1.5`, `1e3`, `1.5e-3`), function definitions
and calls, operators (`:=`, `=>`, `==`, `!=`, `<=`,
`>=`, `&&`, `||`, arithmetic, `=`, map `:`), and
block/array/parameter punctuation. It is a TextMate
grammar, so it colours by pattern, not by parsing:
a map literal and a block share `{}` scopes, and
nothing here type-checks.

## LSP client (v3.28.0)

Opening a `.grass` file activates the extension,
which starts `grass lsp` (v3.17.0) and forwards
full-sync open/change/close, publishDiagnostics,
hover and completion — exactly the server's
advertised surface, nothing more. `grass` must be
on PATH (or set `grass.lsp.command` /
`grass.lsp.args`) and able to find `grassc` the
usual way. Settings:

- `grass.lsp.enabled` (default `true`)
- `grass.lsp.command` (default `"grass"`)
- `grass.lsp.args` (default `["lsp"]`)

Trust boundary: because the command comes from
settings, the server is only started in a trusted
workspace; `grass.lsp.command` and `grass.lsp.args`
are declared `restrictedConfigurations`, so a
workspace cannot point them at an arbitrary binary
in Restricted Mode. Highlighting and snippets work
either way. The child is spawned without a shell.
`Grass: Restart Language Server` restarts it;
changing any `grass.lsp.*` setting restarts it too.
A crashed server is reported once and never
auto-restarted in a loop. The server's own bounds
and rejected scope are stated in
`editors/README.md`. Live VS Code behaviour is not
claimed as tested beyond the Go manifest/wiring
gates and the node framing check recorded in
BUILD-REPORT §96.
