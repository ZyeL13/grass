// Tests for the doc generator (v3.25): real binary + real
// grassc deps closure, stdout and -o modes, symlink refusal,
// and clean errors. Nothing documented is executed.
package main

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

func docFixture(t *testing.T, work string) string {
	t.Helper()
	writeFile(t, work, "math.grass",
		"# Doubles a number.\n# Pure.\nfn double(x) => x * 2\n\nfn helper(a, b) => a + b\n")
	return writeFile(t, work, "main.grass",
		"# Entry docs.\nimport \"math.grass\" as math\n\n# Greets |loudly|.\nfn greet(name) => concat(\"hi \", name)\n\nfn main() {\n    print(math.double(21))\n}\n")
}

// TestDocStdout: entry + transitive imports documented in deps
// order, aliased import named, doc comments attached, markdown
// in comments escaped, main marked as entry point.
func TestDocStdout(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := docFixture(t, work)
	code, stdout, stderr := runGrass(t, grass,
		[]string{"GRASS_GRASSC=" + grassc}, "doc", entry)
	if code != 0 || stderr != "" {
		t.Fatalf("code=%d stderr=%q stdout=%q", code, stderr, stdout)
	}
	for _, want := range []string{
		"# main.grass\n", "## `main.grass`", "## `math.grass`",
		"- `math.grass` as `math`",
		"### `greet`", "`fn greet(name)`", `Greets \|loudly\|.`,
		"### `main`", "Entry point.",
		"### `double`", "`fn double(x)`", "Doubles a number.",
		"### `helper`", "`fn helper(a, b)`",
	} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("doc missing %q:\n%s", want, stdout)
		}
	}
	if strings.Index(stdout, "## `main.grass`") > strings.Index(stdout, "## `math.grass`") {
		t.Fatalf("entry must come first:\n%s", stdout)
	}
}

// TestDocOutputFile: -o writes atomically with the same content
// as stdout, preserves mode, and refuses a symlink leaf.
func TestDocOutputFile(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := docFixture(t, work)
	env := []string{"GRASS_GRASSC=" + grassc}
	_, stdout, _ := runGrass(t, grass, env, "doc", entry)

	out := filepath.Join(work, "API.md")
	if err := os.WriteFile(out, []byte("old\n"), 0o640); err != nil {
		t.Fatal(err)
	}
	// WriteFile's mode is masked by umask (077 on Termux
	// made this fixture 0600 and the suite red on the
	// phone, v3.25.1): chmod to the mode under test.
	if err := os.Chmod(out, 0o640); err != nil {
		t.Fatal(err)
	}
	code, _, stderr := runGrass(t, grass, env, "doc", entry, "-o", out)
	if code != 0 {
		t.Fatalf("code=%d stderr=%q", code, stderr)
	}
	data, err := os.ReadFile(out)
	if err != nil || string(data) != stdout {
		t.Fatalf("-o content differs from stdout: err=%v", err)
	}
	if info, _ := os.Stat(out); info.Mode().Perm() != 0o640 {
		t.Fatalf("mode = %v, want 0640 preserved", info.Mode().Perm())
	}
	link := filepath.Join(work, "link.md")
	if err := os.Symlink(out, link); err != nil {
		t.Fatal(err)
	}
	code, _, stderr = runGrass(t, grass, env, "doc", entry, "-o", link)
	if code != 1 || !strings.Contains(stderr, "symlink") {
		t.Fatalf("symlink: code=%d stderr=%q", code, stderr)
	}
}

