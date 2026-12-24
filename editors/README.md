# Editor support (CP7, v3.12.0)

Syntax highlighting for the editors that exist where Grass
runs — vim and nano in Termux — plus the formatter hook
editors need. No LSP: see BUILD-REPORT §69 for why a
diagnostics-only server was rejected (grassc has no
check-only mode, so every keystroke would link a binary;
hover/completion would need compiler internals that are
not exposed).

Keyword lists in both files mirror
`compiler/src/lexer.rs` (78 keywords). The Go test
`TestEditorHighlightingCoversLexerKeywords` parses the
lexer and fails if any keyword is missing from either
file, so highlighting cannot silently drift behind the
language.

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
