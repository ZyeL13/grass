// Doc generator (v3.25): `grass doc <file.grass> [-o out.md]`
// renders Markdown API documentation for the entry file plus
// its transitive imports. The file list comes from grassc deps
// (the compiler's own loader), so the documented set is exactly
// the set that would compile, and syntax/import errors surface
// as ordinary diagnostics before anything is written. Nothing
// is compiled to a binary and nothing runs: extraction is
// lexical over each source file (imports, fn signatures, and
// the contiguous # comment block directly above a fn), which
// is stated plainly because Grass has no doc-comment syntax —
// a # block above a fn IS the documentation convention.
package main

import (
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

const docUsage = "usage: grass doc <file.grass> [-o out.md]\n"

// docSourceCap mirrors the loader's per-file bound (32 MiB).
const docSourceCap = 32 << 20

var (
	docImportRe = regexp.MustCompile(`^\s*import\s+"([^"]*)"(?:\s+as\s+([A-Za-z_][A-Za-z0-9_]*))?\s*(?:#.*)?$`)
	docFnRe     = regexp.MustCompile(`^\s*(pub\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(`)
	docIdentRe  = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]*$`)
)

type docImport struct {
	path  string
	alias string
}

type docFn struct {
	name   string
	pub    bool
	params []string
	doc    []string
}

type docFile struct {
	display string
	header  []string
	imports []docImport
	fns     []docFn
}

// parseDocFile extracts imports, functions and their doc
// comments from one source file. A doc comment is a contiguous
// block of # lines directly above the fn line (no blank line
// between); a # block at the very top of the file that is not
// attached to a fn is the file header.
func parseDocFile(display, src string) docFile {
	out := docFile{display: display}
	lines := strings.Split(src, "\n")
	var pending []string
	pendingStart := -1
	for i := 0; i < len(lines); i++ {
		line := lines[i]
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "#") {
			if len(pending) == 0 {
				pendingStart = i
			}
			pending = append(pending, strings.TrimSpace(strings.TrimPrefix(trimmed, "#")))
			continue
		}
		if m := docImportRe.FindStringSubmatch(line); m != nil {
			if pendingStart == 0 && len(out.header) == 0 {
				out.header = pending
			}
			pending, pendingStart = nil, -1
			out.imports = append(out.imports, docImport{path: m[1], alias: m[2]})
			continue
		}
		if m := docFnRe.FindStringSubmatch(line); m != nil {
			// The parameter list may span lines
			// (v3.25.1 LOW: a multiline signature was
			// silently omitted). Accumulate until the
			// closing paren. A # comment inside the
			// list runs to its line end (v3.25.2 LOW):
			// stripping it per line keeps the params
			// after it, and a ')' or ',' inside the
			// comment neither ends nor splits the
			// list. Params are identifiers, so no
			// string can hide a #. Real input is
			// loader-validated before this runs, so
			// the paren exists.
			stripComment := func(s string) string {
				if j := strings.Index(s, "#"); j >= 0 {
					return s[:j]
				}
				return s
			}
			rest := stripComment(line[strings.Index(line, "(")+1:])
			for !strings.Contains(rest, ")") && i+1 < len(lines) {
				i++
				rest += "\n" + stripComment(lines[i])
			}
			if j := strings.Index(rest, ")"); j >= 0 {
				rest = rest[:j]
			}
			fn := docFn{name: m[2], pub: m[1] != "", doc: pending}
			for _, param := range strings.Split(rest, ",") {
				if param = strings.TrimSpace(param); param != "" && docIdentRe.MatchString(param) {
					fn.params = append(fn.params, param)
				}
			}
			out.fns = append(out.fns, fn)
			pending, pendingStart = nil, -1
			continue
		}
		if trimmed == "" && pendingStart == 0 && len(out.header) == 0 && len(pending) > 0 {
			out.header = pending
		}
		// A blank line or any other code detaches the
		// pending comment block from what follows.
		pending, pendingStart = nil, -1
	}
	// Visibility (v3.27): API docs list the exported
	// surface. A file with any `pub fn` exports only
	// those (main, the entry point, always shows); a
	// legacy file with no `pub` exports everything.
	anyPub := false
	for _, fn := range out.fns {
		if fn.pub {
			anyPub = true
			break
		}
	}
	if anyPub {
		kept := out.fns[:0]
		for _, fn := range out.fns {
			if fn.pub || fn.name == "main" {
				kept = append(kept, fn)
			}
		}
		out.fns = kept
	}
	return out
}

// escapeDocText renders comment text as inert Markdown: the
// comment is data, never markup the author did not write.
// Inline markup is escaped everywhere, and line-start markup
// too (v3.25.1 LOW): a comment line reading "# Title", "- x",
// "1. x", "~~~" or "---" must stay a paragraph, not become a
// heading, list, fence or rule in the generated doc.
func escapeDocText(s string) string {
	// Newlines collapse to spaces (v3.25.2 LOW): comment
	// lines cannot contain one, but the entry file's base
	// name — the H1 title — can, and a raw newline there
	// breaks out into a second heading.
	s = strings.NewReplacer("\n", " ", "\r", " ").Replace(s)
	r := strings.NewReplacer(
		`\`, `\\`, "`", "\\`", "*", `\*`, "_", `\_`,
		"[", `\[`, "]", `\]`, "<", `\<`, ">", `\>`, "|", `\|`,
		"~", `\~`,
	)
	out := r.Replace(s)
	trimmed := strings.TrimLeft(out, " \t")
	indent := out[:len(out)-len(trimmed)]
	switch {
	case trimmed == "":
		return out
	case strings.ContainsRune("#-+>=", rune(trimmed[0])):
		return indent + `\` + trimmed
	}
	// Ordered list: digits then '.' or ')' then space.
	i := 0
	for i < len(trimmed) && trimmed[i] >= '0' && trimmed[i] <= '9' {
		i++
	}
	if i > 0 && i < len(trimmed) && (trimmed[i] == '.' || trimmed[i] == ')') &&
		(i+1 == len(trimmed) || trimmed[i+1] == ' ' || trimmed[i+1] == '\t') {
		return indent + trimmed[:i] + `\` + trimmed[i:]
	}
	return out
}

// docCodeSpan renders s as one Markdown code span that s
// cannot break out of (v3.25.1 LOW): the fence is one
// backtick longer than the longest run inside s, padded
// when s starts or ends with a backtick (CommonMark rules).
// Paths and import strings are data, exactly like comments.
// Newlines (legal in a filename) collapse to spaces: a code
// span cannot hold a line break in a heading or list item.
func docCodeSpan(s string) string {
	s = strings.NewReplacer("\n", " ", "\r", " ").Replace(s)
	longest, run := 0, 0
	for i := 0; i < len(s); i++ {
		if s[i] == '`' {
			run++
			if run > longest {
				longest = run
			}
		} else {
			run = 0
		}
	}
	fence := strings.Repeat("`", longest+1)
	if strings.HasPrefix(s, "`") || strings.HasSuffix(s, "`") {
		return fence + " " + s + " " + fence
	}
	return fence + s + fence
}