// TestDocErrors: usage, missing file and syntax error are clean
// failures; a detached comment is not attached to a function.
func TestDocErrors(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	if code, _, stderr := runGrass(t, grass, env, "doc"); code != 2 ||
		!strings.Contains(stderr, "usage: grass doc") {
		t.Fatalf("usage: code=%d stderr=%q", code, stderr)
	}
	if code, _, _ := runGrass(t, grass, env, "doc",
		filepath.Join(work, "nope.grass")); code != 1 {
		t.Fatalf("missing: code=%d, want 1", code)
	}
	bad := writeFile(t, work, "bad.grass", "fn main() { print(\"x) }\n")
	if code, stdout, _ := runGrass(t, grass, env, "doc", bad); code != 1 || stdout != "" {
		t.Fatalf("syntax: code=%d stdout=%q, want 1 and no doc", code, stdout)
	}
	f := parseDocFile("x.grass", "# detached\n\nfn f() => 1\n# attached\nfn g() => 2\n")
	if len(f.fns) != 2 || len(f.fns[0].doc) != 0 ||
		len(f.fns[1].doc) != 1 || f.fns[1].doc[0] != "attached" {
		t.Fatalf("doc attachment wrong: %+v", f.fns)
	}
}

// TestDocRefusesToOverwriteSource (v3.25.1 MEDIUM): `grass doc
// main.grass -o main.grass` used to exit 0 and replace the
// source with Markdown. The output must not be the entry, any
// transitive import, or a hardlink to one of them; the same
// rule covers `grass build -o <source>` (grassc refuses an
// output inside its own input closure). Sources stay intact.
func TestDocRefusesToOverwriteSource(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := docFixture(t, work)
	env := []string{"GRASS_GRASSC=" + grassc}
	before, err := os.ReadFile(entry)
	if err != nil {
		t.Fatal(err)
	}
	lib := filepath.Join(work, "math.grass")
	libBefore, _ := os.ReadFile(lib)
	outs := []string{entry, lib}
	hard := filepath.Join(work, "hard.md")
	if err := os.Link(entry, hard); err != nil {
		// Termux/Android app storage denies link()
		// (SELinux EPERM, v3.27 phone RED): a hardlink
		// alias cannot be created there, so that sub-case
		// is out of claim on that platform — loud, not a
		// skip; entry/import refusals still assert.
		if errors.Is(err, fs.ErrPermission) ||
			errors.Is(err, syscall.EPERM) ||
			errors.Is(err, syscall.ENOSYS) ||
			errors.Is(err, syscall.EOPNOTSUPP) ||
			errors.Is(err, syscall.EXDEV) {
			t.Logf("OUT-OF-CLAIM: hardlink creation denied on this platform (%v); hardlink-output refusal not asserted here", err)
		} else {
			t.Fatal(err)
		}
	} else {
		outs = append(outs, hard)
	}
	for _, out := range outs {
		code, _, stderr := runGrass(t, grass, env, "doc", entry, "-o", out)
		if code != 1 || !strings.Contains(stderr, "refusing") {
			t.Fatalf("doc -o %s: code=%d stderr=%q, want refusal", out, code, stderr)
		}
	}
	if code, _, stderr := runGrass(t, grass, env, "build", entry, "-o", entry); code != 1 ||
		!strings.Contains(stderr, "refusing") {
		t.Fatalf("build -o source: code=%d stderr=%q, want refusal", code, stderr)
	}
	if after, _ := os.ReadFile(entry); string(after) != string(before) {
		t.Fatalf("entry source changed:\n%s", after)
	}
	if after, _ := os.ReadFile(lib); string(after) != string(libBefore) {
		t.Fatalf("import source changed:\n%s", after)
	}
}

