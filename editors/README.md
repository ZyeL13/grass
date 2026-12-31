# Editor support (CP7 v3.12.0; LSP-lite v3.17.0; VS Code v3.23.0; namespace modules v3.24.0)

Syntax highlighting for the editors that exist where Grass
runs — vim and nano in Termux — plus a declarative
VS Code extension (`vscode/`, current version), the formatter hook
editors need, and LSP-lite: `grass lsp`, a minimal
Language Server over stdio (diagnostics, hover,
completion). BUILD-REPORT §69 rejected an LSP because
grassc had no check-only mode (every keystroke would
link a binary); v3.17 adds that mode (`grassc diagnose`,
buffer on stdin, read-only), so the rejection reason
is gone and the small server exists. §77 states the
design, bounds and rejected scope.

Keyword lists in both files mirror
`compiler/src/lexer.rs` (81 keywords). The Go test
`TestEditorHighlightingCoversLexerKeywords` parses the
lexer and fails if any keyword is missing from either
file, so highlighting cannot silently drift behind the
language. The LSP hover/completion keyword table is
gated the same way (`TestLSPKeywordTableCoversLexer`),
and so is the VS Code TextMate grammar
(`TestVSCodeGrammarCoversLexerKeywords`, both ways),
with `TestVSCodeExtensionManifest` gating the
extension manifest (declarative-only, contributed
paths exist, version in sync with the CLI).

## vim (Termux: `pkg install vim`)

```bash
mkdir -p ~/.vim/syntax ~/.vim/ftdetect
cp editors/vim/syntax/grass.vim ~/.vim/syntax/
cp editors/vim/ftdetect/grass.vim ~/.vim/ftdetect/
```

Format on save, via stdin (no temp file, buffer-safe):

```vim
autocmd BufWritePre *.grass silent! execute ':%!grass fmt -'
```

## nano (Termux: `pkg install nano`)

```bash
mkdir -p ~/.config/nano
cp editors/nano/grass.nanorc ~/.config/nano/
echo 'include "~/.config/nano/grass.nanorc"' >> ~/.nanorc
```

## VS Code

`editors/vscode/` is a VS Code extension:
contributions (`.grass` language, TextMate grammar,
language configuration with `#`
comments/brackets/auto-closing/indentation, snippets)
plus, since v3.28.0, a dependency-free LSP client
(`extension.js`, hand-rolled JSON-RPC, no TypeScript,
no build step) that starts `grass lsp` for
diagnostics, hover and completion — only in a trusted
workspace, never through a shell, with
`grass.lsp.command`/`grass.lsp.args` declared
restricted configurations. It is **not published to
the Marketplace**. Install locally by packaging a
`.vsix` (`cd editors/vscode && npx @vscode/vsce
package`, then `code --install-extension
grass-3.29.4.vsix`) or by copying the folder to
`~/.vscode/extensions/zyel.grass-3.29.4` and restarting
VS Code. Full scope and limits:
`editors/vscode/README.md`.

## Formatter

```bash
grass fmt file.grass            # one file, in place
grass fmt a.grass b.grass       # several files
grass fmt .                     # every .grass in a dir (non-recursive)
grass fmt --check .             # report every unformatted file, write nothing
grass fmt - < file.grass        # stdin to stdout (editor hook)
```

The formatter is conservative by design: reindent by
brace depth, trim trailing space, collapse 2+ blank
lines, one trailing newline. Line content is never
rewritten — strings and `#` comments are untouched, and
braces inside them do not count. Unchanged files are not
rewritten. A symlinked file is refused for in-place
formatting (format the real file); `--check` reads
through it.

## LSP-lite (`grass lsp`, v3.17.0)

Any LSP client that can launch a stdio server can use
it. The server advertises exactly: full-sync document
open/change/close, publishDiagnostics, hover,
completion, UTF-16 positions. Diagnostics are
grassc's own, computed on the unsaved buffer with
imports resolved relative to the document; the server
never executes the program, never touches the
network, and never writes a file. Bounds: 4 MiB
messages, 1 MiB documents, 32 open documents, 100
diagnostics per round, 128 completion items, 15s
diagnose deadline, `file://` URIs only (untitled
buffers are not served). Hover/completion cover the
81 keywords/builtins plus symbols declared in the
open document (not scope/type-aware; imported symbols
are not offered). No definition/references/rename/
formatting/code actions/workspace symbols — unknown
requests get MethodNotFound, honestly.

Generic client shape (command + filetype):

```json
{ "command": "grass", "args": ["lsp"], "filetypes": ["grass"] }
```

Neovim (built-in LSP client; run from the project
root, or set `root_dir` to it):

```lua
vim.api.nvim_create_autocmd("FileType", {
  pattern = "grass",
  callback = function(args)
    vim.lsp.start({
      name = "grass lsp",
      cmd = { "grass", "lsp" },
      root_dir = vim.fn.getcwd(),
    }, { bufnr = args.buf })
  end,
})
```

`grass` must be on PATH (or use its absolute path in
`cmd`), and `grassc` must be findable by `grass` the
usual way (`$GRASS_GRASSC`, next to the binary, PATH).
The protocol is tested by speaking framed JSON-RPC to
the real binary in the Go suite; no specific editor
integration is claimed as tested.