func renderDoc(entry string, files []docFile) string {
	var b strings.Builder
	fmt.Fprintf(&b, "# %s\n\n", escapeDocText(filepath.Base(entry)))
	fmt.Fprintf(&b, "Generated by `grass doc` (Grass %s) from the entry file and its transitive imports. Signatures are untyped, as written; a `#` comment block directly above a function is its documentation.\n", version)
	for _, f := range files {
		fmt.Fprintf(&b, "\n## %s\n", docCodeSpan(f.display))
		for _, h := range f.header {
			if h != "" {
				fmt.Fprintf(&b, "\n%s\n", escapeDocText(h))
			}
		}
		if len(f.imports) > 0 {
			b.WriteString("\nImports:\n\n")
			for _, imp := range f.imports {
				if imp.alias != "" {
					fmt.Fprintf(&b, "- %s as %s\n", docCodeSpan(imp.path), docCodeSpan(imp.alias))
				} else {
					fmt.Fprintf(&b, "- %s\n", docCodeSpan(imp.path))
				}
			}
		}
		if len(f.fns) == 0 {
			b.WriteString("\nNo functions defined.\n")
			continue
		}
		for _, fn := range f.fns {
			fmt.Fprintf(&b, "\n### %s\n\n", docCodeSpan(fn.name))
			sig := "fn " + fn.name + "(" + strings.Join(fn.params, ", ") + ")"
			if fn.pub {
				sig = "pub " + sig
			}
			fmt.Fprintf(&b, "%s\n", docCodeSpan(sig))
			if fn.name == "main" {
				b.WriteString("\nEntry point.\n")
			}
			for _, d := range fn.doc {
				if d != "" {
					fmt.Fprintf(&b, "\n%s\n", escapeDocText(d))
				}
			}
		}
	}
	return b.String()
}