// TestDocMarkdownInjectionAndMultiline (v3.25.1 LOWs): paths
// and import strings containing backticks cannot break out of
// their code spans, comment lines cannot become headings,
// lists or fences, and a signature split across lines is
// documented instead of silently omitted.
func TestDocMarkdownInjectionAndMultiline(t *testing.T) {
	f := parseDocFile("we`ird.grass",
		"# # Not a heading\n# - not a list\n# 1. not ordered\n# ~~~\n"+
			"fn wide(\n    alpha,\n    beta\n) => alpha + beta\n"+
			"fn main() { print(wide(1, 2)) }\n")
	if len(f.fns) != 2 || f.fns[0].name != "wide" ||
		len(f.fns[0].params) != 2 || f.fns[0].params[1] != "beta" {
		t.Fatalf("multiline signature lost: %+v", f.fns)
	}
	md := renderDoc("we`ird.grass", []docFile{f})
	for _, bad := range []string{"\n# Not a heading", "\n- not a list",
		"\n1. not ordered", "\n~~~\n", "## `we`ird.grass`"} {
		if strings.Contains(md, bad) {
			t.Fatalf("markdown injection %q in:\n%s", bad, md)
		}
	}
	for _, want := range []string{"`fn wide(alpha, beta)`", "we`ird.grass"} {
		if !strings.Contains(md, want) {
			t.Fatalf("doc missing %q:\n%s", want, md)
		}
	}
	// Import paths are data too: a backtick in the path string
	// stays inside its code span.
	g := parseDocFile("main.grass", "import \"a`b.grass\"\nfn main() { print(1) }\n")
	md = renderDoc("main.grass", []docFile{g})
	if strings.Contains(md, "- `a`b.grass`") || !strings.Contains(md, "a`b.grass") {
		t.Fatalf("import path injection:\n%s", md)
	}
	// Title newline (v3.25.2 LOW): a newline is legal in a
	// filename, and the entry base name is the H1 — it must
	// not break out into a second heading.
	md = renderDoc("evil\n# Injected.grass", []docFile{g})
	if strings.Contains(md, "\n# Injected") {
		t.Fatalf("title newline injection:\n%s", md)
	}
	// Multiline param comments (v3.25.2 LOW): a # comment
	// inside the parameter list documents neither itself nor
	// a dropped parameter — params after it survive, and a
	// ')' or ',' inside the comment does not end or split
	// the list.
	h := parseDocFile("x.grass",
		"fn f(\n    alpha, # first ) param, really\n    beta # second\n) => alpha + beta\n"+
			"fn g( # only a comment )\n    gamma\n) => gamma\n")
	if len(h.fns) != 2 || len(h.fns[0].params) != 2 ||
		h.fns[0].params[0] != "alpha" || h.fns[0].params[1] != "beta" ||
		len(h.fns[1].params) != 1 || h.fns[1].params[0] != "gamma" {
		t.Fatalf("multiline param comment dropped a param: %+v", h.fns)
	}
}

// TestDocVisibility (v3.27): a file with any `pub fn` documents
// only its exported surface (main always shows); a legacy file
// with no `pub` documents everything.
func TestDocVisibility(t *testing.T) {
	lib := parseDocFile("lib.grass",
		"fn helper(x) => x + 1\n# The API.\npub fn api(x) => helper(x)\n")
	md := renderDoc("lib.grass", []docFile{lib})
	if !strings.Contains(md, "### `api`") || !strings.Contains(md, "`pub fn api(x)`") {
		t.Fatalf("pub fn missing from docs:\n%s", md)
	}
	if strings.Contains(md, "helper") {
		t.Fatalf("private fn leaked into docs:\n%s", md)
	}
	entry := parseDocFile("main.grass",
		"fn secret(x) => x\npub fn open(x) => secret(x)\nfn main() { print(open(1)) }\n")
	md = renderDoc("main.grass", []docFile{entry})
	if strings.Contains(md, "secret") || !strings.Contains(md, "### `main`") ||
		!strings.Contains(md, "`pub fn open(x)`") {
		t.Fatalf("entry visibility docs wrong:\n%s", md)
	}
	legacy := parseDocFile("leg.grass", "fn f(x) => x\nfn g(x) => x\n")
	md = renderDoc("leg.grass", []docFile{legacy})
	if !strings.Contains(md, "### `f`") || !strings.Contains(md, "### `g`") {
		t.Fatalf("legacy file must document everything:\n%s", md)
	}
}
