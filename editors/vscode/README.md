# Grass for VS Code (v3.25.2)

Declarative VS Code extension for `.grass` files:
TextMate syntax highlighting
(`syntaxes/grass.tmLanguage.json`), language
configuration (`#` comments, brackets, auto-closing,
indentation), and snippets. There is no extension
code: no `main`, no TypeScript, no dependencies, and
nothing runs when the extension is installed. The
keyword/builtin lists in the grammar mirror
`compiler/src/lexer.rs` (81 keywords) and are gated
both ways by the Go test
`TestVSCodeGrammarCoversLexerKeywords`, the same
discipline as the vim/nano files.

**Not published to the Marketplace.** Install it
locally, either way:

```bash
# Option A: package a .vsix (needs Node + vsce), then
# Extensions view -> ... -> Install from VSIX
cd editors/vscode
npx @vscode/vsce package
code --install-extension grass-3.25.2.vsix

# Option B: copy the folder into your extensions dir
# (VS Code picks it up on restart; the folder name
# must be <publisher>.<name>-<version>)
cp -r editors/vscode ~/.vscode/extensions/zyel.grass-3.25.2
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

## LSP-lite is not wired by this extension

`grass lsp` (v3.17.0, diagnostics/hover/completion
over stdio) cannot be started by a declarative
extension — VS Code needs client code
(`vscode-languageclient`) for that, which this
extension deliberately does not ship. To get
diagnostics in VS Code today, use a generic LSP
client extension and point it at the server:

```json
{ "command": "grass", "args": ["lsp"], "filetypes": ["grass"] }
```

(exact setting names depend on the client extension;
`grass` must be on PATH and able to find `grassc`
the usual way). The server's bounds and rejected
scope are stated in `editors/README.md`. No VS Code
integration is claimed as tested beyond the JSON /
keyword / path gates in the Go suite.