func cmdDoc(args []string) int {
	args = parseStyleFlags(args)
	var input, output string
	for i := 0; i < len(args); i++ {
		switch {
		case args[i] == "-o":
			if output != "" || i+1 >= len(args) {
				fmt.Fprint(os.Stderr, docUsage)
				return 2
			}
			output = args[i+1]
			i++
		case strings.HasPrefix(args[i], "-"):
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\n%s", args[i], docUsage)
			return 2
		case input == "":
			input = args[i]
		default:
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\n%s", args[i], docUsage)
			return 2
		}
	}
	if input == "" {
		fmt.Fprint(os.Stderr, docUsage)
		return 2
	}
	// deps validates the whole import graph through the
	// compiler loader and prints diagnostics on failure.
	paths, ok := depsFiles(input)
	if !ok {
		return 1
	}
	absInput, err := filepath.Abs(input)
	if err != nil {
		absInput = input
	}
	entryDir := filepath.Dir(absInput)
	files := make([]docFile, 0, len(paths))
	for _, p := range paths {
		data, err := readBoundedRegular(p, docSourceCap)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			return 1
		}
		display := p
		if rel, err := filepath.Rel(entryDir, p); err == nil {
			display = rel
		}
		files = append(files, parseDocFile(display, string(data)))
	}
	md := renderDoc(input, files)
	if output == "" {
		fmt.Print(md)
		return 0
	}
	// Same write policy as fmt/lock: never follow a symlink
	// leaf, atomic replace, preserve an existing file's mode.
	// Plus (v3.25.1 MEDIUM): the output must not be a source
	// in the documented closure — `grass doc main.grass -o
	// main.grass` replaced the source with Markdown at rc 0.
	// SameFile catches the entry, any import, and hardlinks
	// to them under any spelling.
	mode := os.FileMode(0o644)
	if info, err := os.Lstat(output); err == nil {
		if info.Mode()&os.ModeSymlink != 0 {
			fmt.Fprintf(os.Stderr, "grass: %s is a symlink; refusing to write through it (document the real file)\n", output)
			return 1
		}
		if !info.Mode().IsRegular() {
			fmt.Fprintf(os.Stderr, "grass: %s is not a regular file; refusing to overwrite it\n", output)
			return 1
		}
		mode = info.Mode().Perm()
		for _, p := range paths {
			if srcInfo, err := os.Stat(p); err == nil && os.SameFile(info, srcInfo) {
				fmt.Fprintf(os.Stderr, "grass: %s is a source file in the documented closure; refusing to overwrite it with documentation (choose a different -o path)\n", output)
				return 1
			}
		}
	}
	if err := writeFileAtomic(output, []byte(md), mode, nil); err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not write %s: %v\n", output, err)
		return 1
	}
	if !style.quiet {
		fmt.Printf("%s %s\n", stdoutTheme().pass("Wrote"), output)
	}
	return 0
}
